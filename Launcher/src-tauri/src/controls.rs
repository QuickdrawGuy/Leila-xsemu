mod ini;
#[cfg(test)]
mod tests;

use crate::{
    config::{self, Config},
    engine,
    launch::{self, Shared},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::Read,
    path::PathBuf,
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tauri::State;

#[derive(Deserialize, Serialize)]
struct Actions {
    keyboard_actions: Vec<KeyAction>,
    pad_actions: Vec<PadAction>,
}

#[derive(Deserialize, Serialize)]
struct KeyAction {
    id: String,
    label: String,
    aliases: Vec<String>,
    defaults: KeyDefaults,
}

#[derive(Deserialize, Serialize)]
struct KeyDefaults {
    classic: Vec<String>,
    modern: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct PadAction {
    id: String,
    kind: String,
    playstation_label: String,
}

#[derive(Deserialize)]
struct Catalog {
    controls_file: PathBuf,
    controller_file: PathBuf,
    #[serde(flatten)]
    actions: Actions,
}

#[derive(Serialize)]
pub struct Panel {
    #[serde(flatten)]
    actions: Actions,
    controls_file: PathBuf,
    keyboard: ini::Bindings,
    profiles: ini::Profiles,
    warning: Option<String>,
    controller_warning: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Device {
    name: String,
    family: String,
    vid: Option<String>,
    pid: Option<String>,
    backend: String,
    button_count: u16,
    axis_count: u16,
    hat_count: u16,
}

static CAPTURE: AtomicU64 = AtomicU64::new(0);

fn input(cfg: &Config, args: &[&str], capture: Option<u64>) -> Result<Value, String> {
    let exe = engine::exe(&cfg.install_dir);
    if !exe.is_file() {
        return Err("Press Play once first. After that, Leila can detect your controller.".into());
    }
    let mut cmd = launch::command(cfg, crate::specs(), &exe);
    if let Some(game) = &cfg.game_dir {
        cmd.env("LEILA_GAME_DIR", game);
    }
    let mut child = cmd
        .arg("input")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run Leila input. {e}"))?;
    let _helper = launch::Helper::new(child.id());
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let limit = Duration::from_secs(if capture.is_some() { 12 } else { 5 });
    let failure = || format!("Leila input {} failed. Check the installed engine version.", args[0]);
    loop {
        if let Some(status) = child.try_wait().map_err(|_| failure())? {
            if !status.success() {
                return Err(failure());
            }
            break;
        }
        let cancelled = capture.is_some_and(|id| CAPTURE.load(Ordering::Acquire) != id);
        if cancelled || started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(if cancelled {
                "Capture cancelled.".into()
            } else {
                failure()
            });
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let data = reader.join().map_err(|_| failure())?.map_err(|_| failure())?;
    let result: Value = serde_json::from_slice(&data).map_err(|_| failure())?;
    if result["version"] != 1 {
        return Err("Unsupported Leila input version.".into());
    }
    Ok(result)
}

pub const AIM_SPEED: &str = "ads_sensitivity";

pub fn aim_speed(cfg: &Config) -> Option<String> {
    ini::aim_speed(&launch::controls_ini(cfg))
}

pub fn set_aim_speed(cfg: &Config, value: &str) -> Result<(), String> {
    ini::set_aim_speed(&launch::controls_ini(cfg), value)
}

pub fn value(cfg: &Config, key: &str) -> Option<String> {
    ini::value(&launch::controls_ini(cfg), key)
}

pub fn set_value(cfg: &Config, key: &str, value: Option<&str>) -> Result<(), String> {
    ini::set_value(&launch::controls_ini(cfg), key, value)
}

pub(crate) fn shared_ok(cfg: &Config, keys: Option<&str>, pads: Option<&str>) -> bool {
    ini::shared_ok(&fallback(cfg), keys, pads)
}

pub(crate) fn key_named(text: &str) -> String {
    let plain: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    ini::key_name(&plain).unwrap_or_else(|| plain.to_ascii_uppercase())
}

fn fallback(cfg: &Config) -> Catalog {
    let controls_file = launch::controls_ini(cfg);
    Catalog {
        controller_file: controls_file.with_file_name("controller-remaps.ini"),
        controls_file,
        actions: serde_json::from_str(include_str!("controls/actions.json")).unwrap(),
    }
}

fn catalog(cfg: &Config) -> Result<Catalog, String> {
    let result = input(cfg, &["actions"], None)?;
    let bad = "Invalid Leila input actions response.";
    let c: Catalog = serde_json::from_value(result).map_err(|_| bad)?;
    let parent = c.controls_file.parent().ok_or(bad)?;
    if !(parent == cfg.install_dir
        || parent == engine::dir(&cfg.install_dir)
        || parent == engine::legacy_dir(&cfg.install_dir)
        || parent.parent() == Some(cfg.data_dir().as_path()))
        || c.controls_file != parent.join("controls.ini")
        || c.controller_file != parent.join("controller-remaps.ini")
        || c.actions.keyboard_actions.is_empty()
        || c.actions.pad_actions.is_empty()
    {
        return Err(bad.into());
    }
    Ok(c)
}

fn panel(cfg: &Config, edit: Option<(PathBuf, ini::Edit)>) -> Result<Panel, String> {
    let (catalog, warning) = match catalog(cfg) {
        Ok(c) => (c, None),
        Err(e) => (fallback(cfg), Some(e)),
    };
    if edit
        .as_ref()
        .is_some_and(|(expected, _)| *expected != catalog.controls_file)
    {
        return Err("The active controls file changed. Reopen Controls before saving.".into());
    }
    let (keyboard, profiles, controller_warning) = ini::files(&catalog, edit.map(|(_, action)| action))?;
    Ok(Panel {
        controller_warning,
        actions: catalog.actions,
        controls_file: catalog.controls_file,
        keyboard,
        profiles,
        warning,
    })
}

async fn idle<T: Send + 'static>(
    shared: State<'_, Arc<Shared>>,
    run: impl FnOnce(&Config) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    crate::with_idle_config(shared.inner().clone(), move |cfg| {
        engine::check_owner(&cfg.install_dir, config::CHANNEL)?;
        run(cfg)
    })
    .await
}

#[tauri::command]
pub async fn control_panel(shared: State<'_, Arc<Shared>>) -> Result<Panel, String> {
    idle(shared, |cfg| panel(cfg, None)).await
}

#[tauri::command]
pub async fn edit_controls(
    expected_file: PathBuf,
    edit: ini::Edit,
    shared: State<'_, Arc<Shared>>,
) -> Result<Panel, String> {
    idle(shared, move |cfg| panel(cfg, Some((expected_file, edit)))).await
}

#[tauri::command]
pub async fn input_devices(shared: State<'_, Arc<Shared>>) -> Result<Vec<Device>, String> {
    idle(shared, |cfg| {
        let mut response = input(cfg, &["list-devices"], None)?;
        serde_json::from_value(response["devices"].take()).map_err(|_| "Invalid Leila device list.".into())
    })
    .await
}

#[tauri::command]
pub async fn capture_input(shared: State<'_, Arc<Shared>>) -> Result<Value, String> {
    let id = CAPTURE.fetch_add(1, Ordering::AcqRel) + 1;
    idle(shared, move |cfg| {
        let response = input(cfg, &["capture", "--timeout-ms", "8000"], Some(id))?;
        let captured = response.get("input").ok_or("Invalid Leila capture response.")?;
        if !captured.is_null() && (!captured["source"].is_string() || !captured["kind"].is_string()) {
            return Err("Invalid Leila capture response.".into());
        }
        Ok(captured.clone())
    })
    .await
}

#[tauri::command]
pub fn cancel_capture() {
    CAPTURE.fetch_add(1, Ordering::AcqRel);
}
