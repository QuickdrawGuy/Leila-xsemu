use crate::config::{Config, GAME_EXE};
use crate::{download, engine, game_settings, prereqs, system};
use regex::Regex;
use serde::Serialize;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
}

#[derive(Default)]
pub struct Shared {
    pub child: Mutex<Option<Child>>,
    pub busy: Mutex<bool>,
}

pub fn emit_progress(app: &AppHandle, stage: &str, label: &str, detail: String, current: u64, total: u64) {
    let _ = app.emit(
        "progress",
        Progress { stage: stage.into(), label: label.into(), detail, current, total },
    );
}

pub fn emit_status(app: &AppHandle, state: &str, message: impl Into<String>) {
    let _ = app.emit("status", Status { state: state.into(), message: message.into() });
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

pub fn streamline_dir(cfg: &Config) -> std::path::PathBuf {
    cfg.nvidia_dir()
}

pub fn wants_dlss(cfg: &Config, specs: &system::Specs) -> bool {
    cfg.options.dlss != "off" && specs.gpu.as_ref().is_some_and(|g| g.vendor == "NVIDIA")
}

fn rtx_series(specs: &system::Specs) -> Option<u32> {
    specs.gpu.as_ref().and_then(system::rtx_series)
}

pub fn wants_mfg_unlocker(cfg: &Config, specs: &system::Specs) -> bool {
    wants_dlss(cfg, specs) && cfg.options.frame_gen == "dlss" && rtx_series(specs) == Some(3)
}

pub fn mfg_unlocker_dir(cfg: &Config) -> std::path::PathBuf {
    cfg.home_dir().join("mfg-unlocker")
}

fn dlss_card(specs: &system::Specs) -> bool {
    rtx_series(specs).is_some()
}

fn amd_switches(specs: &system::Specs) -> &'static [(&'static str, &'static str)] {
    if specs.gpu.as_ref().is_some_and(|g| g.vendor == "AMD") {
        &[("LEILA_VIEW_START_REMAINDER", "0"), ("LEILA_SIZE_FROM_TABLE", "1"), ("LEILA_RELAY_COPY", "0")]
    } else {
        &[]
    }
}

pub fn environment(cfg: &Config, specs: &system::Specs) -> Vec<(String, String)> {
    let mut env = vec![
        ("LEILA_HOME".to_string(), cfg.home_dir().to_string_lossy().into_owned()),
        ("LEILA_CACHE_DIR".to_string(), cfg.cache_dir().to_string_lossy().into_owned()),
        ("LEILA_CACHE_DIR_PICKED".to_string(), "1".to_string()),
        ("LEILA_DATA_DIR".to_string(), cfg.data_dir().to_string_lossy().into_owned()),
        ("LEILA_FIDELITYFX_DIR".to_string(), engine::fsr_dir(&cfg.install_dir).to_string_lossy().into_owned()),
    ];
    for (k, v) in amd_switches(specs) {
        env.push((k.to_string(), v.to_string()));
    }
    let sl = streamline_dir(cfg);
    if wants_dlss(cfg, specs) && download::streamline_ready(&sl) {
        env.push(("LEILA_STREAMLINE_DIR".to_string(), sl.to_string_lossy().into_owned()));
    }
    env
}

pub fn switches(cfg: &Config, specs: &system::Specs) -> Vec<(String, String)> {
    let o = &cfg.options;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: String| out.push((k.to_string(), v));
    set("LEILA_LAUNCHER", "1".into());
    set("LEILA_FIRST_START_PRELOAD", "0".into());
    set("LEILA_FILL_TITLE", "1".into());
    set("LEILA_AMBIENT", format!("{:.2}", o.ambient.clamp(0.0, 2.0)));
    set("LEILA_WATER_LIGHT", if o.water_light { "1".into() } else { "0".into() });
    if !matches!(o.preset.as_str(), "medium" | "high") {
        set("LEILA_LOD_SCALE", format!("{:.3}", o.graphics.detail_distance.clamp(0.05, 1.0)));
        set("LEILA_SMALL_CULL", format!("{:.3}", o.graphics.small_objects.clamp(0.25, 16.0)));
    }
    set("LEILA_MOD_MENU", if o.mod_menu { "1".into() } else { "0".into() });
    set("LEILA_RT_HARDWARE", "0".into());
    for (k, v) in amd_switches(specs) {
        set(k, (*v).into());
    }
    if o.ray_tracing {
        set("LEILA_BVH_BUILDER", "1".into());
    }
    if o.fullscreen {
        set("LEILA_FULLSCREEN", "1".into());
    }
    if o.mouse_keyboard {
        set("LEILA_MNK", "1".into());
        set("LEILA_MNK_BINDINGS", cfg.install_dir.join("bindings.ini").to_string_lossy().into_owned());
        set("LEILA_MOUSE_CAPTURE", "1".into());
    }
    if o.english_keyboard {
        set("LEILA_IME_ENGLISH", "1".into());
    }
    set("LEILA_SAVE_CAPTURE", cfg.install_dir.join("saves-json").to_string_lossy().into_owned());
    let dlss = wants_dlss(cfg, specs) && download::streamline_ready(&streamline_dir(cfg));
    if dlss && wants_mfg_unlocker(cfg, specs) && download::mfg_unlocker_ready(&mfg_unlocker_dir(cfg)).is_some() {
        set("LEILA_MFG_UNLOCKER", "1".into());
    }
    out
}

pub fn play_args(cfg: &Config, specs: &system::Specs, game_exe: &Path) -> Vec<String> {
    let o = &cfg.options;
    let mut args = vec!["play".to_string(), game_exe.to_string_lossy().into_owned()];
    if o.console == "series-s" {
        args.push("--series-s".into());
    }
    let res = match o.resolution.as_str() {
        r @ ("1440" | "1080to1440") => r,
        _ => "4k",
    };
    args.extend(["--res".into(), res.into()]);
    let dlss = wants_dlss(cfg, specs) && download::streamline_ready(&streamline_dir(cfg));
    let mode = if dlss && ["dlaa", "quality", "balanced", "performance", "ultraperformance"].contains(&o.dlss.as_str()) { o.dlss.as_str() } else { "off" };
    args.extend(["--dlss".into(), mode.into()]);
    let wants_fg = o.frame_gen != "off";
    let times = o.frame_gen_x.clamp(2, 4).to_string();
    let mfg = dlss && wants_mfg_unlocker(cfg, specs) && download::mfg_unlocker_ready(&mfg_unlocker_dir(cfg)).is_some();
    let dlss_framegen = rtx_series(specs).is_some_and(|s| s >= 4) || mfg;
    let (kind, framegen) = if !dlss_card(specs) {
        ("fsr4", wants_fg.then(|| "2".to_string()))
    } else if mode != "off" && o.frame_gen == "dlss" && dlss_framegen {
        ("dlss", Some(times))
    } else if mode != "off" && mode != "dlaa" && wants_fg {
        ("fsr", Some("2".to_string()))
    } else {
        ("auto", None)
    };
    args.extend(["--fg-type".into(), kind.into()]);
    if let Some(n) = framegen {
        args.extend(["--framegen".into(), n]);
    }
    let fps = if o.fps_cap == 0 { 1000 } else { o.fps_cap.clamp(20, 240) };
    args.extend(["--fps".into(), fps.to_string()]);
    for (k, v) in switches(cfg, specs) {
        args.extend(["--set".into(), format!("{k}={v}")]);
    }
    args
}

fn command(cfg: &Config, specs: &system::Specs, exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.current_dir(engine::dir(&cfg.install_dir));
    for (k, _) in std::env::vars_os() {
        let k_text = k.to_string_lossy().to_ascii_uppercase();
        if k_text.starts_with("VICTORY_") || k_text.starts_with("LEILA_") {
            cmd.env_remove(k);
        }
    }
    for (k, v) in environment(cfg, specs) {
        cmd.env(k, v);
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

const LOGS_KEPT: usize = 8;
const PRELOAD_ROOM_MB: u64 = 2048;
const PRELOAD_TRIES: u32 = 15;
const STOPPED: &str = "the shader preload was stopped";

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

fn preload_failed(cfg: &Config, error: String) -> String {
    let free = prereqs::free_space_mb(&cfg.cache_dir());
    match free {
        Some(mb) if mb < PRELOAD_ROOM_MB => {
            let drive = cfg.cache_dir().components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default();
            format!(
                "Your {drive} drive is almost full ({mb} MB free). Leila needs about 2 GB free there to save its shaders. Free up some space, then press Play again."
            )
        }
        _ => error,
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

fn preload(app: &AppHandle, shared: &Shared, cfg: &Config, specs: &system::Specs, game_dir: &Path) -> Result<(), String> {
    let exe = engine::exe(&cfg.install_dir);
    let (path, mut log) = log_file(cfg, "preload")?;
    let errors = std::fs::File::create(path.with_extension("err.log")).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let mut cmd = command(cfg, specs, &exe);
    cmd.arg("preload").arg(game_dir).env("NO_COLOR", "1").stdout(Stdio::piped()).stderr(errors);
    let starter = engine::dir(&cfg.install_dir).join("starter-pipelines.bin");
    let use_starter = cfg.options.starter_pipelines == Some(true) && starter.is_file();
    if use_starter {
        cmd.env("LEILA_STARTER", &starter);
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not start the engine: {e}"))?;
    let stdout = child.stdout.take().ok_or("no output from the engine")?;
    *shared.child.lock().unwrap() = Some(child);

    let shaders = Regex::new(r"^(\d+) shaders in the cache").unwrap();
    let to_make = Regex::new(r"; (\d+) to make, \d+ processes").unwrap();
    let made = Regex::new(r"^(\d+) of (\d+), \d+ s$").unwrap();
    let library_total = Regex::new(r"^into the pipeline library: (\d+) pipelines").unwrap();
    let library = Regex::new(r"^(\d+) of (\d+) in the library").unwrap();
    let mut pipelines_total = 0u64;
    if use_starter {
        emit_progress(app, "preload", "Adding starter pipelines", "Finding their shaders in your game files".into(), 0, 0);
    } else {
        emit_progress(app, "preload", "Translating shaders", "Starting".into(), 0, 0);
    }
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let _ = writeln!(log, "{line}");
        let line = line.trim();
        if line.starts_with("starter pipelines:") {
            emit_progress(app, "preload", "Translating shaders", "Starting".into(), 0, 0);
        } else if let Some(c) = shaders.captures(line) {
            let n: u64 = c[1].parse().unwrap_or(0);
            emit_progress(app, "preload", "Translating shaders", format!("{n} shaders translated so far (about 25,800 in all)"), n, 0);
        } else if let Some(c) = to_make.captures(line) {
            pipelines_total = c[1].parse().unwrap_or(0);
            emit_progress(app, "preload", "Building pipelines", format!("0 of {pipelines_total}"), 0, pipelines_total);
        } else if let Some(c) = made.captures(line) {
            let (n, t): (u64, u64) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(pipelines_total));
            emit_progress(app, "preload", "Building pipelines", format!("{n} of {t}"), n, t);
        } else if let Some(c) = library_total.captures(line) {
            let t: u64 = c[1].parse().unwrap_or(0);
            emit_progress(app, "preload", "Storing loading pipelines", format!("0 of {t}"), 0, t);
        } else if let Some(c) = library.captures(line) {
            let (n, t): (u64, u64) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
            emit_progress(app, "preload", "Storing loading pipelines", format!("{n} of {t}"), n, t);
        }
    }
    let status = shared.child.lock().unwrap().take().map(|mut c| c.wait());
    match status {
        Some(Ok(s)) if s.success() => Ok(()),
        Some(Ok(s)) => Err(format!("the shader preload stopped ({s})")),
        Some(Err(e)) => Err(e.to_string()),
        None => Err(STOPPED.into()),
    }
}

struct Hidden<'a>(&'a AppHandle);

impl<'a> Hidden<'a> {
    fn new(app: &'a AppHandle) -> Self {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.hide();
        }
        Hidden(app)
    }
}

impl Drop for Hidden<'_> {
    fn drop(&mut self) {
        if let Some(w) = self.0.get_webview_window("main") {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
        }
    }
}

fn engine_running() -> bool {
    Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq leila.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_lowercase().contains("leila.exe"))
        .unwrap_or(false)
}

const OURS: [&str; 6] = ["LEILA_MENU_CONSOLE", "LEILA_MENU_DLSS", "LEILA_MENU_FG_TYPE", "LEILA_MENU_FPS", "LEILA_MENU_FRAMEGEN", "LEILA_MENU_RES"];

fn without_ours(text: &str) -> String {
    text.split_inclusive('\n')
        .filter(|line| {
            let name = line.split('=').next().unwrap_or("").trim();
            !OURS.iter().any(|o| name.eq_ignore_ascii_case(o))
        })
        .collect()
}

fn leave_ours_to_us(cfg: &Config) {
    let file = cfg.home_dir().join("leila-settings.txt");
    if let Ok(text) = std::fs::read_to_string(&file) {
        let kept = without_ours(&text);
        if kept != text {
            let _ = std::fs::write(&file, kept);
        }
    }
}

fn play(app: &AppHandle, shared: &Shared, cfg: &Config, specs: &system::Specs, game_dir: &Path) -> Result<(), String> {
    let exe = engine::exe(&cfg.install_dir);
    leave_ours_to_us(cfg);
    let (_, log) = log_file(cfg, "game")?;
    let err = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = command(cfg, specs, &exe);
    cmd.args(play_args(cfg, specs, &game_dir.join(GAME_EXE))).stdin(Stdio::null()).stdout(Stdio::from(log)).stderr(Stdio::from(err));
    let child = cmd.spawn().map_err(|e| format!("could not start the game: {e}"))?;
    *shared.child.lock().unwrap() = Some(child);
    let _hidden = Hidden::new(app);
    emit_status(app, "running", "Playing");
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut slot = shared.child.lock().unwrap();
        match slot.as_mut().map(|c| c.try_wait()) {
            Some(Ok(Some(_))) | Some(Err(_)) => {
                *slot = None;
                break;
            }
            Some(Ok(None)) => continue,
            None => return Ok(()),
        }
    }
    while engine_running() {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Ok(())
}

pub fn run(app: AppHandle, shared: Arc<Shared>, start_game: bool) {
    {
        let mut busy = shared.busy.lock().unwrap();
        if *busy {
            return;
        }
        *busy = true;
    }
    let result = steps(&app, &shared, start_game);
    *shared.busy.lock().unwrap() = false;
    match result {
        Ok(()) => emit_status(&app, "idle", if start_game { "Ready" } else { "Shaders ready" }),
        Err(e) => emit_status(&app, "error", e),
    }
}

fn steps(app: &AppHandle, shared: &Shared, start_game: bool) -> Result<(), String> {
    let mut cfg = Config::load();
    let game_dir = cfg.game_dir.clone().ok_or("Add your build first.")?;
    if !game_dir.join(GAME_EXE).is_file() {
        return Err(format!("{GAME_EXE} is no longer in the build folder."));
    }
    let specs = system::specs();
    emit_status(app, "preparing", "Getting ready");
    prune_logs(&cfg);

    emit_progress(app, "engine", "Unpacking the engine", String::new(), 0, 0);
    engine::unpack(&cfg.install_dir)?;

    let sl = streamline_dir(&cfg);
    if wants_dlss(&cfg, &specs) && !download::streamline_ready(&sl) {
        emit_progress(app, "download", "Downloading NVIDIA DLSS files", "Connecting".into(), 0, 0);
        let mut report = |got: u64, total: u64| {
            emit_progress(app, "download", "Downloading NVIDIA DLSS files", format!("{} of {}", mb(got), mb(total)), got, total);
        };
        if let Err(e) = download::streamline(&sl, &mut report) {
            emit_progress(app, "download", "DLSS files could not be downloaded", e, 0, 0);
        }
    }
    if wants_mfg_unlocker(&cfg, &specs) && download::streamline_ready(&sl) {
        let dir = mfg_unlocker_dir(&cfg);
        if download::mfg_unlocker_ready(&dir).is_none() {
            emit_progress(app, "download", "Downloading MFG Unlocker", "Connecting".into(), 0, 0);
            let mut report = |got: u64, total: u64| {
                emit_progress(app, "download", "Downloading MFG Unlocker", format!("{} of {}", mb(got), mb(total)), got, total);
            };
            if let Err(e) = download::mfg_unlocker(&dir, &mut report) {
                emit_progress(app, "download", "MFG Unlocker could not be downloaded: no DLSS frame generation this time", e, 0, 0);
            }
        }
    }

    let core = engine::dir(&cfg.install_dir).join("D3D12").join("D3D12Core.dll");
    if specs.os_build < 22000 && !core.is_file() {
        emit_progress(app, "download", "Downloading Microsoft's Direct3D 12 runtime (Windows 10)", "About 22 MB, once".into(), 0, 0);
        let exe = engine::exe(&cfg.install_dir);
        let status = command(&cfg, &specs, &exe)
            .arg("get-d3d12")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("could not start the engine: {e}"))?;
        if !status.success() || !core.is_file() {
            return Err("Windows 10 needs Microsoft's Direct3D 12 runtime beside the engine, and it could not be downloaded. Check the internet connection and try again.".into());
        }
    }

    emit_progress(app, "settings", "Applying your settings", String::new(), 0, 0);
    let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);

    let version = engine::version().unwrap_or_default();
    let translator = engine::translator().unwrap_or_default();
    let starter_size = std::fs::metadata(engine::dir(&cfg.install_dir).join("starter-pipelines.bin")).map(|m| m.len()).unwrap_or(0);
    let starter_mark = format!("{translator}+{starter_size}");
    let starter_wanted = cfg.options.starter_pipelines == Some(true) && cfg.starter_done.as_deref() != Some(starter_mark.as_str());
    let done = cfg.preloaded.as_deref().is_some_and(|p| p == translator || p == version) && !starter_wanted;
    if !done {
        emit_status(app, "preparing", "Preloading shaders. The first time takes a while.");
        let mut tries = 0;
        while let Err(e) = preload(app, shared, &cfg, &specs, &game_dir) {
            tries += 1;
            let stopped = e == STOPPED;
            let room = prereqs::free_space_mb(&cfg.cache_dir()).is_none_or(|mb| mb >= PRELOAD_ROOM_MB);
            if stopped || !room {
                return Err(preload_failed(&cfg, e));
            }
            if tries < PRELOAD_TRIES {
                emit_status(app, "preparing", &format!("Preloading shaders, picking up where it stopped (try {} of {PRELOAD_TRIES}).", tries + 1));
                continue;
            }
            if !start_game {
                return Err(preload_failed(&cfg, e));
            }
            emit_status(app, "preparing", "Shaders will be prepared while you play.");
            break;
        }
        cfg = Config::load();
        if cfg.options.starter_pipelines == Some(true) {
            cfg.starter_done = Some(starter_mark);
        }
        cfg.preloaded = Some(translator);
        cfg.save()?;
    } else if cfg.preloaded.as_deref() != Some(translator.as_str()) {
        cfg.preloaded = Some(translator);
        cfg.save()?;
    }

    if !start_game {
        return Ok(());
    }
    emit_progress(app, "game", "Starting the game", String::new(), 0, 0);
    play(app, shared, &cfg, &specs, &game_dir)?;
    let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(())
}

pub fn stop(shared: &Shared) {
    if let Some(child) = shared.child.lock().unwrap().take() {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    if engine_running() {
        let _ = Command::new("taskkill").args(["/F", "/IM", "leila.exe"]).creation_flags(CREATE_NO_WINDOW).status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn specs(card: &str) -> system::Specs {
        system::Specs {
            cpu: "test".into(),
            threads: 8,
            ram_mb: 16_000,
            gpu: Some(system::Gpu { name: card.into(), vram_mb: 8_000, vendor: "NVIDIA".into() }),
            os: "Windows 11".into(),
            os_build: 26_200,
        }
    }

    #[test]
    fn mfg_unlocker_is_wanted_for_dlss_frame_generation_on_rtx_30_only() {
        let mut cfg = Config::default();
        cfg.options.frame_gen = "dlss".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 2060 SUPER")));
        assert!(wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 3080")));
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 4070")));
        cfg.options.frame_gen = "fsr".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 3080")));
        cfg.options.frame_gen = "dlss".into();
        cfg.options.dlss = "off".into();
        assert!(!wants_mfg_unlocker(&cfg, &specs("NVIDIA GeForce RTX 3080")));
    }

    #[test]
    fn without_the_mod_an_rtx_30_gets_no_dlss_frame_generation() {
        let mut cfg = Config::default();
        cfg.install_dir = std::env::temp_dir().join(format!("leila-test-{}", std::process::id()));
        cfg.options.frame_gen = "dlss".into();
        let args = play_args(&cfg, &specs("NVIDIA GeForce RTX 3080"), Path::new("game.exe"));
        assert!(!args.iter().any(|a| a.starts_with("LEILA_MFG_UNLOCKER")));
        assert!(!args.iter().any(|a| a == "--framegen"));
    }

    #[test]
    fn the_launcher_keeps_its_own_choices_out_of_the_engine_menu_file() {
        let text = "LEILA_MENU_DLSS=quality\r\nLEILA_MNK=1\r\nLEILA_MENU_RES=4k\r\nLEILA_MENU_PRESET=low\r\n";
        assert_eq!(without_ours(text), "LEILA_MNK=1\r\nLEILA_MENU_PRESET=low\r\n");
    }

    #[test]
    fn a_card_without_dlss_gets_the_pc_fsr_upscaler_and_its_frame_generation() {
        let mut cfg = Config::default();
        cfg.install_dir = std::env::temp_dir().join(format!("leila-test-amd-{}", std::process::id()));
        let mut amd = specs("AMD Radeon RX 7800 XT");
        amd.gpu.as_mut().unwrap().vendor = "AMD".into();
        let args = play_args(&cfg, &amd, Path::new("game.exe"));
        let at = |name: &str| args.iter().position(|a| a == name).map(|i| args[i + 1].clone());
        assert_eq!(at("--fg-type").as_deref(), Some("fsr4"));
        assert_eq!(at("--dlss").as_deref(), Some("off"));
        assert_eq!(at("--framegen"), None);
        cfg.options.frame_gen = "fsr".into();
        let args = play_args(&cfg, &amd, Path::new("game.exe"));
        assert!(args.windows(2).any(|w| w[0] == "--framegen" && w[1] == "2"));
    }
}
