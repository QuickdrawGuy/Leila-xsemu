mod config;
mod download;
mod engine;
mod engine_ini;
mod game_settings;
mod launch;
mod prereqs;
mod share;
mod system;
mod update;

use config::{Config, Graphics, Options, GAME_EXE};
use launch::Shared;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tauri::{AppHandle, Manager, State};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    config: Config,
    engine_bundled: bool,
    engine_ready: bool,
    engine_version: Option<String>,
    shaders_ready: bool,
    dlss_ready: bool,
    busy: bool,
    settings_found: bool,
    app_version: &'static str,
}

fn view(shared: &Shared) -> View {
    let config = Config::load();
    View {
        engine_bundled: engine::bundled(),
        engine_ready: engine::ready(&config.install_dir),
        engine_version: engine::version().map(|v| v.chars().take(12).collect()),
        shaders_ready: engine::translator().is_some_and(|t| config.preloaded.as_deref() == Some(t.as_str())),
        dlss_ready: download::streamline_ready(&launch::streamline_dir(&config)),
        busy: *shared.busy.lock().unwrap(),
        settings_found: !game_settings::files(&config.data_dir()).is_empty(),
        app_version: update::current(),
        config,
    }
}

fn specs() -> &'static system::Specs {
    static SPECS: OnceLock<system::Specs> = OnceLock::new();
    SPECS.get_or_init(system::specs)
}

fn report() -> system::Report {
    system::report(specs(), Config::load().logs_dir())
}

#[tauri::command]
fn state(shared: State<Arc<Shared>>) -> View {
    view(&shared)
}

#[tauri::command]
fn set_game_dir(path: String, shared: State<Arc<Shared>>) -> Result<View, String> {
    let dir = PathBuf::from(path);
    if !dir.join(GAME_EXE).is_file() {
        return Err(format!("That folder does not have {GAME_EXE} in it. Pick the folder with the game files and the exe."));
    }
    let mut cfg = Config::load();
    cfg.game_dir = Some(dir);
    cfg.save()?;
    Ok(view(&shared))
}

#[tauri::command]
fn set_install_dir(path: String, shared: State<Arc<Shared>>) -> Result<View, String> {
    if *shared.busy.lock().unwrap() {
        return Err("Wait for the game to close first.".into());
    }
    let mut cfg = Config::load();
    let dir = PathBuf::from(path);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    cfg.install_dir = if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("leila")) { dir } else { dir.join("Leila") };
    cfg.preloaded = None;
    cfg.save()?;
    Ok(view(&shared))
}

#[tauri::command]
fn save_options(options: Options, shared: State<Arc<Shared>>) -> Result<View, String> {
    let mut cfg = Config::load();
    cfg.options = options;
    cfg.save()?;
    let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(view(&shared))
}

#[tauri::command]
fn preset(name: String) -> Graphics {
    Graphics::preset(&name)
}

fn suited(mut o: Options) -> Options {
    let e = report().estimate;
    o.preset = e.preset.clone();
    o.graphics = Graphics::preset(&e.preset);
    o.console = e.console.clone();
    o.dlss = e.dlss.clone();
    o
}

#[tauri::command]
fn recommended() -> Options {
    suited(Config::load().options)
}

fn first_start() {
    if Config::exists() {
        return;
    }
    let mut cfg = Config::default();
    cfg.options = suited(cfg.options);
    let _ = cfg.save();
}

#[tauri::command]
async fn system_report() -> system::Report {
    report()
}

#[tauri::command]
fn prerequisites() -> Vec<prereqs::Check> {
    prereqs::checks()
}

#[tauri::command]
async fn fix(id: String, app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || prereqs::fix(&app, &id)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn launch(app: AppHandle, shared: State<Arc<Shared>>) -> Result<(), String> {
    if *shared.busy.lock().unwrap() {
        return Err("Already running.".into());
    }
    let shared = shared.inner().clone();
    std::thread::spawn(move || launch::run(app, shared, true));
    Ok(())
}

#[tauri::command]
fn build_shaders(app: AppHandle, shared: State<Arc<Shared>>) -> Result<(), String> {
    if *shared.busy.lock().unwrap() {
        return Err("Already running.".into());
    }
    let shared = shared.inner().clone();
    std::thread::spawn(move || launch::run(app, shared, false));
    Ok(())
}

#[tauri::command]
fn stop(shared: State<Arc<Shared>>) {
    launch::stop(&shared);
}

#[tauri::command]
fn preload_again(shared: State<Arc<Shared>>) -> Result<View, String> {
    let mut cfg = Config::load();
    cfg.preloaded = None;
    cfg.save()?;
    Ok(view(&shared))
}

#[tauri::command]
fn share(kind: String, import: bool, path: String, shared: State<Arc<Shared>>) -> Result<share::Outcome, String> {
    let data = Config::load().data_dir();
    let path = PathBuf::from(path);
    if import && *shared.busy.lock().unwrap() {
        return Err("Close the game first".into());
    }
    match (kind.as_str(), import) {
        ("settings", false) => share::export_settings(&data, &path),
        ("settings", true) => share::import_settings(&data, &path),
        ("saves", false) => share::export_saves(&data, &path),
        ("saves", true) => share::import_saves(&data, &path),
        _ => Err("Unknown kind".into()),
    }
}

#[tauri::command]
fn game_options() -> Vec<(String, Option<String>)> {
    engine_ini::get(&Config::load().data_dir())
}

#[tauri::command]
fn set_game_option(key: String, value: String) -> Result<(), String> {
    engine_ini::set(&Config::load().data_dir(), &key, &value)
}

#[tauri::command]
fn open_folder(which: String) -> Result<(), String> {
    let cfg = Config::load();
    let path = match which.as_str() {
        "logs" => cfg.logs_dir(),
        "build" => cfg.game_dir.clone().ok_or("No build added yet")?,
        "backups" => share::title_dir(&cfg.data_dir())?.join("backups"),
        _ => cfg.install_dir.clone(),
    };
    std::fs::create_dir_all(&path).ok();
    tauri_plugin_opener::open_path(&path, None::<&str>).map_err(|e| e.to_string())
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            first_start();
            app.manage(Arc::new(Shared::default()));
            std::thread::spawn(|| {
                update::clean_up();
                specs();
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            state,
            set_game_dir,
            set_install_dir,
            save_options,
            preset,
            recommended,
            system_report,
            prerequisites,
            fix,
            launch,
            build_shaders,
            stop,
            preload_again,
            share,
            open_folder,
            game_options,
            set_game_option
        ])
        .run(tauri::generate_context!())
        .expect("error while running Leila");
}
