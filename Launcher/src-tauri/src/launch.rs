use crate::config::{Config, Options, GAME_EXE};
use crate::{best, download, engine, front, game_settings, hdr, journal, last_run, one_setting, paths, prereqs, presets, shell, switches, system, xess};
use crate::reason::Kind;
use regex::Regex;
use serde::Serialize;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const STARTED_AFTER: Duration = Duration::from_secs(30);
const PERMISSION_WAIT: Duration = Duration::from_secs(120);
const PERMISSION: &str = "permission";
const WORKING: &str = "Leila is still working on your files. Wait a moment, then try again.";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub stage: String,
    pub label: String,
    pub detail: String,
    pub current: u64,
    pub total: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: String,
    pub message: String,
    pub code: Option<&'static str>,
    pub playing: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub code: &'static str,
    pub playing: bool,
    pub message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Failure { code, playing: false, message: message.into() }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        let code = if message == engine::REMOVED { "blocked" } else { "other" };
        Failure::new(code, message)
    }
}

#[derive(Default)]
pub struct Shared {
    pub child: Mutex<Option<Child>>,
    pub busy: Mutex<bool>,
    pub engine: Mutex<Option<PathBuf>>,
    cancelled: AtomicBool,
    held: AtomicBool,
    saves_warned: AtomicBool,
    saves_held: AtomicBool,
    pub backup_failed: AtomicBool,
    pub cut_short: Mutex<Option<Kind>>,
    pub leaving: AtomicBool,
    pub status: Mutex<Option<Status>>,
    playing: AtomicBool,
    pub ran: Mutex<Option<best::Wish>>,
    pub changed: Mutex<Option<(best::Wish, String)>>,
}

impl Shared {
    pub fn require_idle(&self) -> Result<(), String> {
        if *self.busy.lock().unwrap() { Err(self.busy_text("Wait for Leila to finish.")) } else { Ok(()) }
    }

    pub fn busy_text(&self, playing: &str) -> String {
        if self.held.load(Ordering::SeqCst) { WORKING.into() } else { playing.into() }
    }

    pub fn hold(self: &Arc<Self>) -> Result<Held, String> {
        let mut busy = self.busy.try_lock().map_err(|_| "Another operation is in progress.")?;
        if *busy {
            return Err(self.busy_text("Close the game first."));
        }
        self.held.store(true, Ordering::SeqCst);
        *busy = true;
        Ok(Held(self.clone()))
    }

    pub fn begin(&self) -> Result<(), String> {
        let mut busy = self.busy.lock().unwrap();
        if *busy {
            return Err(self.busy_text("The game is already starting or running."));
        }
        self.cancelled.store(false, Ordering::SeqCst);
        *busy = true;
        *self.ran.lock().unwrap() = None;
        *self.changed.lock().unwrap() = None;
        *self.cut_short.lock().unwrap() = None;
        self.playing.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub fn close(self: &Arc<Self>, hdr_on: bool) -> Closing {
        if !hdr_on || !self.playing.load(Ordering::SeqCst) {
            return Closing::Now;
        }
        self.leaving.store(true, Ordering::SeqCst);
        if !self.playing.load(Ordering::SeqCst) && self.leaving.swap(false, Ordering::SeqCst) {
            return Closing::Now;
        }
        if self.engine.lock().unwrap().is_none() {
            let shared = self.clone();
            std::thread::spawn(move || stop(&shared));
        }
        Closing::AfterTheGame
    }

    fn check_cancelled(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::SeqCst) { Err(download::STOPPED.into()) } else { Ok(()) }
    }
}

#[derive(Debug, PartialEq)]
pub enum Closing {
    Now,
    AfterTheGame,
}

pub struct Held(Arc<Shared>);

impl Drop for Held {
    fn drop(&mut self) {
        let mut busy = self.0.busy.lock().unwrap_or_else(|e| e.into_inner());
        self.0.held.store(false, Ordering::SeqCst);
        *busy = false;
    }
}

pub fn emit_progress(app: &AppHandle, stage: &str, label: &str, detail: String, current: u64, total: u64) {
    let _ = app.emit("progress", Progress { stage: stage.into(), label: label.into(), detail, current, total });
}

fn tell(app: &AppHandle, status: Status) {
    if let Some(shared) = app.try_state::<Arc<Shared>>() {
        *shared.status.lock().unwrap() = Some(status.clone());
    }
    let _ = app.emit("status", status);
}

pub fn emit_status(app: &AppHandle, state: &str, message: impl Into<String>) {
    tell(app, Status { state: state.into(), message: message.into(), code: None, playing: false });
}

fn emit_failure(app: &AppHandle, failure: Failure) {
    let Failure { code, playing, message } = failure;
    tell(app, Status { state: "error".into(), message, code: Some(code), playing });
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

pub fn streamline_dir(cfg: &Config) -> PathBuf {
    cfg.nvidia_dir()
}

fn rtx_series(specs: &system::Specs) -> Option<u32> {
    specs.gpu.as_ref().and_then(system::rtx_series)
}

fn nvidia(specs: &system::Specs) -> Option<&system::Gpu> {
    specs.gpu.as_ref().filter(|g| g.vendor == "NVIDIA")
}

pub fn wants_dlss(cfg: &Config, specs: &system::Specs) -> bool {
    matches!(cfg.options.upscaler.as_str(), "auto" | "dlss") && rtx_series(specs).is_some()
}

pub fn wants_dlss_frames(cfg: &Config, specs: &system::Specs) -> bool {
    let o = &cfg.options;
    o.frame_gen == "dlss" && o.upscaler != "off" && rtx_series(specs).is_some_and(|s| s >= 4)
}

pub fn nvidia_timing(cfg: &Config, specs: &system::Specs) -> bool {
    match rtx_series(specs) {
        Some(3) => cfg.options.frame_gen == "dlss" && wants_dlss(cfg, specs),
        _ => wants_dlss_frames(cfg, specs) && cfg.options.frame_pacing != "leila",
    }
}

pub fn wants_mfg_unlocker(cfg: &Config, specs: &system::Specs) -> bool {
    let o = &cfg.options;
    o.frame_gen == "dlss"
        && o.upscaler != "off"
        && match rtx_series(specs) {
            Some(3) => wants_dlss(cfg, specs),
            Some(4) => o.frame_gen_x > 2 && o.frame_pacing != "leila",
            _ => false,
        }
}

pub fn wants_xess(cfg: &Config) -> bool {
    cfg.options.upscaler == "xess"
}

pub fn xess_frames_block(specs: &system::Specs) -> Option<&'static str> {
    if !specs.gpu.as_ref().is_some_and(crate::hardware::xess_frames_card) {
        Some("card")
    } else if specs.os_build < 19043 {
        Some("windows")
    } else {
        None
    }
}

pub fn wants_xess_frames(cfg: &Config, specs: &system::Specs) -> bool {
    let o = &cfg.options;
    o.frame_gen == "xess" && o.upscaler != "off" && xess_frames_block(specs).is_none()
}

pub fn loads_xess_frames(cfg: &Config, specs: &system::Specs) -> bool {
    wants_xess_frames(cfg, specs) && prereqs::runs_xess_frames()
}

fn after_game(before: &crate::config::Options, mut next: crate::config::Options, specs: &system::Specs) -> crate::config::Options {
    let rtx = rtx_series(specs).is_some_and(|s| s >= 4);
    if before.frame_gen != "dlss" && next.frame_gen == "dlss" && !rtx {
        next.frame_gen = "fsr".into();
    }
    if next.frame_gen != before.frame_gen || next.frame_gen_x != before.frame_gen_x {
        let intel = specs.gpu.as_ref().is_some_and(intel_arc);
        next.frame_gen_x = match next.frame_gen.as_str() {
            "fsr" if next.fsr_multi && next.frame_gen_x == 4 => 4,
            "fsr" | "ditto" => 2,
            "xess" => next.frame_gen_x.min(if intel { 4 } else { 2 }),
            _ => next.frame_gen_x,
        };
    }
    next
}

pub fn xess_dir(cfg: &Config) -> PathBuf {
    cfg.install_dir.join("xess")
}

const DITTO_DLL: &str = "amd_fidelityfx_dx12.dll";

pub fn ditto_dir(cfg: &Config) -> Option<PathBuf> {
    [cfg.install_dir.clone(), engine::dir(&cfg.install_dir)].into_iter().map(|d| d.join("dittosr")).find(|d| d.join(DITTO_DLL).is_file())
}

pub fn mfg_unlocker_dir(cfg: &Config) -> PathBuf {
    cfg.install_dir.join("mfg-unlocker")
}

fn mfg_unlocker_dll(cfg: &Config, specs: &system::Specs) -> Option<PathBuf> {
    if !wants_mfg_unlocker(cfg, specs) || !download::streamline_ready(&streamline_dir(cfg)) {
        return None;
    }
    download::mfg_unlocker_ready(&mfg_unlocker_dir(cfg))
}

pub fn upscaler(cfg: &Config, specs: &system::Specs) -> &'static str {
    match cfg.options.upscaler.as_str() {
        "off" => "off",
        "fsr" => "fsr",
        "xess" if xess::packaged() || download::xess_ready(&xess_dir(cfg)) => "xess",
        _ if wants_dlss(cfg, specs) && download::streamline_ready(&streamline_dir(cfg)) => "dlss",
        _ => "fsr",
    }
}

pub fn render_scale(mode: &str) -> &'static str {
    match mode {
        "dlaa" => "1",
        "ultraquality" => "0.77",
        "quality" => "0.667",
        "balanced" => "0.58",
        "performance" => "0.5",
        "ultraperformance" => "0.333",
        _ => "0.72",
    }
}

pub fn intel_arc(gpu: &system::Gpu) -> bool {
    gpu.vendor == "Intel" && gpu.name.to_lowercase().contains("arc")
}

pub fn wide_screen(screen: (u32, u32)) -> bool {
    screen.0 > screen.1 * 2
}

pub fn screen_size(screen: (u32, u32)) -> &'static str {
    let sizes: &[(u32, u32, &'static str)] = if wide_screen(screen) {
        &[
            (5120, 1440, "5120x1440"),
            (3840, 1600, "3840x1600"),
            (3440, 1440, "3440x1440"),
            (3840, 1200, "3840x1200"),
            (3840, 1080, "3840x1080"),
            (2560, 1080, "2560x1080"),
            (1920, 800, "1920x800"),
        ]
    } else {
        &[(3840, 2160, "3840x2160"), (2560, 1440, "2560x1440"), (1920, 1080, "1920x1080")]
    };
    let shape = |w: u32, h: u32| (w * 20 + h / 2) / h;
    let own = shape(screen.0, screen.1.max(1));
    let fits = sizes.iter().filter(|(w, h, _)| screen.0 >= *w && screen.1 >= *h);
    let best = fits.min_by_key(|(w, h, _)| (if wide_screen(screen) { shape(*w, *h).abs_diff(own).saturating_sub(1) } else { 0 }, u32::MAX - w * h));
    best.map_or(if wide_screen(screen) { "1920x1080" } else { "1280x720" }, |s| s.2)
}

pub fn same_screen(o: &mut crate::config::Options, screen: (u32, u32)) {
    if o.resolution != "auto" || !wide_screen(screen) {
        return;
    }
    let before = [(5120, 1440, "5120x1440"), (3440, 1440, "3440x1440")]
        .into_iter()
        .find(|(w, h, _)| screen.0 >= *w && screen.1 >= *h)
        .map_or("1080", |s| s.2);
    if resolution(before) != screen_size(screen) {
        o.resolution = before.into();
    }
}

pub fn resolution(choice: &str) -> &'static str {
    match choice {
        "auto" => screen_size(system::screen()),
        "720" => "1280x720",
        "1440" | "1080to1440" => "2560x1440",
        "3440x1440" => "3440x1440",
        "5120x1440" => "5120x1440",
        "3840x1200" => "3840x1200",
        "3840x1600" => "3840x1600",
        "3840x1080" => "3840x1080",
        "2560x1080" => "2560x1080",
        "1920x800" => "1920x800",
        "936" => "1664x936",
        "4k" => "3840x2160",
        _ => "1920x1080",
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Mode {
    pub up: &'static str,
    pub kind: &'static str,
    pub times: Option<u32>,
    pub pending: bool,
    pub why: Option<&'static str>,
}

pub fn mode(cfg: &Config, specs: &system::Specs) -> Mode {
    let up = upscaler(cfg, specs);
    let o = &cfg.options;
    let unlocker = mfg_unlocker_dll(cfg, specs).is_some();
    let xess_frames = loads_xess_frames(cfg, specs);
    let xess_files = xess::packaged() || download::xess_frames_ready(&xess_dir(cfg));
    let nvidia_files = download::streamline_ready(&streamline_dir(cfg));
    let dlss_frames = wants_dlss_frames(cfg, specs);
    let ditto = o.frame_gen == "ditto" && ditto_dir(cfg).is_some();
    let why = match o.frame_gen.as_str() {
        _ if o.upscaler == "off" => None,
        "xess" if !(xess_frames && xess_files) => xess_frames_block(specs).or(Some(if xess_frames { "files" } else { "runtime" })),
        "ditto" if !ditto => Some("ditto"),
        _ => None,
    };
    let pending = (xess_frames && !xess_files) || (dlss_frames && !nvidia_files) || (wants_dlss(cfg, specs) && up != "dlss") || (wants_xess(cfg) && up != "xess") || (nvidia_files && wants_mfg_unlocker(cfg, specs) && !unlocker);
    if up == "off" || o.frame_gen == "off" {
        return Mode { up, kind: "off", times: None, pending, why };
    }
    if xess_frames && xess_files {
        let intel = specs.gpu.as_ref().is_some_and(intel_arc);
        return Mode { up, kind: "xess", times: Some(if intel { o.frame_gen_x.clamp(2, 4) } else { 2 }), pending, why };
    }
    if (dlss_frames && nvidia_files) || unlocker {
        return Mode { up, kind: "dlss", times: Some(o.frame_gen_x.clamp(2, 6)), pending, why };
    }
    if o.frame_gen == "mvfg" {
        return Mode { up, kind: "mvfg", times: Some(o.frame_gen_x.clamp(2, 6)), pending, why };
    }
    if ditto {
        return Mode { up, kind: "ditto", times: Some(2), pending, why };
    }
    let four = o.frame_gen == "fsr" && o.fsr_multi && o.frame_gen_x == 4;
    Mode { up, kind: "fsr", times: Some(if four { 4 } else { 2 }), pending, why }
}

pub(crate) const CONTROLLERS: &str = "controller-remaps.ini";

pub fn controls_ini(cfg: &Config) -> PathBuf {
    let data = cfg.data_dir().join("7952987A").join("controls.ini");
    [cfg.install_dir.join("controls.ini"), data.clone(), engine::legacy_dir(&cfg.install_dir).join("controls.ini")]
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or(data)
}

pub fn keep_controls(cfg: &Config) {
    let kept = controls_ini(cfg);
    if kept.is_file() {
        return;
    }
    let builds = std::fs::read_dir(cfg.install_dir.join("engines")).into_iter().flatten().flatten().map(|d| d.path().join("controls.ini"));
    let newest = builds.filter(|p| p.is_file()).max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
    let Some(found) = newest else { return };
    let _ = kept.parent().map(std::fs::create_dir_all);
    let pads = (found.with_file_name(CONTROLLERS), kept.with_file_name(CONTROLLERS));
    if pads.0.is_file() && !pads.1.exists() {
        let _ = std::fs::copy(&pads.0, &pads.1);
    }
    let _ = std::fs::copy(found, kept);
}

pub fn places(cfg: &Config, specs: &system::Specs) -> Vec<(String, String)> {
    let path = |p: PathBuf| p.to_string_lossy().into_owned();
    let mut env = vec![
        ("LEILA_DATA_DIR".to_string(), path(cfg.data_dir())),
        ("LEILA_CACHE_DIR".to_string(), path(cfg.cache_dir())),
        ("LEILA_FSR_PATH".to_string(), path(engine::fsr_dir(&cfg.install_dir))),
        ("LEILA_CONTROLS_INI".to_string(), path(controls_ini(cfg))),
    ];
    let sl = streamline_dir(cfg);
    if nvidia(specs).is_some() && download::streamline_ready(&sl) {
        env.push(("LEILA_DLSS_PATH".to_string(), path(sl.clone())));
        env.push(("LEILA_STREAMLINE_DIR".to_string(), path(sl)));
    }
    if let Some(file) = crate::latewarp::chosen(cfg) {
        env.push(("LEILA_FRAMEWARP_DLL".to_string(), path(file)));
    }
    let xe = xess_dir(cfg);
    if download::xess_ready(&xe) || download::xess_frames_ready(&xe) {
        env.push(("LEILA_XESS_PATH".to_string(), path(xe)));
    }
    if let Some(ditto) = ditto_dir(cfg) {
        env.push(("LEILA_DITTOSR_PATH".to_string(), path(ditto)));
    }
    if let Some(dll) = mfg_unlocker_dll(cfg, specs) {
        env.push(("LEILA_MFG_UNLOCKER_DLL".to_string(), path(dll)));
    }
    if let Some(game) = &cfg.game_dir {
        env.push(("LEILA_GAME_DIR".to_string(), path(game.clone())));
    }
    env
}

pub fn switches(cfg: &Config, specs: &system::Specs) -> Vec<(String, String)> {
    let o = &cfg.options;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: String| out.push((k.to_string(), v));
    let active = mode(cfg, specs);
    if active.up == "dlss" && o.dlss_log {
        set("LEILA_DLSS_LOG", "1".into());
    }
    if active.kind == "dlss" && (rtx_series(specs) == Some(3) || (rtx_series(specs) == Some(4) && active.times > Some(2))) {
        set("LEILA_MFG_UNLOCKER", "1".into());
    }
    if !o.mouse_keyboard {
        set("LEILA_CONTROLS", "pad".into());
    } else {
        if (o.mouse_sensitivity - 1.0).abs() > 0.001 {
            set("LEILA_MOUSE_SENS", o.mouse_sensitivity.clamp(0.25, 3.0).to_string());
        }
        if o.invert_mouse {
            set("LEILA_MOUSE_INVERT_Y", "1".into());
        }
    }
    let safe = o.fixes.get(switches::SAFE_PICTURE) == Some(&true);
    let left_out = |key: &str| safe && switches::SAFE_PICTURE_LEFT_OUT.contains(&key);
    for (key, value) in crate::enhancements::switches(cfg, specs) {
        if !out.iter().any(|(k, _)| *k == key) {
            out.push((key, value));
        }
    }
    for (key, value) in crate::fixes::switches(o, specs) {
        if !left_out(&key) && !out.iter().any(|(k, _)| *k == key) {
            out.push((key, value));
        }
    }
    out.retain(|(k, _)| !switches::fixed(k));
    out
}

pub fn environment(cfg: &Config, specs: &system::Specs) -> Vec<(String, String)> {
    let mut env = places(cfg, specs);
    let vendor = specs.gpu.as_ref().map(|g| g.vendor.as_str());
    let older_radeon = specs.gpu.as_ref().is_some_and(system::radeon_before_9000);
    let amd = vendor.is_some_and(|v| v.eq_ignore_ascii_case("AMD"));
    env.extend(
        switches::measured(vendor, specs.threads)
            .filter(|(k, _)| !(older_radeon && (switches::FAST_MATH.contains(k) || switches::OLDER_RADEON_OFF.contains(k))))
            .map(|(k, v)| (k.to_string(), v.to_string())),
    );
    if amd {
        env.extend(switches::RADEON_WATER.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    }
    if let Some((_, value)) = env.iter_mut().find(|(k, _)| k == switches::THREADS) {
        *value = switches::work_threads(cfg.options.cpu_threads, specs.threads).to_string();
    }
    if specs.platform.slow_cores {
        env.extend(switches::SLOW_CORES.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    }
    env.extend(switches(cfg, specs));
    if cfg.options.fixes.get("LEILA_CARD_ROOM") != Some(&true) {
        for key in switches::MEMORY_BACK {
            if !env.iter().any(|(k, _)| k == key) {
                env.push((key.to_string(), "1".to_string()));
            }
        }
    }
    if let Some((key, value)) = switches::heap_stays(&engine::build()) {
        if !env.iter().any(|(k, _)| k == key) {
            env.push((key.to_string(), value.to_string()));
        }
    }
    let on = |key: &str| env.iter().any(|(k, v)| k == key && v == "1");
    let safe = on(switches::SAFE_PICTURE);
    let plain = safe || on(switches::PLAIN_SPEED);
    if plain {
        env.retain(|(k, _)| {
            let k = k.as_str();
            k != switches::PLAIN_SPEED && !switches::PLAIN_SPEED_OFF.contains(&k) && !switches::ON_IN_THE_ENGINE.contains(&k)
        });
        env.extend(switches::ON_IN_THE_ENGINE.iter().map(|k| (k.to_string(), "0".to_string())));
    }
    if safe {
        env.retain(|(k, _)| {
            let k = k.as_str();
            k != switches::SAFE_PICTURE
                && (!switches::SAFE_PICTURE_OFF.contains(&k) || amd && switches::RADEON_WATER_NEEDS.contains(&k))
        });
        let (key, value) = switches::SAFE_PICTURE_SHADERS;
        env.push((key.to_string(), value.to_string()));
        env.retain(|(k, _)| !switches::WATER_FIX.contains(&k.as_str()));
        env.extend(switches::WATER_FIX.iter().map(|k| (k.to_string(), "1".to_string())));
    }
    env
}

fn scripts(cmd: &mut Command, own: Option<std::ffi::OsString>, own_dir: Option<std::ffi::OsString>, ours: Option<PathBuf>) {
    let (key, dir) = ("LEILA_VISE", "LEILA_VISE_DIR");
    if let Some(own) = own.filter(|v| !v.is_empty()) {
        cmd.env(key, own);
        if let Some(own_dir) = own_dir {
            cmd.env(dir, own_dir);
        }
    } else if let Some(ours) = ours {
        cmd.env(key, "1").env(dir, ours);
    }
}

pub fn args(cfg: &Config, game_exe: &Path) -> Vec<String> {
    let console = if cfg.options.console == "series-x" { "series-x" } else { "series-s" };
    vec!["run".into(), game_exe.to_string_lossy().into_owned(), "--execute".into(), "--console".into(), console.into()]
}

pub(crate) fn command(cfg: &Config, specs: &system::Specs, exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.current_dir(engine::dir(&cfg.install_dir));
    for (k, _) in std::env::vars_os() {
        let k_text = k.to_string_lossy().to_ascii_uppercase();
        if k_text.starts_with("VICTORY_") || k_text.starts_with("LEILA_") || k_text.starts_with("DARNER_") {
            cmd.env_remove(k);
        }
    }
    for (k, v) in environment(cfg, specs) {
        cmd.env(k, v);
    }
    if let Some(card) = card_to_send(&system::used_card(), &system::cards()) {
        cmd.env("LEILA_GRAPHICS_CARD", card);
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn card_to_send(used: &str, cards: &[(String, String)]) -> Option<String> {
    (cards.len() > 1 && cards.iter().any(|(id, _)| id == used)).then(|| used.to_owned())
}

pub fn compared(cfg: &Config) -> Option<String> {
    let data = cfg.data_dir();
    let dir = crate::share::title_dir(&data).unwrap_or_else(|_| data.join("7952987A"));
    compared_line(&std::fs::read_to_string(dir.join("compare.txt")).ok()?)
}

fn compared_line(text: &str) -> Option<String> {
    let line = text.lines().next()?.trim();
    (line.starts_with("Leila compare") && line.len() < 400).then(|| line.to_owned())
}

pub fn pack_logs(cfg: &Config, specs: &system::Specs) -> Result<String, String> {
    let exe = engine::exe(&cfg.install_dir);
    if !exe.is_file() {
        return Err("Press Play once first. After that, Leila can pack the logs.".into());
    }
    let out = command(cfg, specs, &exe).args(["zip-logs", "--support", "--folder"]).arg(cfg.logs_dir()).arg("--out").arg(cfg.logs_dir()).output().map_err(|e| format!("Could not pack the logs. {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let file = text.lines().rev().find_map(packed).filter(|p| out.status.success() && Path::new(p).is_file());
    let file = file.ok_or("Could not pack the logs. Open the logs folder and send the newest file instead.")?;
    let _ = tauri_plugin_opener::reveal_item_in_dir(file);
    Ok(file.to_owned())
}

fn packed(line: &str) -> Option<&str> {
    line.trim().strip_prefix("Logs zipped (")?.split_once("): ").map(|(_, path)| path)
}

pub const DISCORD_APP: &str = "1582344110738514103";
const LOGS_KEPT: usize = 8;

fn log_kind(name: &str) -> Option<&str> {
    let (kind, rest) = name.split_once('-')?;
    let digits = rest.strip_suffix(".log")?.trim_end_matches(".err");
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(kind)
}

fn old_logs(names: &[String]) -> Vec<String> {
    let mut by_kind: std::collections::BTreeMap<&str, Vec<&String>> = std::collections::BTreeMap::new();
    for name in names {
        if let Some(kind) = log_kind(name) {
            by_kind.entry(kind).or_default().push(name);
        }
    }
    let mut out = Vec::new();
    for (_, mut list) in by_kind {
        list.sort_by_key(|n| std::cmp::Reverse(n.split(['-', '.']).nth(1).and_then(|d| d.parse::<u64>().ok()).unwrap_or(0)));
        let mut stamps = Vec::new();
        for name in list {
            let stamp = name.split(['-', '.']).nth(1).unwrap_or("").to_string();
            if !stamps.contains(&stamp) {
                stamps.push(stamp.clone());
            }
            if stamps.len() > LOGS_KEPT {
                out.push(name.clone());
            }
        }
    }
    out
}

fn prune_logs(cfg: &Config) {
    let dir = cfg.logs_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    let names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    for name in old_logs(&names) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

fn log_file(cfg: &Config, kind: &str) -> Result<(std::path::PathBuf, std::fs::File), String> {
    let dir = cfg.logs_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let path = dir.join(format!("{kind}-{stamp}.log"));
    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    Ok((path, file))
}

struct Hidden<'a>(&'a AppHandle, &'a Shared);

impl<'a> Hidden<'a> {
    fn new(app: &'a AppHandle, shared: &'a Shared) -> Self {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.hide();
        }
        Hidden(app, shared)
    }
}

impl Drop for Hidden<'_> {
    fn drop(&mut self) {
        if !self.1.leaving.load(Ordering::SeqCst) {
            front::show(self.0);
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Heap {
    pub set: bool,
    pub mb: Option<u32>,
    pub cache: Option<String>,
    pub cache_ok: bool,
}
fn parse_heap(text: &str) -> Option<Heap> {
    let (set, mb) = if text.contains("shader heap not set") {
        (false, None)
    } else {
        (true, Regex::new(r"shader heap (\d+) MiB").unwrap().captures(text)?[1].parse().ok())
    };
    let cap = effective_cache(text);
    Some(Heap { set, mb, cache: cap.map(cache_label), cache_ok: cap.is_some_and(cache_ok) })
}
fn cap_value(text: &str) -> Option<Option<u32>> {
    if text.starts_with("not set") {
        return Some(None);
    }
    if text.starts_with("Unlimited") {
        return Some(Some(u32::MAX));
    }
    if text.starts_with("Disabled") {
        return Some(Some(0));
    }
    Some(Regex::new(r"^(\d+) MiB").unwrap().captures(text)?[1].parse().ok())
}
fn effective_cache(text: &str) -> Option<Option<u32>> {
    let row = |re: &str| Regex::new(re).unwrap().captures(text).and_then(|c| cap_value(&c[1]));
    match row(r"(?m): shader disk cache cap (.+)$")? {
        Some(mb) => Some(Some(mb)),
        None => row(r"(?m)^global NVIDIA shader disk cache: cap (.+)$"),
    }
}
fn cache_ok(cap: Option<u32>) -> bool {
    cap.is_some_and(|mb| mb >= 10_240)
}

fn cache_label(cap: Option<u32>) -> String {
    match cap {
        None => "driver default".into(),
        Some(u32::MAX) => "Unlimited".into(),
        Some(0) => "disabled".into(),
        Some(mb) => format!("{mb} MB"),
    }
}

fn heap_mb(vram_mb: u64) -> u32 {
    if vram_mb >= 11_000 { 2048 } else { 1024 }
}

fn read_heap(exe: &Path) -> Option<Heap> {
    let child = Command::new(exe).arg("nv-profile").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW).spawn().ok()?;
    let _helper = Helper::new(child.id());
    let out = child.wait_with_output().ok()?;
    parse_heap(&String::from_utf8_lossy(&out.stdout))
}
pub fn shader_heap(cfg: &Config, specs: &system::Specs) -> Option<Heap> {
    nvidia(specs)?;
    read_heap(&engine::exe(&cfg.install_dir))
}
pub fn raise_shader_heap(cfg: &Config, specs: &system::Specs) -> Result<Heap, String> {
    let gpu = nvidia(specs).ok_or("This setting is only for NVIDIA cards.")?;
    let exe = engine::exe(&cfg.install_dir);
    elevate(cfg, &exe, Some(heap_mb(gpu.vram_mb)), false);
    match read_heap(&exe) {
        Some(heap) if heap.set => Ok(heap),
        _ => Err("The setting was not changed. Try again and choose Yes when Windows asks.".into()),
    }
}
pub fn raise_shader_cache(cfg: &Config, specs: &system::Specs) -> Result<Heap, String> {
    let gpu = nvidia(specs).ok_or("This setting is only for NVIDIA cards.")?;
    let exe = engine::exe(&cfg.install_dir);
    let heap = read_heap(&exe).filter(|h| !h.set).map(|_| heap_mb(gpu.vram_mb));
    elevate(cfg, &exe, heap, true);
    match read_heap(&exe) {
        Some(heap) if heap.cache_ok => Ok(heap),
        _ => Err("The setting was not changed. Try again and choose Yes when Windows asks.".into()),
    }
}

fn heap_mark(cfg: &Config) -> PathBuf {
    cfg.install_dir.join("nv-heap-asked")
}

fn asks_permission(cfg: &Config, specs: &system::Specs, read: impl FnOnce() -> Option<Heap>) -> bool {
    nvidia(specs).is_some() && !heap_mark(cfg).exists() && read().is_some_and(|h| !h.set)
}

pub fn skip_shader_heap(cfg: &Config) -> Result<(), String> {
    std::fs::write(heap_mark(cfg), b"1").map_err(|e| e.to_string())
}

fn elevate(cfg: &Config, exe: &Path, heap: Option<u32>, cache: bool) {
    let mut args = String::from("nv-profile");
    if let Some(mb) = heap {
        args += &format!(" --mb {mb}");
    }
    if cache {
        args += " --dxcache-mb unlimited";
    }
    shell::run_as_admin(exe, &args, PERMISSION_WAIT);
    let _ = skip_shader_heap(cfg);
}
const NO_ENHANCED_BARRIERS: &str = "This graphics card or its driver is missing something the game needs. Update the graphics driver and try again. \
     If that does not help, the card is too old, as the Radeon RX 400 and 500 series and Vega are.";
const NO_DEVICE: &str = "The game could not use the graphics card. Update the graphics driver, close other programs, then try again.";
const REFUSALS: &[(&str, &str)] = &[
    ("has no D3D12 enhanced barriers", NO_ENHANCED_BARRIERS),
    ("it reports no DirectX ray tracing", NO_RAY_TRACING),
    ("unsupported GPU: it does not support", TOO_OLD),
    ("no usable D3D12 device", NO_DEVICE),
    ("D3D12 device was made, but", NO_DEVICE),
];
fn refusal(log: &Path) -> Option<&'static str> {
    let file = std::fs::File::open(log).ok()?;
    BufReader::new(file).split(b'\n').map_while(Result::ok).filter_map(|line| {
        let line = String::from_utf8_lossy(&line);
        REFUSALS.iter().find(|(mark, _)| line.contains(*mark)).map(|(_, text)| *text)
    }).last()
}
const EXIT_UNSUPPORTED_GPU: i32 = 78;
const NO_RAY_TRACING: &str = "The game could not start because this graphics card or its driver has no ray tracing. Update the graphics driver and try again. \
     If it still does not start, open Fixes and turn on \"Will not start on a card without ray tracing\".";
const TOO_OLD: &str = "This graphics card is missing something the game needs, so it cannot start. A newer graphics driver is worth one try. Otherwise a newer card is needed.";
const RDNA1_UNSUPPORTED: &str = "Radeon RX 5000 cards are missing something the game needs, so it cannot start on this PC. A newer graphics card is needed.";

fn unsupported_gpu_message(specs: &system::Specs, log: &Path) -> &'static str {
    if specs.gpu.as_ref().is_some_and(system::Gpu::rdna1) { RDNA1_UNSUPPORTED } else { refusal(log).unwrap_or(TOO_OLD) }
}

fn unsupported_gpu(specs: &system::Specs, log: &Path) -> Failure {
    let message = unsupported_gpu_message(specs, log);
    let code = match message {
        RDNA1_UNSUPPORTED => "old-card",
        NO_RAY_TRACING => "ray-tracing",
        _ => "driver",
    };
    Failure::new(code, message)
}

fn closed(kind: &Kind, starting: bool) -> Failure {
    Failure { code: kind.code(), playing: !starting, message: kind.stopped(starting) }
}

fn start_error(error: std::io::Error) -> Failure {
    match error.raw_os_error() {
        Some(225 | 226) => Failure::new("blocked", "Windows Security blocked Leila. Open Windows Security, then Protection history, to see why."),
        Some(2 | 3) => Failure::new("blocked", engine::REMOVED),
        _ => Failure::new("other", format!("The game could not start. {error}")),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    let a = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let b = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

static HELPERS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub struct Helper(u32);

impl Helper {
    pub fn new(pid: u32) -> Helper {
        HELPERS.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
        Helper(pid)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        HELPERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|pid| *pid != self.0);
    }
}

fn is_helper(pid: u32) -> bool {
    HELPERS.lock().unwrap_or_else(|e| e.into_inner()).contains(&pid)
}

fn engine_processes() -> Vec<(u32, PathBuf)> {
    use windows::Win32::Foundation::{CloseHandle, MAX_PATH};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
    let me = std::process::id();
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if entry.th32ProcessID != me && !is_helper(entry.th32ProcessID) && name.eq_ignore_ascii_case("leila.exe") {
                if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, entry.th32ProcessID) {
                    let mut buf = [0u16; MAX_PATH as usize * 4];
                    let mut size = buf.len() as u32;
                    if QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut size).is_ok() {
                        out.push((entry.th32ProcessID, PathBuf::from(String::from_utf16_lossy(&buf[..size as usize]))));
                    }
                    let _ = CloseHandle(process);
                }
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn is_game_engine(exe: &Path) -> bool {
    exe.parent().is_some_and(|d| d.join("shader-replace").is_dir() || d.join("amd").is_dir())
}

pub fn game_running() -> bool {
    engine_processes().iter().any(|(_, p)| is_game_engine(p))
}

fn is_own_game(install: &Path, exe: &Path) -> bool {
    let Ok(exe) = std::fs::canonicalize(exe) else { return false };
    is_game_engine(&exe)
        && [install.join("engines"), engine::legacy_dir(install)]
            .iter()
            .filter_map(|d| std::fs::canonicalize(d).ok())
            .any(|d| exe.starts_with(d))
}

fn own_games(install: &Path) -> Vec<u32> {
    engine_processes().into_iter().filter(|(_, p)| is_own_game(install, p)).map(|(pid, _)| pid).collect()
}

fn end(pid: u32) {
    let _ = Command::new(shell::system32("taskkill.exe")).args(["/T", "/F", "/PID", &pid.to_string()]).creation_flags(CREATE_NO_WINDOW).status();
}

pub fn close_own_game(cfg: &Config) -> Result<(), String> {
    own_games(&cfg.install_dir).into_iter().for_each(end);
    let began = Instant::now();
    while !own_games(&cfg.install_dir).is_empty() {
        if began.elapsed() > Duration::from_secs(10) {
            return Err("Windows could not close the game. Restart the PC, then try again.".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    journal::note(&cfg.logs_dir(), "a game that was still running was closed by the player");
    Ok(())
}

fn engine_pids(exe: &Path) -> Vec<u32> {
    engine_processes().into_iter().filter(|(_, p)| same_file(p, exe)).map(|(pid, _)| pid).collect()
}

pub fn engine_running(exe: &Path) -> bool {
    !engine_pids(exe).is_empty() || game_running()
}

pub fn runs(pid: u32, exe: &Path) -> bool {
    engine_pids(exe).contains(&pid)
}

pub(crate) fn last_exit(exe: &Path) -> Option<i32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
    let mut last = None;
    while let Some(pid) = engine_pids(exe).into_iter().next() {
        let opened = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) };
        let Ok(process) = opened else {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        let mut code = 0u32;
        unsafe {
            WaitForSingleObject(process, INFINITE);
            if GetExitCodeProcess(process, &mut code).is_ok() {
                last = Some(code as i32);
            }
            let _ = CloseHandle(process);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    last
}

fn started(cfg: &Config) {
    let build = engine::build();
    if paths::mark_started(&cfg.install_dir, &build).is_ok() {
        let _ = paths::cleanup_old(&cfg.install_dir, &build, &engine::cache_build());
    }
}

pub(crate) fn worth_asking(exit: Option<i32>, ran: Duration) -> bool {
    exit == Some(0) && ran >= Duration::from_secs(300)
}

pub(crate) fn may_ask(cfg: &Config, now: Option<best::Wish>, ran: Option<best::Wish>) -> bool {
    ran.is_some() && ran == now && cfg.run_asked < best::QUESTIONS
}

fn play(app: &AppHandle, shared: &Shared, cfg: &Config, specs: &system::Specs, game_dir: &Path, unwritten: one_setting::Unwritten) -> Result<(), Failure> {
    let exe = engine::exe(&cfg.install_dir);
    let backup = crate::share::auto_backup(&cfg.data_dir());
    shared.backup_failed.store(backup.is_err(), Ordering::SeqCst);
    let logs = cfg.logs_dir();
    match &backup {
        Err(e) => journal::note(&logs, &format!("save backup failed: {e}")),
        Ok(Some(o)) if o.skipped > 0 => journal::note(&logs, &format!("save backup left out {} entries that are not saves", o.skipped)),
        Ok(_) => {}
    }
    let (game_log, log) = log_file(cfg, "game")?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = command(cfg, specs, &exe);
    cmd.env("LEILA_DISCORD_APP_ID", DISCORD_APP);
    cmd.envs(unwritten.variables);
    scripts(&mut cmd, std::env::var_os("LEILA_VISE"), std::env::var_os("LEILA_VISE_DIR"), crate::workshop::scripts(cfg));
    if crate::workshop::all_off(cfg) {
        cmd.env("LEILA_NO_MODS", "1");
    }
    cmd.args(args(cfg, &game_dir.join(GAME_EXE))).args(unwritten.args).stdin(Stdio::null()).stdout(Stdio::from(log)).stderr(Stdio::from(err));
    let around = last_run::Around { data: cfg.data_dir(), game: Some(game_dir.into()), mods: crate::workshop::mod_names(cfg) };
    let _hdr = cfg.options.hdr.then(|| hdr::turn_on(&Config::folder(), &exe));
    let mut slot = shared.child.lock().unwrap();
    shared.check_cancelled()?;
    let child = cmd.spawn().map_err(|e| {
        paths::forget_started(&cfg.install_dir, &engine::build());
        start_error(e)
    })?;
    *slot = Some(child);
    let pid = slot.as_ref().map_or(0, |c| c.id());
    drop(slot);
    let began_at = last_run::now();
    let _open = last_run::Open::new(pid, &exe, &game_log, &logs, &around);
    let mut watch = last_run::Watch::new(&game_log);
    let name = game_log.file_name().unwrap_or_default().to_string_lossy();
    *shared.engine.lock().unwrap() = Some(exe.clone());
    let _hidden = Hidden::new(app, shared);
    emit_status(app, "running", "Playing");
    let began = Instant::now();
    let mut marked = false;
    let exit = loop {
        std::thread::sleep(Duration::from_millis(500));
        if !marked && began.elapsed() >= STARTED_AFTER {
            marked = true;
            started(cfg);
        }
        if let Some(line) = watch.look() {
            journal::note(&logs, &(line + &format!(", {} s after the start, log {name}", began.elapsed().as_secs())));
        }
        let mut slot = shared.child.lock().unwrap();
        match slot.as_mut().map(|c| c.try_wait()) {
            Some(Ok(Some(status))) => {
                *slot = None;
                break status.code();
            }
            Some(Err(e)) => {
                *slot = None;
                journal::note(&logs, &format!("lost contact with the game after {} s, log {name}: {e}", began.elapsed().as_secs()));
                return Err(Failure::new("other", format!("Lost contact with the game. {e}")));
            }
            Some(Ok(None)) => continue,
            None => {
                journal::note(&logs, &format!("game stopped by the player after {} s, log {name}", began.elapsed().as_secs()));
                return Ok(());
            }
        }
    };
    let ended_at = last_run::now();
    if !engine_pids(&exe).is_empty() {
        journal::note(&logs, &format!("the first game program ended after {} s and another one goes on, log {name}", began.elapsed().as_secs()));
    }
    let restarted = last_exit(&exe);
    let exit = if exit == Some(0) { restarted.or(exit) } else { exit };
    let ran = began.elapsed();
    let starting = ran < Duration::from_secs(90);
    let code = exit.map_or("unknown".to_string(), |c| format!("0x{:08X}", c as u32));
    let kind = if exit == Some(0) { Kind::Unknown } else { around.why(exit, pid, &game_log, began_at, ended_at) };
    let words = if exit == Some(0) { String::new() } else { last_run::last_words(&game_log).0 + &last_run::because(&kind) };
    journal::note(&logs, &format!("game ended, code {code}, after {} s{words}, log {name}", ran.as_secs()));
    if exit != Some(0) && starting {
        paths::forget_started(&cfg.install_dir, &engine::build());
    }
    match exit {
        Some(EXIT_UNSUPPORTED_GPU) => Err(unsupported_gpu(specs, &game_log)),
        Some(code) if code != 0 => Err(closed(&kind, starting)),
        _ => {
            *shared.ran.lock().unwrap() = worth_asking(exit, ran).then(|| presets::status(cfg, specs).best).flatten();
            Ok(())
        }
    }
}

pub fn run(app: AppHandle, shared: Arc<Shared>) {
    let logs = Config::load().logs_dir();
    journal::note(&logs, &format!("start, launcher {}, engine {}", crate::update::current(), engine::build()));
    let result = steps(&app, &shared);
    let cancelled = shared.cancelled.load(Ordering::SeqCst);
    match &result {
        _ if cancelled => journal::note(&logs, "cancelled by the player"),
        Err(e) if e.code == PERMISSION => journal::note(&logs, "waiting for the player's answer about shader room"),
        Err(e) => journal::note(&logs, &format!("start failed: {}", e.message)),
        Ok(()) => {}
    }
    *shared.engine.lock().unwrap() = None;
    *shared.busy.lock().unwrap() = false;
    shared.playing.store(false, Ordering::SeqCst);
    if shared.leaving.swap(false, Ordering::SeqCst) {
        if cancelled || result.is_ok() {
            return app.exit(0);
        }
        front::show(&app);
    }
    match result {
        _ if cancelled => emit_status(&app, "idle", "Cancelled"),
        Ok(()) => emit_status(&app, "idle", "Ready"),
        Err(e) => emit_failure(&app, e),
    }
}

#[derive(Debug, PartialEq)]
enum Hold {
    Ask,
    Tell(Failure),
    Wait,
}

fn held_back(cfg: &Config, ready: bool, checks: impl FnOnce() -> Vec<prereqs::Check>) -> Option<Hold> {
    if cfg.ask_wish || cfg.show_picker || cfg.offer_import || cfg.game_dir.is_none() {
        return Some(Hold::Ask);
    }
    if let Some(bad) = checks().into_iter().find(|c| c.required && !c.ok) {
        let code = if bad.id == "build" { "folder" } else { "other" };
        return Some(Hold::Tell(Failure::new(code, if code == "folder" { bad.detail } else { format!("{}: {}", bad.name, bad.detail) })));
    }
    (!ready).then_some(Hold::Wait)
}

pub fn play_now(app: AppHandle, alone: bool) {
    let shared = app.state::<Arc<Shared>>().inner().clone();
    crate::finish_start();
    let cfg = Config::load();
    if *shared.busy.lock().unwrap() {
        return front::show(&app);
    }
    let hold = held_back(&cfg, engine::ready(&cfg.install_dir), prereqs::checks);
    match hold {
        Some(Hold::Ask) => return front::show(&app),
        Some(Hold::Tell(failure)) => {
            emit_failure(&app, failure);
            return front::show(&app);
        }
        Some(Hold::Wait) => front::show(&app),
        None => {}
    }
    if shared.begin().is_err() {
        return front::show(&app);
    }
    if alone {
        shared.leaving.store(true, Ordering::SeqCst);
    }
    run(app, shared);
}

fn old_saves_missing(cfg: &Config, missed: &paths::Missed, shared: &Shared) -> Option<String> {
    let first = missed.saves.first()?;
    if crate::share::has_saves(&cfg.data_dir()) || shared.saves_warned.swap(true, Ordering::SeqCst) {
        return None;
    }
    let place = first.to_string_lossy();
    let place = place.strip_prefix(r"\\?\").unwrap_or(&place);
    Some(format!(
        "Leila could not copy your old saves, so the game was not started. They are safe in {place}. \
         Free some space or close other programs, then try again. If it fails again, the game starts without them."
    ))
}

fn finish(cmd: &mut Command, shared: &Shared) -> Result<(bool, String), Failure> {
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(start_error)?;
    let _helper = Helper::new(child.id());
    let errors = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = errors {
            let _ = std::io::Read::read_to_end(&mut pipe, &mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    });
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok((status.success(), reader.join().unwrap_or_default()));
        }
        if let Err(stopped) = shared.check_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(stopped.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn with_game_choices(sent: Options) -> Options {
    let shown = Config::load().options;
    let now = keep_picture().options;
    crate::config::laid_over(&shown, sent, &now)
}

pub fn keep_after_the_game(app: &AppHandle) {
    let mut ended = 0;
    while ended < 2 {
        std::thread::sleep(Duration::from_secs(2));
        ended = if game_running() { 0 } else { ended + 1 };
    }
    keep_picture();
    if !*app.state::<Arc<Shared>>().busy.lock().unwrap() {
        emit_status(app, "idle", "Ready");
    }
}

static KEEPING: Mutex<()> = Mutex::new(());

pub fn keep_picture() -> Config {
    let _one = KEEPING.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = Config::load();
    let data = cfg.data_dir();
    if one_setting::taken(&data, &cfg.options).is_none() && game_settings::changed_in_game(&data, &cfg.options).is_none() {
        return cfg;
    }
    system::follow_card(&data);
    let specs = system::specs();
    let mut taken = None;
    let saved = Config::update(|c| {
        if let Some(next) = game_settings::changed_in_game(&data, &c.options) {
            c.set_options(next);
        }
        taken = one_setting::taken(&data, &c.options);
        if let Some(t) = &mut taken {
            t.options = after_game(&c.options, t.options.clone(), &specs);
            c.set_options(t.options.clone());
        }
    });
    let Ok(kept) = saved else { return cfg };
    if let Some(t) = &taken {
        let _ = one_setting::agree(&data, t);
    }
    let _ = game_settings::apply(&kept.data_dir(), &kept.options);
    kept
}

fn steps(app: &AppHandle, shared: &Shared) -> Result<(), Failure> {
    let cfg = Config::load();
    let game_dir = cfg.game_dir.clone().ok_or_else(|| Failure::new("folder", "Add your game folder first."))?;
    match crate::folders::game(&game_dir) {
        crate::folders::Game::Good => {}
        crate::folders::Game::Other => return Err(Failure::new("folder", "The game is no longer in your game folder. Add the folder again.")),
        bad => return Err(Failure::new("folder", bad.text().unwrap_or_default())),
    }
    cfg.options.validate()?;
    if game_running() {
        return Err(if own_games(&cfg.install_dir).is_empty() {
            Failure::new("other-running", "Another copy of the game is running. Close it first.")
        } else {
            Failure::new("running", "The game is already running.")
        });
    }
    system::follow_card(&cfg.data_dir());
    let specs = system::specs();
    emit_status(app, "preparing", "Getting ready");
    prune_logs(&cfg);
    let logs = cfg.logs_dir();
    if let Err(missed) = crate::migrate(&cfg) {
        journal::note(&logs, &format!("old files could not be copied: {}", missed.reason));
        if let Some(message) = old_saves_missing(&cfg, &missed, shared) {
            return Err(Failure::new("other", message));
        }
    }
    if let crate::share::Left::Held(old) = crate::share::left() {
        if !shared.saves_held.swap(true, Ordering::SeqCst) {
            return Err(Failure::new("other", format!("{} If it fails again, the game starts without them.", crate::share::left_text(&old))));
        }
    }
    let cfg = keep_picture();

    emit_progress(app, "engine", "Installing the game engine", String::new(), 0, 0);
    engine::unpack(&cfg.install_dir)?;
    if asks_permission(&cfg, &specs, || read_heap(&engine::exe(&cfg.install_dir))) {
        return Err(Failure::new(PERMISSION, "Leila has a question before the first start."));
    }

    shared.check_cancelled()?;
    let sl = streamline_dir(&cfg);
    if (wants_dlss(&cfg, &specs) || wants_dlss_frames(&cfg, &specs)) && download::streamline_wanted(&sl) {
        emit_progress(app, "download", "Downloading NVIDIA DLSS files", "Connecting".into(), 0, 0);
        let mut report = |got: u64, total: u64| {
            emit_progress(app, "download", "Downloading NVIDIA DLSS files", format!("{} of {}", mb(got), mb(total)), got, total);
            !shared.cancelled.load(Ordering::SeqCst)
        };
        if let Err(e) = download::streamline(&sl, &mut report) {
            shared.check_cancelled()?;
            journal::note(&logs, &format!("download failed, DLSS files: {e}"));
            emit_progress(app, "download", "DLSS files could not be downloaded, so FSR is used this time", e, 0, 0);
        }
    } else if wants_dlss(&cfg, &specs) && download::streamline_ready(&sl) && download::ray_reconstruction_wanted(&sl) {
        emit_progress(app, "download", "Downloading NVIDIA Ray Reconstruction", "Connecting".into(), 0, 0);
        let mut report = |got: u64, total: u64| {
            emit_progress(app, "download", "Downloading NVIDIA Ray Reconstruction", format!("{} of {}", mb(got), mb(total)), got, total);
            !shared.cancelled.load(Ordering::SeqCst)
        };
        if let Err(e) = download::ray_reconstruction(&sl, &mut report) {
            shared.check_cancelled()?;
            journal::note(&logs, &format!("download failed, Ray Reconstruction: {e}"));
            emit_progress(app, "download", "Ray Reconstruction could not be downloaded: it stays off this time", e, 0, 0);
        }
    }

    if wants_mfg_unlocker(&cfg, &specs) && download::streamline_ready(&sl) {
        let dir = mfg_unlocker_dir(&cfg);
        if download::mfg_unlocker_ready(&dir).is_none() {
            emit_progress(app, "download", "Downloading frame generation files", "Connecting".into(), 0, 0);
            let mut report = |got: u64, total: u64| {
                emit_progress(app, "download", "Downloading frame generation files", format!("{} of {}", mb(got), mb(total)), got, total);
                !shared.cancelled.load(Ordering::SeqCst)
            };
            if let Err(e) = download::mfg_unlocker(&dir, &mut report) {
                shared.check_cancelled()?;
                journal::note(&logs, &format!("download failed, frame generation: {e}"));
                emit_progress(app, "download", "The frame generation files could not be downloaded, so FSR is used this time", e, 0, 0);
            }
        }
    }

    let xe = xess_dir(&cfg);
    let frames = loads_xess_frames(&cfg, &specs);
    if let Err(e) = if wants_xess(&cfg) || frames { xess::place(&xe) } else { Ok(()) } {
        journal::note(&logs, &format!("the XeSS files could not be unpacked: {e}"));
    }
    if (wants_xess(&cfg) && !download::xess_ready(&xe)) || (frames && !download::xess_frames_ready(&xe)) {
        emit_progress(app, "download", "Downloading Intel XeSS files", "Connecting".into(), 0, 0);
        let mut report = |got: u64, total: u64| {
            emit_progress(app, "download", "Downloading Intel XeSS files", format!("{} of {}", mb(got), mb(total)), got, total);
            !shared.cancelled.load(Ordering::SeqCst)
        };
        if let Err(e) = download::xess(&xe, frames, &mut report) {
            shared.check_cancelled()?;
            journal::note(&logs, &format!("download failed, XeSS files: {e}"));
            let title = if frames && (!wants_xess(&cfg) || download::xess_ready(&xe)) {
                "XeSS frame generation could not be downloaded, so FSR adds the frames this time"
            } else {
                "XeSS files could not be downloaded, so FSR is used this time"
            };
            emit_progress(app, "download", title, e, 0, 0);
        }
    }

    shared.check_cancelled()?;
    let core = engine::dir(&cfg.install_dir).join("D3D12").join("D3D12Core.dll");
    let must = specs.os_build < 22000;
    if std::fs::metadata(&core).map_or(true, |m| m.len() != AGILITY_CORE_SIZE) {
        emit_progress(app, "download", "Downloading a Windows graphics update", "About 35 MB, once".into(), 0, 0);
        let (done, text) = finish(command(&cfg, &specs, &engine::exe(&cfg.install_dir)).arg("get-d3d12"), shared)?;
        if !done {
            let reason = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no reason given");
            journal::note(&logs, &format!("Windows graphics update failed: {reason}"));
        }
        if must && (!done || !core.is_file()) {
            return Err(Failure::new("blocked", "Windows 10 needs a small graphics update from Microsoft, and it could not be installed. Check that your antivirus is not blocking Leila, then try again."));
        }
    }

    shared.check_cancelled()?;
    match crate::workshop::before_start(&cfg) {
        Ok(notes) => notes.iter().for_each(|n| journal::note(&logs, &format!("workshop: {n}"))),
        Err(e) => journal::note(&logs, &format!("the Workshop's mods could not be checked: {e}")),
    }
    emit_progress(app, "settings", "Applying your settings", String::new(), 0, 0);
    let cfg = keep_picture();
    if let Err(e) = game_settings::apply(&cfg.data_dir(), &cfg.options) {
        journal::note(&logs, &format!("game settings could not be written: {e}"));
    }
    let run = one_setting::Run::of(&cfg, &specs);
    let unwritten = match one_setting::write(&cfg.data_dir(), &cfg.options, Some(&run)) {
        Ok(()) => one_setting::Unwritten::default(),
        Err(e) => {
            journal::note(&logs, &format!("the choices shared with the F1 menu could not be written, so they are sent for this run: {e}"));
            one_setting::for_this_run(&cfg.data_dir(), &cfg.options, &run)
        }
    };

    shared.check_cancelled()?;
    let _ = app.emit("launch-mode", mode(&cfg, &specs));
    emit_progress(app, "game", "Starting the game", String::new(), 0, 0);
    let played = play(app, shared, &cfg, &specs, &game_dir, unwritten);
    if !game_running() {
        let cfg = keep_picture();
        let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
        let mut ran = shared.ran.lock().unwrap();
        let ask = ran.is_some() && may_ask(&cfg, presets::status(&cfg, &specs).best, *ran);
        if !ask || Config::update(|c| c.run_asked += 1).is_err() {
            *ran = None;
        }
    } else {
        *shared.ran.lock().unwrap() = None;
    }
    played
}

const AGILITY_CORE_SIZE: u64 = 4_874_024;

pub fn stop(shared: &Shared) {
    if !*shared.busy.lock().unwrap() || shared.held.load(Ordering::SeqCst) {
        return;
    }
    shared.cancelled.store(true, Ordering::SeqCst);
    if let Some(child) = shared.child.lock().unwrap().take() {
        end(child.id());
    }
    let engine = shared.engine.lock().unwrap().clone();
    if let Some(exe) = engine {
        engine_pids(&exe).into_iter().for_each(end);
    }
}

#[cfg(test)]
pub fn test_specs() -> system::Specs {
    tests::specs("NVIDIA GeForce RTX 2060 SUPER")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn the_packed_file_is_read_from_the_last_line() {
        assert_eq!(packed("Logs zipped (12 KB): C:/Leila/logs/a (1): b.zip\r"), Some("C:/Leila/logs/a (1): b.zip"));
        assert_eq!(packed("nothing"), None);
    }

    #[test]
    fn my_screen_picks_a_size_the_screen_can_show() {
        for (screen, size) in [
            ((3440, 1440), "3440x1440"),
            ((3840, 1600), "3840x1600"),
            ((5120, 2160), "3840x1600"),
            ((3840, 1080), "3840x1080"),
            ((3840, 1200), "3840x1200"),
            ((1920, 800), "1920x800"),
            ((5120, 1440), "5120x1440"),
            ((2560, 1080), "2560x1080"),
            ((3840, 2160), "3840x2160"),
            ((2560, 1600), "2560x1440"),
            ((1920, 1200), "1920x1080"),
            ((1366, 768), "1280x720"),
            ((0, 0), "1280x720"),
        ] {
            assert_eq!(screen_size(screen), size, "{screen:?}");
        }
        assert!(wide_screen((3440, 1440)) && !wide_screen((1920, 1080)) && !wide_screen((0, 0)));
    }

    #[test]
    fn shader_heap_reads_from_nv_profile() {
        let unset = "leila.exe: in no profile, shader heap not set (the driver's 512 MiB); lookup \"leila.exe\"\n";
        let old = |set, mb| Some(Heap { set, mb, cache: None, cache_ok: false });
        assert_eq!(parse_heap(unset), old(false, None));
        let unset_in_profile = "leila.exe: profile \"Base\", matched application \"leila.exe\" (lookup \"leila.exe\"), shader heap not set (the driver's 512 MiB)\n";
        assert_eq!(parse_heap(unset_in_profile), old(false, None));
        let set = "leila.exe: profile \"Leila (shader heap)\", matched application \"leila.exe\" (lookup \"leila.exe\"), shader heap 2048 MiB (0x80000000)\n";
        assert_eq!(parse_heap(set), old(true, Some(2048)));
        assert_eq!(parse_heap(""), None);
        assert_eq!(parse_heap("Error: NvAPI_DRS_CreateSession failed (-3)"), None);
        assert_eq!((heap_mb(8192), heap_mb(10_240), heap_mb(12_288), heap_mb(24_576)), (1024, 1024, 2048, 2048));
    }

    #[test]
    fn the_permission_question_comes_once_and_only_on_nvidia() {
        let cfg = nv_cfg("permission");
        std::fs::create_dir_all(&cfg.install_dir).unwrap();
        let heap = |set| Some(Heap { set, mb: None, cache: None, cache_ok: false });
        let card = specs("NVIDIA GeForce RTX 2060 SUPER");
        assert!(asks_permission(&cfg, &card, || heap(false)));
        assert!(!asks_permission(&cfg, &card, || heap(true)) && !asks_permission(&cfg, &card, || None));
        let mut amd = specs("AMD Radeon RX 7800 XT");
        amd.gpu.as_mut().unwrap().vendor = "AMD".into();
        assert!(!asks_permission(&cfg, &amd, || heap(false)));
        skip_shader_heap(&cfg).unwrap();
        assert!(!asks_permission(&cfg, &card, || heap(false)));
        std::fs::remove_dir_all(&cfg.install_dir).unwrap();
    }

    const HEAP_ROW: &str = "leila.exe: profile \"Leila (shader heap)\", matched application \"leila.exe\" (lookup \"leila.exe\"), shader heap 2048 MiB (0x80000000)";

    fn status(global: &str, exe: &str) -> String {
        format!("global NVIDIA shader disk cache: {global}\r\n{HEAP_ROW}\r\nleila.exe: shader disk cache cap {exe}\r\n")
    }

    #[test]
    fn shader_cache_cap_reads_from_nv_profile() {
        let inherit = "not set (inherits global/driver default)";
        let heap = parse_heap(&status("cap not set (driver default)", inherit)).unwrap();
        assert_eq!((heap.set, heap.mb, heap.cache.as_deref(), heap.cache_ok), (true, Some(2048), Some("driver default"), false));
        assert_eq!(effective_cache(&status("cap Unlimited (0xFFFFFFFF)", inherit)), Some(Some(u32::MAX)));
        assert_eq!(effective_cache(&status("cap 4096 MiB (0x00001000)", inherit)), Some(Some(4096)));
        assert_eq!(effective_cache(&status("cap Disabled (0 MiB)", inherit)), Some(Some(0)));
        assert_eq!(effective_cache(&status("cap Unlimited (0xFFFFFFFF)", "4096 MiB (0x00001000)")), Some(Some(4096)));
        assert_eq!(effective_cache(&status("cap 4096 MiB (0x00001000)", "Unlimited (0xFFFFFFFF)")), Some(Some(u32::MAX)));
        assert_eq!(effective_cache(&status("could not be read (NvAPI_DRS_GetCurrentGlobalProfile failed (-3))", "16384 MiB (0x00004000)")), Some(Some(16384)));
        assert_eq!(effective_cache(&status("could not be read (NvAPI_DRS_GetCurrentGlobalProfile failed (-3))", inherit)), None);
        assert_eq!(effective_cache(&status("cap Unlimited (0xFFFFFFFF)", "could not be read (x)")), None);
        let old = parse_heap(&format!("{HEAP_ROW}\n")).unwrap();
        assert_eq!((old.set, old.cache, old.cache_ok), (true, None, false));
        assert_eq!(effective_cache(&format!("global NVIDIA shader disk cache: cap Unlimited (0xFFFFFFFF)\n{HEAP_ROW}\n")), None);
        let ok = |exe: &str| parse_heap(&status("cap not set (driver default)", exe)).map(|h| (h.cache.unwrap(), h.cache_ok));
        assert_eq!(ok("10239 MiB (0x000027FF)"), Some(("10239 MB".into(), false)));
        assert_eq!(ok("10240 MiB (0x00002800)"), Some(("10240 MB".into(), true)));
        assert_eq!(ok("10241 MiB (0x00002801)"), Some(("10241 MB".into(), true)));
        assert_eq!(ok("Unlimited (0xFFFFFFFF)"), Some(("Unlimited".into(), true)));
        assert_eq!(ok("Disabled (0 MiB)"), Some(("disabled".into(), false)));
    }

    #[test]
    fn only_the_newest_logs_of_each_kind_stay() {
        let mut names: Vec<String> = (1..=12).map(|i| format!("game-{}.log", 1000 + i)).collect();
        names.extend((1..=10).map(|i| format!("preload-{}.log", 2000 + i)));
        names.push("preload-2001.err.log".into());
        names.push("preload-2010.err.log".into());
        names.push("notes.txt".into());
        let old = old_logs(&names);
        assert_eq!(old.iter().filter(|n| n.starts_with("game-")).count(), 4);
        assert!(old.contains(&"game-1001.log".to_string()) && !old.contains(&"game-1012.log".to_string()));
        assert!(old.contains(&"preload-2001.log".to_string()) && old.contains(&"preload-2001.err.log".to_string()));
        assert!(!old.contains(&"preload-2010.err.log".to_string()));
        assert!(!old.iter().any(|n| n == "notes.txt"));
    }

    #[test]
    fn logs_go_to_the_chosen_logs_folder() {
        let root = std::env::temp_dir().join(format!("leila-logs-folder-{}", std::process::id()));
        let cfg = Config { install_dir: root.join("install"), logs_folder: Some(root.join("test logs")), ..Default::default() };
        let (path, _) = log_file(&cfg, "preload").unwrap();
        assert_eq!(path.parent(), Some(root.join("test logs").as_path()));
        assert!(!root.join("install").join("logs").exists());
        for i in 1..=12 {
            std::fs::write(root.join("test logs").join(format!("game-{}.log", 1000 + i)), "").unwrap();
        }
        prune_logs(&cfg);
        assert!(!root.join("test logs/game-1001.log").exists() && root.join("test logs/game-1012.log").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    pub fn specs(card: &str) -> system::Specs {
        system::Specs {
            cpu: "test".into(),
            cores: 8,
            threads: 16,
            avx2: true,
            avx512: false,
            avx2_half: false,
            ram_mb: 16_000,
            gpu: Some(system::Gpu { name: card.into(), vram_mb: 8_000, vendor: "NVIDIA".into(), device_id: 0, shared_mb: 0, integrated: false }),
            os: "Windows 11".into(),
            os_build: 26_200,
            hybrid: false, on_battery: false, battery_saver: false,
            page_file: None,
            platform: Default::default(),
        }
    }

    #[test]
    fn a_card_without_enhanced_barriers_is_named_from_the_log() {
        let dir = std::env::temp_dir().join(format!("leila-barriers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("preload.log");
        std::fs::write(&log, "ERROR leila_gpu::host: host device: no D3D12 device; command lists will not run error=the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which the layer requires (0x887A0004)\n").unwrap();
        assert_eq!(refusal(&log), Some(NO_ENHANCED_BARRIERS));
        std::fs::write(&log, "INFO host device: D3D12 device made\n").unwrap();
        assert_eq!(refusal(&log), None);
        assert_eq!(refusal(&dir.join("missing.log")), None);
        let pc = specs("NVIDIA GeForce GTX 1660");
        assert_eq!(unsupported_gpu_message(&pc, &log), TOO_OLD);
        std::fs::write(&log, "ERROR host device: unsupported GPU: it reports no DirectX ray tracing (DXR tier not supported), and leila needs DXR\n").unwrap();
        assert_eq!(unsupported_gpu_message(&pc, &log), NO_RAY_TRACING);
        std::fs::write(&log, "WARN skipping adapter error=the host device has no D3D12 enhanced barriers\nERROR host device: unsupported GPU: it does not support mesh shaders, which\n").unwrap();
        assert_eq!(unsupported_gpu_message(&pc, &log), TOO_OLD);
        std::fs::write(&log, "ERROR host device: the D3D12 device was made, but creating the copy fence failed\n").unwrap();
        assert_eq!(unsupported_gpu_message(&pc, &log), NO_DEVICE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rdna1_exit_78_names_the_missing_shader_capabilities() {
        let mut pc = specs("AMD Radeon RX 5600 XT");
        pc.gpu.as_mut().unwrap().vendor = "AMD".into();
        pc.gpu.as_mut().unwrap().device_id = 0x731f;
        let msg = unsupported_gpu_message(&pc, Path::new("missing.log"));
        assert!(msg.contains("RX 5000"));
    }

    #[test]
    fn a_closed_game_is_explained_without_numbers() {
        for (kind, word) in [(Kind::Card, "graphics driver"), (Kind::Memory, "ran out of memory"), (Kind::Load, "could not load a file"), (Kind::Unknown, "Report a problem")] {
            for starting in [true, false] {
                let Failure { message: text, playing, .. } = closed(&kind, starting);
                assert_eq!(playing, !starting);
                assert!(text.contains(word), "{text}");
                assert!(!text.chars().any(|c| c.is_ascii_digit()), "{text}");
                assert_eq!(text.contains("while starting"), starting);
            }
        }
    }

    #[test]
    fn every_failure_names_its_next_step() {
        let blocked = |e: i32| start_error(std::io::Error::from_raw_os_error(e)).code;
        assert_eq!((blocked(225), blocked(2), blocked(5)), ("blocked", "blocked", "other"));
        assert_eq!(Failure::from(engine::REMOVED.to_string()).code, "blocked");
        assert_eq!(Failure::from("disk full".to_string()).code, "other");
        for (kind, id) in [(Kind::Card, "driver"), (Kind::Memory, "memory"), (Kind::Load, "files"), (Kind::Unknown, "closed")] {
            assert_eq!(closed(&kind, true).code, id);
        }
        let mut pc = specs("NVIDIA GeForce GTX 1660");
        assert_eq!(unsupported_gpu(&pc, Path::new("missing.log")).code, "driver");
        pc.gpu.as_mut().unwrap().vendor = "AMD".into();
        pc.gpu.as_mut().unwrap().name = "AMD Radeon RX 5600 XT".into();
        pc.gpu.as_mut().unwrap().device_id = 0x731f;
        assert_eq!(unsupported_gpu(&pc, Path::new("missing.log")).code, "old-card");
    }

    #[test]
    fn a_start_without_the_window_stops_for_every_question() {
        let good = || Vec::new();
        let bad = |id: &str| {
            let id = id.to_string();
            move || vec![prereqs::Check { id, name: "Name".into(), ok: false, required: true, detail: "Why.".into(), fix: None }]
        };
        let cfg = Config { game_dir: Some("game".into()), ..Default::default() };
        assert_eq!(held_back(&cfg, true, good), None);
        assert_eq!(held_back(&cfg, false, good), Some(Hold::Wait));
        assert_eq!(held_back(&cfg, true, bad("build")), Some(Hold::Tell(Failure::new("folder", "Why."))));
        assert_eq!(held_back(&cfg, false, bad("windows")), Some(Hold::Tell(Failure::new("other", "Name: Why."))));
        for ask in [|c: &mut Config| c.ask_wish = true, |c: &mut Config| c.show_picker = true, |c: &mut Config| c.offer_import = true, |c: &mut Config| c.game_dir = None] {
            let mut asking = cfg.clone();
            ask(&mut asking);
            assert_eq!(held_back(&asking, true, || panic!("no check is needed")), Some(Hold::Ask));
        }
    }

    fn env(cfg: &Config, s: &system::Specs) -> HashMap<String, String> {
        one_setting::whole(cfg, s).into_iter().collect()
    }

    fn nv_cfg(name: &str) -> Config {
        let mut cfg = Config::default();
        cfg.install_dir = std::env::temp_dir().join(format!("leila-launch-{name}-{}", std::process::id()));
        cfg
    }

    #[test]

    fn unused_video_memory_is_given_back_unless_turned_off() {
        let mut cfg = Config::default();

        for vendor in ["NVIDIA", "AMD", "Intel"] {
            let mut card = specs("NVIDIA GeForce RTX 3070");

            card.gpu.as_mut().unwrap().vendor = vendor.into();

            let on = env(&cfg, &card);

            assert!(switches::MEMORY_BACK.iter().all(|k| on.get(*k).map(String::as_str) == Some("1")), "{vendor}");
        }

        cfg.options.fixes.insert("LEILA_CARD_ROOM".into(), true);

        let off = env(&cfg, &specs("NVIDIA GeForce RTX 3070"));

        assert!(switches::MEMORY_BACK.iter().all(|k| off.get(*k).map(String::as_str) != Some("1")));
    }

    #[test]
    fn the_graphics_heap_stays_with_the_one_engine_that_moves_it_unasked() {
        assert_eq!(switches::heap_stays("leila-2.5.0-44a46abc"), Some(("LEILA_CARD_WINDOW_LEAVE", "0")));
        for newer in ["leila-2.5.1-0123abcd", "leila-2.6.0-44a46abd", "none", ""] {
            assert_eq!(switches::heap_stays(newer), None, "{newer}");
        }
        let sent = env(&Config::default(), &specs("NVIDIA GeForce RTX 2060 SUPER"));
        let wanted = switches::heap_stays(&engine::build()).map(|(_, v)| v);
        assert_eq!(sent.get("LEILA_CARD_WINDOW_LEAVE").map(String::as_str), wanted);
    }

    #[test]
    fn script_mods_are_started_only_when_there_are_some_and_the_players_word_wins() {
        let sent = |own: Option<&str>, own_dir: Option<&str>, ours: Option<&str>| {
            let mut cmd = Command::new("x");
            scripts(&mut cmd, own.map(Into::into), own_dir.map(Into::into), ours.map(PathBuf::from));
            let mut all: Vec<_> = cmd.get_envs().map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.unwrap_or_default().to_string_lossy())).collect();
            all.sort();
            all
        };
        assert!(sent(None, None, None).is_empty() && sent(None, Some("D:/v"), None).is_empty());
        assert_eq!(sent(None, None, Some("C:/w/vise")), ["LEILA_VISE=1", "LEILA_VISE_DIR=C:/w/vise"]);
        assert_eq!(sent(Some("0"), None, Some("C:/w/vise")), ["LEILA_VISE=0"]);
        assert_eq!(sent(Some("1"), Some("D:/v"), Some("C:/w/vise")), ["LEILA_VISE=1", "LEILA_VISE_DIR=D:/v"]);
    }

    #[test]
    fn the_engine_is_started_as_measured() {
        let cfg = Config::default();
        assert_eq!(args(&cfg, Path::new("g.exe")), ["run", "g.exe", "--execute", "--console", "series-s"]);
        let mut x = Config::default();
        x.options.console = "series-x".into();
        assert_eq!(args(&x, Path::new("g.exe"))[4], "series-x");
    }

    #[test]
    fn the_measured_switches_always_reach_the_engine_and_win() {
        let mut cfg = nv_cfg("measured");
        cfg.options.fixes.insert("LEILA_UPLOAD_AHEAD".into(), false);
        let e = env(&cfg, &specs("NVIDIA GeForce RTX 2060 SUPER"));
        for (k, v) in switches::PERFORMANCE.iter().chain(switches::ALWAYS) {
            assert_eq!(e.get(*k).map(String::as_str), Some(*v), "{k}");
        }
        for (k, _) in switches(&cfg, &specs("NVIDIA GeForce RTX 2060 SUPER")) {
            assert!(!switches::fixed(&k), "{k}");
        }
    }

    #[test]
    fn slower_cores_are_used_only_where_the_processor_has_them() {
        let cfg = nv_cfg("cores");
        let mut pc = specs("NVIDIA GeForce RTX 2060 SUPER");
        let alike = env(&cfg, &pc);
        assert!(!alike.contains_key("LEILA_JOB_CORES"));
        pc.platform.slow_cores = true;
        let mut mixed = env(&cfg, &pc);
        assert_eq!(mixed.remove("LEILA_JOB_CORES").as_deref(), Some("ready"));
        assert_eq!(mixed, alike);
    }

    #[test]
    fn the_thread_choice_reaches_the_engine() {
        let mut cfg = nv_cfg("threads");
        let mut pc = specs("NVIDIA GeForce RTX 2060 SUPER");
        let sent = |cfg: &Config, pc: &system::Specs| env(cfg, pc).remove(switches::THREADS);
        assert_eq!(sent(&cfg, &pc).as_deref(), Some("6"));
        pc.threads = 24;
        assert_eq!(sent(&cfg, &pc).as_deref(), Some("8"));
        cfg.options.cpu_threads = 12;
        cfg.options.validate().unwrap();
        assert_eq!(sent(&cfg, &pc).as_deref(), Some("12"));
        cfg.options.cpu_threads = 7;
        assert!(cfg.options.validate().is_err());
    }

    #[test]
    fn the_newer_speed_switches_go_off_together() {
        for card in ["NVIDIA GeForce RTX 2060 SUPER", "AMD Radeon RX 9070 XT"] {
            let mut pc = specs(card);
            pc.platform.slow_cores = true;
            if card.starts_with("AMD") {
                pc.gpu.as_mut().unwrap().vendor = "AMD".into();
            }
            let cfg = nv_cfg("plain");
            let usual = env(&cfg, &pc);
            assert!(switches::PLAIN_SPEED_OFF.iter().all(|k| usual.contains_key(*k)), "{card}");
            let mut off = cfg.clone();
            off.options.fixes.insert(switches::PLAIN_SPEED.into(), true);
            let mut wanted = usual.clone();
            wanted.retain(|k, _| !switches::PLAIN_SPEED_OFF.contains(&k.as_str()));
            wanted.extend(switches::ON_IN_THE_ENGINE.iter().map(|k| (k.to_string(), "0".to_string())));
            assert_eq!(env(&off, &pc), wanted, "{card}");
            off.options.fixes.insert("LEILA_MESH_LEAN".into(), true);
            off.options.fixes.insert("LEILA_CARD_WINDOW".into(), true);
            assert_eq!(env(&off, &pc), wanted, "{card}");
            let mut sent: Vec<String> = environment(&off, &pc).into_iter().map(|(k, _)| k).collect();
            let all = sent.len();
            sent.sort();
            sent.dedup();
            assert_eq!(sent.len(), all, "{card}: a switch is sent twice");
            for both in [false, true] {
                let mut safe = cfg.clone();
                safe.options.fixes.insert(switches::SAFE_PICTURE.into(), true);
                safe.options.fixes.insert(switches::PLAIN_SPEED.into(), both);
                let safe = env(&safe, &pc);
                assert!(!safe.contains_key(switches::PLAIN_SPEED) && !safe.contains_key(switches::SAFE_PICTURE));
                assert!(switches::PLAIN_SPEED_OFF.iter().all(|k| safe.get(*k).is_none_or(|v| v == "0")), "{card}");
                assert!(switches::ON_IN_THE_ENGINE.iter().all(|k| safe.get(*k).is_some_and(|v| v == "0")), "{card}");
            }
        }
    }

    #[test]
    fn the_default_options_give_the_measured_player_switches() {
        let cfg = nv_cfg("defaults");
        let sl = streamline_dir(&cfg);
        download::fake_streamline(&sl);
        let e = env(&cfg, &specs("NVIDIA GeForce RTX 2060 SUPER"));
        assert_eq!(e["LEILA_RESOLUTION"], "1920x1080");
        assert_eq!(e["LEILA_UPSCALER"], "dlss");
        assert_eq!(e["LEILA_UPSCALER_SCALE"], "0.72");
        assert_eq!(e["LEILA_FRAME_GENERATOR"], "fsr");
        assert_eq!(e["LEILA_FRAME_GENERATION"], "2");
        assert_eq!(e["LEILA_TEXTURE_DETAIL"], "1");
        assert_eq!(e["LEILA_SHARPENING"], "0.3");
        assert_eq!(e["LEILA_REFLEX"], "boost");
        assert_eq!(e["LEILA_FRAME_RATE"], "1000");
        assert_eq!((e["LEILA_DISCORD"].as_str(), e["LEILA_DISCORD_APP_ID"].as_str()), ("1", DISCORD_APP));
        assert_eq!(e["LEILA_DISPLAY_MODE"], "borderless");
        assert!(e["LEILA_CACHE_DIR"].contains("caches"));
        for k in ["LEILA_PROMPTS", "LEILA_CONTROLS", "LEILA_PERF_OVERLAY", "LEILA_MNK", "LEILA_FULLSCREEN", "LEILA_PRELOAD_THREADS"] {
            assert!(!e.contains_key(k), "{k}");
        }
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
    }

    #[test]
    fn a_frame_rate_limit_is_held_and_no_limit_sends_nothing_more() {
        let mut cfg = nv_cfg("limit");
        let pc = specs("NVIDIA GeForce RTX 2060 SUPER");
        assert!(!env(&cfg, &pc).contains_key("LEILA_FRAME_CAP_PACE"));
        for limit in [20, 30, 40, 45, 60, 90, 120] {
            cfg.options.fps_cap = limit;
            cfg.options.validate().unwrap();
            let e = env(&cfg, &pc);
            assert_eq!((e["LEILA_FRAME_RATE"].clone(), e["LEILA_FRAME_CAP_PACE"].as_str()), (limit.to_string(), "1"));
        }
    }

    #[test]
    fn automatic_texture_detail_goes_over_the_chosen_level() {
        let mut cfg = nv_cfg("texture-auto");
        let pc = specs("NVIDIA GeForce RTX 2060 SUPER");
        cfg.options.texture_auto = true;
        assert_eq!(env(&cfg, &pc)["LEILA_TEXTURE_DETAIL"], "auto");
        cfg.options.texture_auto = false;
        assert_eq!(env(&cfg, &pc)["LEILA_TEXTURE_DETAIL"], "1");
        cfg.options.texture_near = true;
        assert_eq!(env(&cfg, &pc)["LEILA_TEXTURE_DETAIL"], "full up close");
    }

    #[test]
    fn options_shared_with_the_game_menu_are_never_sent() {
        let mut cfg = nv_cfg("shared-options");
        cfg.options.fps_cap = 40;
        for card in ["NVIDIA GeForce RTX 2060 SUPER", "AMD Radeon RX 7800 XT"] {
            let e = env(&cfg, &specs(card));
            for key in ["LEILA_ANTILAG2", "LEILA_TURN_FIX", "LEILA_NO_LETTERBOX", "LEILA_GAME_LANGUAGE", "LEILA_ADS_SENS", "LEILA_FIRST_PERSON"] {
                assert!(!e.contains_key(key), "{card} {key}");
            }
        }
    }

    #[test]
    fn the_frame_generation_mod_is_for_rtx_30_and_for_more_frames_on_rtx_40() {
        let mut cfg = nv_cfg("mfg");
        cfg.options.frame_gen = "dlss".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 2060 SUPER")));
        assert!(wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 3080")));
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 4070")));
        cfg.options.frame_gen_x = 4;
        assert!(wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 4070")));
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 5070")));
        cfg.options.frame_pacing = "leila".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 4070")));
        cfg.options.frame_pacing = "streamline".into();
        cfg.options.frame_gen_x = 2;
        let e = env(&cfg, &specs("NVIDIA GeForce RTX 3080"));
        assert_eq!(e["LEILA_FRAME_GENERATOR"], "fsr");
        assert!(!e.contains_key("LEILA_MFG_UNLOCKER_DLL"));
        cfg.options.frame_gen = "fsr".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 3080")));
        cfg.options.frame_gen = "dlss".into();
        cfg.options.upscaler = "off".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 3080")));
    }

    #[test]
    fn a_card_without_dlss_gets_fsr_and_no_reflex() {
        let cfg = nv_cfg("amd");
        let mut amd = specs("AMD Radeon RX 7800 XT");
        amd.gpu.as_mut().unwrap().vendor = "AMD".into();
        let e = env(&cfg, &amd);
        assert_eq!(e["LEILA_UPSCALER"], "fsr");
        assert_eq!(e["LEILA_FRAME_GENERATOR"], "fsr");
        assert!(!e.contains_key("LEILA_REFLEX"));
        assert!(!e.contains_key("LEILA_LAZY_HOST_LISTS"));
        assert!(switches::FAST_MATH.iter().all(|k| !e.contains_key(*k)));
        assert!(!e.contains_key("LEILA_SHADER_OPT"));
        assert_eq!(e["LEILA_WATER_DIRECT"], "1");
        amd.gpu.as_mut().unwrap().name = "AMD Radeon RX 6750 XT".into();
        let older = env(&cfg, &amd);
        assert_eq!(older["LEILA_WATER_DIRECT"], "1");
        assert!(switches::FAST_MATH.iter().chain(switches::OLDER_RADEON_OFF).all(|k| !older.contains_key(*k)));
        assert!(switches::RADEON_WATER_NEEDS.iter().all(|k| older[*k] == "1"));
        assert!(!older.contains_key("LEILA_DOF"));
        let mut safe = cfg.clone();
        safe.options.fixes.insert("LEILA_SAFE_PICTURE".into(), true);
        let safe = env(&safe, &amd);
        assert!(switches::RADEON_WATER_NEEDS.iter().all(|k| safe[*k] == "1"));
        assert_eq!((safe["LEILA_WATER_DIRECT"].as_str(), safe["LEILA_SHADER_REPLACE"].as_str()), ("1", "0"));
        assert!(!safe.contains_key("LEILA_HEAP_DIRECT") && !safe.contains_key("LEILA_ASYNC_COMPUTE"));
        assert!(!older.contains_key("LEILA_SHADER_OPT"));
        amd.gpu.as_mut().unwrap().name = "AMD Radeon RX 9070 XT".into();
        let newer = env(&cfg, &amd);
        assert!(switches::FAST_MATH.iter().chain(switches::OLDER_RADEON_OFF).all(|k| newer.contains_key(*k)));
        assert!(!newer.contains_key("LEILA_SHADER_OPT"));
        assert_eq!(newer["LEILA_WATER_DIRECT"], "1");
        assert!(!env(&cfg, &specs("NVIDIA GeForce RTX 4070")).contains_key("LEILA_WATER_DIRECT"));
        assert_eq!(env(&cfg, &specs("NVIDIA GeForce RTX 4070"))["LEILA_SHADER_OPT"], "66091263");
    }

    #[test]
    fn the_used_card_is_sent_only_where_there_is_a_choice() {
        let card = |id: &str| (id.to_string(), String::new());
        assert_eq!(card_to_send("10de:1f06", &[card("10de:1f06")]), None);
        assert_eq!(card_to_send("1002:73df", &[card("10de:1f06"), card("1002:73df")]).as_deref(), Some("1002:73df"));
        assert_eq!(card_to_send("", &[card("10de:1f06"), card("1002:73df")]), None);
    }

    #[test]
    fn only_a_line_of_the_comparison_is_shown() {
        assert_eq!(compared_line("Leila compare | uploads\r\nmore\r\n").as_deref(), Some("Leila compare | uploads"));
        assert_eq!(compared_line("something else"), None);
        assert_eq!(compared_line(""), None);
        assert_eq!(compared_line(&format!("Leila compare {}", "x".repeat(500))), None);
    }

    #[test]
    fn water_direct_uses_vendor_only() {
        let cfg = nv_cfg("water-vendor");
        for (name, integrated) in [
            ("AMD Radeon RX 5700 XT", false), ("AMD Radeon RX 580", false),
            ("Radeon Pro W6600M", false), ("AMD Radeon 780M", true),
            ("AMD Radeon Graphics", true), ("", false), ("unknown", true),
        ] {
            let mut s = specs(name);
            let gpu = s.gpu.as_mut().unwrap();
            gpu.vendor = "AMD".into();
            gpu.integrated = integrated;
            assert_eq!(env(&cfg, &s)["LEILA_WATER_DIRECT"], "1", "{name}");
        }
        for vendor in ["NVIDIA", "Intel", "Other"] {
            let mut s = specs("AMD Radeon RX 6750 XT");
            s.gpu.as_mut().unwrap().vendor = vendor.into();
            assert!(!env(&cfg, &s).contains_key("LEILA_WATER_DIRECT"));
        }
    }

    #[test]
    fn xess_starts_once_its_file_is_there() {
        let mut cfg = nv_cfg("xess");
        cfg.options.upscaler = "xess".into();
        cfg.options.frame_gen = "dlss".into();
        assert!(cfg.options.validate().is_ok());
        let card = specs("NVIDIA GeForce RTX 2060 SUPER");
        let _ = std::fs::remove_dir_all(xess_dir(&cfg));
        let e = env(&cfg, &card);
        assert_eq!(e["LEILA_UPSCALER"], "fsr");
        assert!(!e.contains_key("LEILA_XESS_PATH") && mode(&cfg, &card).pending);
        download::fake_xess(&xess_dir(&cfg));
        let e = env(&cfg, &card);
        assert_eq!((e["LEILA_UPSCALER"].as_str(), e["LEILA_FRAME_GENERATOR"].as_str()), ("xess", "fsr"));
        assert!(e.contains_key("LEILA_XESS_PATH") && e.contains_key("LEILA_UPSCALER_SCALE"));
        assert!(!e.contains_key("LEILA_DLSS_PRESET") && !mode(&cfg, &card).pending);
        std::fs::remove_dir_all(xess_dir(&cfg)).unwrap();
    }

    #[test]
    fn xess_frames_start_once_their_files_are_there() {
        let mut cfg = nv_cfg("xess-frames");
        cfg.options.upscaler = "fsr".into();
        cfg.options.frame_gen = "xess".into();
        cfg.options.frame_gen_x = 4;
        assert!(cfg.options.validate().is_ok());
        let card = specs("NVIDIA GeForce RTX 2060 SUPER");
        let _ = std::fs::remove_dir_all(xess_dir(&cfg));
        let e = env(&cfg, &card);
        assert_eq!((e["LEILA_FRAME_GENERATOR"].as_str(), e["LEILA_FRAME_GENERATION"].as_str()), ("fsr", "2"));
        assert!(!e.contains_key("LEILA_XESS_PATH") && mode(&cfg, &card).pending);
        assert_eq!(mode(&cfg, &card).why, Some("files"));
        download::fake_xess_frames(&xess_dir(&cfg));
        let e = env(&cfg, &card);
        assert_eq!((e["LEILA_UPSCALER"].as_str(), e["LEILA_FRAME_GENERATOR"].as_str(), e["LEILA_FRAME_GENERATION"].as_str()), ("fsr", "xess", "2"));
        assert!(e.contains_key("LEILA_XESS_PATH") && !e.contains_key("LEILA_FG_BACKEND") && !mode(&cfg, &card).pending);
        assert_eq!(mode(&cfg, &card).why, None);
        let mut arc = specs("Intel(R) Arc(TM) B580 Graphics");
        arc.gpu.as_mut().unwrap().vendor = "Intel".into();
        assert_eq!(env(&cfg, &arc)["LEILA_FRAME_GENERATION"], "4");
        cfg.options.upscaler = "off".into();
        assert!(!wants_xess_frames(&cfg, &card));
        assert_eq!(env(&cfg, &card)["LEILA_FRAME_GENERATION"], "0");
        std::fs::remove_dir_all(xess_dir(&cfg)).unwrap();
    }

    #[test]
    fn a_kind_picked_in_the_game_becomes_one_this_card_has() {
        let base = crate::config::Options { frame_gen: "off".into(), upscaler: "auto".into(), ..Default::default() };
        let picked = |kind: &str| crate::config::Options { frame_gen: kind.into(), frame_gen_x: 4, ..base.clone() };
        let kept = |kind: &str, card: &str| after_game(&base, picked(kind), &specs(card)).frame_gen;
        assert_eq!(kept("dlss", "NVIDIA GeForce RTX 4070"), "dlss");
        assert_eq!(kept("dlss", "NVIDIA GeForce RTX 2060 SUPER"), "fsr");
        assert_eq!(kept("xess", "NVIDIA GeForce RTX 2060 SUPER"), "xess");
        let count = |kind: &str, card: &system::Specs| after_game(&base, picked(kind), card).frame_gen_x;
        let rtx = specs("NVIDIA GeForce RTX 4070");
        assert_eq!((count("dlss", &rtx), count("xess", &rtx), count("fsr", &rtx)), (4, 2, 2));
        let mut arc = specs("Intel(R) Arc(TM) B580 Graphics");
        arc.gpu.as_mut().unwrap().vendor = "Intel".into();
        assert_eq!(count("xess", &arc), 4);
    }

    #[test]
    fn four_times_with_fsr_needs_its_own_switch() {
        let mut cfg = nv_cfg("fsr-four");
        cfg.options.upscaler = "fsr".into();
        cfg.options.frame_gen = "fsr".into();
        cfg.options.frame_gen_x = 4;
        let card = specs("NVIDIA GeForce RTX 2060 SUPER");
        let count = |cfg: &Config| env(cfg, &card)["LEILA_FRAME_GENERATION"].clone();
        assert_eq!(count(&cfg), "2");
        cfg.options.fsr_multi = true;
        assert_eq!((count(&cfg).as_str(), env(&cfg, &card)["LEILA_FSR_MULTI"].as_str()), ("4", "1"));
        assert_eq!(env(&cfg, &card)["LEILA_FSR_MULTI_BESIDE"], "1");
        assert_eq!(after_game(&crate::config::Options::default(), cfg.options.clone(), &card).frame_gen_x, 4);
        cfg.options.frame_gen_x = 3;
        assert_eq!(count(&cfg), "2");
    }

    #[test]
    fn my_screen_keeps_the_size_that_a_saved_setup_had() {
        for (screen, kept) in [((2560, 1080), "1080"), ((3840, 1600), "3440x1440"), ((5120, 2160), "5120x1440"), ((3440, 1440), "auto"), ((2560, 1440), "auto")] {
            let mut o = crate::config::Options { resolution: "auto".into(), ..Default::default() };
            same_screen(&mut o, screen);
            assert_eq!(o.resolution, kept, "{screen:?}");
            o.validate().unwrap();
        }
    }

    #[test]
    fn a_frame_warp_file_that_is_gone_is_not_handed_on() {
        let mut cfg = nv_cfg("warp-gone");
        cfg.warp_file = Some(std::env::temp_dir().join("leila-no-such-file.dll"));
        assert!(!env(&cfg, &specs("NVIDIA GeForce RTX 2060 SUPER")).contains_key("LEILA_FRAMEWARP_DLL"));
    }

    #[test]
    fn every_kind_of_the_menu_starts_from_the_launcher_too() {
        let mut cfg = nv_cfg("frame-kinds");
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
        let mut amd = specs("AMD Radeon RX 7800 XT");
        amd.gpu.as_mut().unwrap().vendor = "AMD".into();
        let sent = |cfg: &Config, card: &system::Specs| {
            let e = env(cfg, card);
            assert!(!e.contains_key("LEILA_FG_BACKEND"));
            (e["LEILA_FRAME_GENERATOR"].clone(), e["LEILA_FRAME_GENERATION"].clone())
        };
        let want = |kind: &str, times: &str| (kind.to_string(), times.to_string());
        cfg.options.frame_gen = "mvfg".into();
        cfg.options.frame_gen_x = 5;
        cfg.options.validate().unwrap();
        assert_eq!(sent(&cfg, &amd), want("mvfg", "5"));
        cfg.options.frame_gen = "ditto".into();
        cfg.options.validate().unwrap();
        assert_eq!((sent(&cfg, &amd), mode(&cfg, &amd).why), (want("fsr", "2"), Some("ditto")));
        let dir = cfg.install_dir.join("dittosr");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(DITTO_DLL), "x").unwrap();
        assert_eq!((sent(&cfg, &amd), mode(&cfg, &amd).why), (want("ditto", "2"), None));
        assert_eq!(env(&cfg, &amd)["LEILA_DITTOSR_PATH"], dir.to_string_lossy());
        std::fs::remove_dir_all(&cfg.install_dir).unwrap();
    }

    #[test]
    fn dlss_frames_go_with_another_upscaler_on_cards_that_have_them() {
        let mut cfg = nv_cfg("dlss-frames-fsr");
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
        cfg.options.upscaler = "fsr".into();
        cfg.options.frame_gen = "dlss".into();
        cfg.options.frame_gen_x = 3;
        let card = specs("NVIDIA GeForce RTX 5070");
        assert_eq!((mode(&cfg, &card).kind, mode(&cfg, &card).pending), ("fsr", true));
        download::fake_streamline(&streamline_dir(&cfg));
        let m = mode(&cfg, &card);
        assert_eq!((m.up, m.kind, m.times, m.pending), ("fsr", "dlss", Some(3), false));
        assert!(nvidia_timing(&cfg, &card));
        for old in ["NVIDIA GeForce RTX 2060 SUPER", "NVIDIA GeForce RTX 3080"] {
            assert_eq!((mode(&cfg, &specs(old)).kind, nvidia_timing(&cfg, &specs(old))), ("fsr", false), "{old}");
        }
        std::fs::remove_dir_all(&cfg.install_dir).unwrap();
    }

    #[test]
    fn every_count_of_the_card_reaches_the_game() {
        let mut cfg = nv_cfg("mfg-six");
        cfg.options.frame_gen = "dlss".into();
        cfg.options.frame_gen_x = 6;
        assert!(cfg.options.validate().is_ok());
        let mut card = specs("NVIDIA GeForce RTX 5070");
        card.gpu.as_mut().unwrap().vram_mb = 12_000;
        let sl = streamline_dir(&cfg);
        let _ = std::fs::remove_dir_all(&sl);
        assert_eq!((mode(&cfg, &card).kind, mode(&cfg, &card).times), ("fsr", Some(2)));
        download::fake_streamline(&sl);
        assert_eq!((mode(&cfg, &card).kind, env(&cfg, &card)["LEILA_FRAME_GENERATION"].as_str()), ("dlss", "6"));
        std::fs::remove_dir_all(&sl).unwrap();
        cfg.options.frame_gen_x = 7;
        assert!(cfg.options.validate().is_err());
    }

    #[test]
    fn cards_and_windows_without_xess_frames_get_fsr() {
        let mut cfg = nv_cfg("xess-frames-not");
        cfg.options.frame_gen = "xess".into();
        download::fake_xess_frames(&xess_dir(&cfg));
        for (name, id) in [("Intel(R) Iris(R) Xe Graphics", 0), ("Intel(R) UHD Graphics 770", 0), ("Intel(R) HD Graphics 630", 0), ("Intel(R) Graphics", 0xA7AC)] {
            let mut old = specs(name);
            let gpu = old.gpu.as_mut().unwrap();
            (gpu.vendor, gpu.device_id) = ("Intel".into(), id);
            assert_eq!(env(&cfg, &old)["LEILA_FRAME_GENERATOR"], "fsr", "{name}");
            assert_eq!((mode(&cfg, &old).why, mode(&cfg, &old).pending), (Some("card"), false), "{name}");
        }
        let mut new = specs("Intel(R) Graphics");
        let gpu = new.gpu.as_mut().unwrap();
        (gpu.vendor, gpu.device_id) = ("Intel".into(), 0xB080);
        assert_eq!(env(&cfg, &new)["LEILA_FRAME_GENERATOR"], "xess");
        let mut windows = specs("NVIDIA GeForce RTX 4070");
        windows.os_build = 19042;
        assert_eq!(env(&cfg, &windows)["LEILA_FRAME_GENERATOR"], "fsr");
        assert_eq!(mode(&cfg, &windows).why, Some("windows"));
        std::fs::remove_dir_all(xess_dir(&cfg)).unwrap();
    }

    #[test]
    fn no_upscaler_means_no_frame_generation() {
        let mut cfg = nv_cfg("off");
        cfg.options.upscaler = "off".into();
        let e = env(&cfg, &specs("NVIDIA GeForce RTX 4070"));
        assert_eq!(e["LEILA_UPSCALER"], "off");
        assert_eq!(e["LEILA_FRAME_GENERATION"], "0");
        assert!(!e.contains_key("LEILA_UPSCALER_SCALE"));
    }

    #[test]
    fn missing_old_saves_stop_one_start_only() {
        let root = std::env::temp_dir().join(format!("leila-old-saves-{}", std::process::id()));
        let cfg = Config { install_dir: root.join("install"), ..Default::default() };
        let shared = Shared::default();
        let missed = |saves: Vec<PathBuf>| paths::Missed { saves, reason: "locked".into() };
        assert!(old_saves_missing(&cfg, &missed(Vec::new()), &shared).is_none());
        let old = missed(vec![PathBuf::from(r"\\?\D:\old\data")]);
        assert!(old_saves_missing(&cfg, &old, &shared).unwrap().contains(r"safe in D:\old\data."));
        assert!(old_saves_missing(&cfg, &old, &shared).is_none());
    }

    #[test]
    fn one_start_at_a_time() {
        let shared = Shared::default();
        shared.begin().unwrap();
        assert!(shared.begin().is_err());
        stop(&shared);
        assert!(shared.check_cancelled().is_err());
        *shared.busy.lock().unwrap() = false;
        shared.begin().unwrap();
        assert!(shared.check_cancelled().is_ok());
    }

    #[test]
    fn closing_waits_for_the_game_only_while_hdr_is_on() {
        let shared = Arc::new(Shared::default());
        assert_eq!(shared.close(true), Closing::Now);
        let held = shared.hold().unwrap();
        assert_eq!(shared.close(true), Closing::Now);
        drop(held);
        shared.begin().unwrap();
        assert_eq!(shared.close(false), Closing::Now);
        *shared.engine.lock().unwrap() = Some(PathBuf::from("no such engine"));
        assert_eq!(shared.close(true), Closing::AfterTheGame);
        assert!(shared.leaving.load(Ordering::SeqCst) && shared.check_cancelled().is_ok());
        *shared.engine.lock().unwrap() = None;
        assert_eq!(shared.close(true), Closing::AfterTheGame);
        let began = Instant::now();
        while shared.check_cancelled().is_ok() {
            assert!(began.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_helper_ends_when_the_player_cancels() {
        let shared = Shared::default();
        let mut quick = Command::new(shell::system32("cmd.exe"));
        let (ok, text) = finish(quick.args(["/C", "echo no 1>&2 & exit 3"]), &shared).unwrap();
        assert!(!ok && text.contains("no"));
        shared.cancelled.store(true, Ordering::SeqCst);
        let began = Instant::now();
        let mut slow = Command::new(shell::system32("ping.exe"));
        assert_eq!(finish(slow.args(["-n", "30", "127.0.0.1"]), &shared).unwrap_err().message, download::STOPPED);
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn leilas_own_helpers_are_not_the_game() {
        let pid = u32::MAX - 7;
        let helper = Helper::new(pid);
        assert!(is_helper(pid) && !is_helper(pid - 1));
        drop(helper);
        assert!(!is_helper(pid));
    }

    #[test]
    fn long_work_does_not_keep_the_lock() {
        let shared = Arc::new(Shared::default());
        let held = shared.hold().unwrap();
        assert!(shared.busy.try_lock().is_ok_and(|busy| *busy));
        assert_eq!(shared.begin().unwrap_err(), WORKING);
        assert_eq!(shared.require_idle().unwrap_err(), WORKING);
        assert!(shared.hold().is_err_and(|e| e == WORKING));
        stop(&shared);
        assert!(shared.check_cancelled().is_ok());
        drop(held);
        shared.begin().unwrap();
        assert!(shared.hold().is_err_and(|e| e.contains("Close the game")));
    }

    #[test]
    fn engines_are_told_apart_from_the_launcher() {
        let dir = std::env::temp_dir().join(format!("leila-engine-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("shader-replace")).unwrap();
        assert!(is_game_engine(&dir.join("leila.exe")));
        assert!(!is_game_engine(&std::env::temp_dir().join("nothing-here").join("leila.exe")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_games_from_this_install_can_be_closed() {
        let root = std::env::temp_dir().join(format!("leila-own-game-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = root.join("Leila");
        let place = |dir: PathBuf| {
            std::fs::create_dir_all(dir.join("amd")).unwrap();
            std::fs::write(dir.join("leila.exe"), "").unwrap();
            dir.join("leila.exe")
        };
        let (ours, legacy) = (place(install.join("engines").join("k1")), place(install.join("engine")));
        let (other, beside) = (place(root.join("Other").join("engines").join("k1")), place(install.join("tools")));
        assert!(is_own_game(&install, &ours) && is_own_game(&install, &legacy));
        assert!(!is_own_game(&install, &other) && !is_own_game(&install, &beside));
        assert!(!is_own_game(&install, &install.join("engines").join("gone").join("leila.exe")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn controls_saved_beside_an_older_engine_are_kept() {
        let cfg = nv_cfg("kept-controls");
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
        keep_controls(&cfg);
        assert!(!cfg.install_dir.exists());
        for (build, line) in [("k1", "invert_y = 1"), ("k2", "sensitivity = 2")] {
            let dir = cfg.install_dir.join("engines").join(build);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("controls.ini"), line).unwrap();
            std::fs::write(dir.join(CONTROLLERS), build).unwrap();
            std::thread::sleep(Duration::from_millis(30));
        }
        let kept = cfg.data_dir().join("7952987A");
        keep_controls(&cfg);
        assert_eq!(std::fs::read_to_string(kept.join("controls.ini")).unwrap(), "sensitivity = 2");
        assert_eq!(std::fs::read_to_string(kept.join(CONTROLLERS)).unwrap(), "k2");
        std::fs::write(cfg.install_dir.join("engines").join("k1").join("controls.ini"), "later").unwrap();
        keep_controls(&cfg);
        assert_eq!(std::fs::read_to_string(controls_ini(&cfg)).unwrap(), "sensitivity = 2");
        std::fs::remove_dir_all(&cfg.install_dir).unwrap();
    }

    #[test]
    fn controls_stay_in_a_folder_an_update_keeps() {
        let cfg = nv_cfg("controls");
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
        assert_eq!(controls_ini(&cfg), cfg.data_dir().join("7952987A").join("controls.ini"));
        let legacy = engine::legacy_dir(&cfg.install_dir).join("controls.ini");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "").unwrap();
        assert_eq!(controls_ini(&cfg), legacy);
        std::fs::write(cfg.install_dir.join("controls.ini"), "").unwrap();
        assert_eq!(controls_ini(&cfg), cfg.install_dir.join("controls.ini"));
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
    }
}
