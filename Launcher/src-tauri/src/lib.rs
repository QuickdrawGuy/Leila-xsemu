mod config;
mod controls;
mod download;
mod engine;
mod engine_ini;
mod enhancements;
mod fixes;
mod folders;
mod front;
mod game_settings;
mod hardware;
mod journal;
mod launch;
mod latewarp;
mod paths;
mod picture;
mod prereqs;
mod presets;
mod saves;
mod share;
mod shell;
mod switches;
mod system;
mod update;

use config::{Config, Graphics, Options, Theme, GAME_EXE};
use launch::Shared;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Manager, State};

#[derive(Serialize)]
struct Warning {
    id: &'static str,
    title: &'static str,
    text: &'static str,
}

fn warnings(shared: &Shared) -> Vec<Warning> {
    let mut out = Vec::new();
    if Config::was_reset() {
        out.push(Warning {
            id: "settings-reset",
            title: "Your launcher settings were damaged and have been reset",
            text: "Your saves are safe. Check your settings and your game folder. If you had moved Leila, choose its folder again in Settings.",
        });
    }
    if shared.backup_failed.load(Ordering::SeqCst) {
        out.push(Warning {
            id: "backup",
            title: "Your saves were not backed up last time",
            text: "Your saves were not changed. Free some space on this drive, then start the game again.",
        });
    }
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct View {
    config: Config,
    fixes: &'static [fixes::Fix],
    mode: launch::Mode,
    saves_dir: PathBuf,
    engine_bundled: bool,
    engine_ready: bool,
    engine_version: Option<String>,
    engine_build: String,
    first_start: bool,
    presets: presets::Status,
    dlss_ready: bool,
    busy: bool,
    settings_found: bool,
    app_version: &'static str,
    title: &'static str,
    test_build: bool,
    logs_dir: PathBuf,
    import_from: Option<PathBuf>,
    warnings: Vec<Warning>,
}

fn view(shared: &Shared) -> View {
    let config = Config::load();
    let mode = launch::mode(&config, specs());
    View {
        title: config::TITLE,
        test_build: config::CHANNEL != "release",
        warnings: warnings(shared),
        logs_dir: config.logs_dir(),
        import_from: if config.offer_import { config::release_install() } else { None },
        saves_dir: share::saves_dir(&config.data_dir()),
        fixes: fixes::catalog(),
        mode,
        engine_bundled: engine::bundled(),
        engine_ready: engine::ready(&config.install_dir),
        engine_version: engine::version().map(|v| v.chars().take(12).collect()),
        first_start: paths::first_start(&config.install_dir, &engine::cache_build()),
        engine_build: engine::build(),
        presets: presets::status(&config, specs()),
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
    system::Report { specs: specs().clone() }
}

#[tauri::command]
fn state(shared: State<Arc<Shared>>) -> View {
    view(&shared)
}

#[tauri::command]
fn set_theme(theme: Theme) -> Result<(), String> {
    Config::update(|cfg| cfg.theme = theme)?;
    Ok(())
}

#[tauri::command]
fn set_game_dir(path: String, shared: State<Arc<Shared>>) -> Result<View, String> {
    shared.require_idle()?;
    let dir = PathBuf::from(path);
    if !dir.join(GAME_EXE).is_file() {
        return Err("That is not the game folder. Pick the folder that holds the game's files.".into());
    }
    Config::update(|cfg| {
        cfg.game_dir = Some(dir);
    })?;
    Ok(view(&shared))
}

#[tauri::command]
fn check_install_dir(path: String) -> Result<folders::InstallCheck, String> {
    folders::check_install(Path::new(&path), &Config::load().install_dir, config::release_install().as_deref())
}
#[tauri::command]
async fn set_install_dir(path: String, bring: folders::Bring, allow_official: bool, app: AppHandle, shared: State<'_, Arc<Shared>>) -> Result<(View, folders::Moved), String> {
    let shared = shared.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let held = shared.hold()?;
        let cfg = idle_config()?;
        let check = folders::check_install(Path::new(&path), &cfg.install_dir, config::release_install().as_deref())?;
        if check.official && !allow_official {
            return Err(format!("{} is your official Leila install. Confirm to use it.", check.dir.display()));
        }
        let save = || Config::update(|c| c.install_dir = check.dir.clone()).map(|_| ());
        let moved = if bring == folders::Bring::Move {
            let mut shown: Option<std::time::Instant> = None;
            let mut report = |done: u64, total: u64| {
                if done >= total || shown.is_none_or(|at| at.elapsed().as_millis() >= 100) {
                    shown = Some(std::time::Instant::now());
                    launch::emit_progress(&app, "move", "Moving your files", format!("{} of {} MB", done >> 20, total >> 20), done, total);
                }
            };
            folders::move_install(&cfg.install_dir, &check.dir, &mut report, save)?
        } else {
            std::fs::create_dir_all(&check.dir).map_err(|e| e.to_string())?;
            folders::bring_saves(bring, &check, &cfg.data_dir())
                .map_err(|e| format!("Leila still uses {}, and your saves are there. {e}", cfg.install_dir.display()))?;
            save()?;
            folders::Moved::default()
        };
        drop(held);
        Ok((view(&shared), moved))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn set_logs_dir(path: Option<String>, shared: State<Arc<Shared>>) -> Result<View, String> {
    shared.require_idle()?;
    let dir = path.map(PathBuf::from);
    if let Some(dir) = &dir {
        folders::check_place(dir)?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    Config::update(|c| c.logs_folder = dir.filter(|d| *d != c.install_dir.join("logs")))?;
    Ok(view(&shared))
}
#[tauri::command]
async fn import_official(accept: bool, shared: State<'_, Arc<Shared>>) -> Result<String, String> {
    if !accept {
        Config::update(|c| c.offer_import = false)?;
        return Ok(String::new());
    }
    let from = config::release_data().ok_or("Leila cannot find your official Leila install.")?;
    let message = while_idle(shared.inner().clone(), move |data| {
        let saves = saves::import_newer(data, &from)?;
        let temp = std::env::temp_dir().join(format!("leila-official-settings-{}.ini", std::process::id()));
        let settings = share::export_settings(&from, &temp).and_then(|_| share::import_settings(data, &temp)).map_or(0, |o| o.count);
        let _ = std::fs::remove_file(&temp);
        Ok(format!("Copied {saves} saves and {settings} game settings from {}. Your official install is unchanged.", from.display()))
    })
    .await?;
    let official = config::release_config();
    Config::update(|c| {
        if let Some(o) = official.filter(|o| o.options.validate().is_ok()) {
            c.settings_version = o.settings_version;
            c.set_options(o.options);
            c.presets = o.presets;
            presets::upgrade(c);
            c.theme = o.theme;
            c.my_pc = o.my_pc.or(c.my_pc.take());
            c.show_picker &= c.my_pc.is_none();
            c.game_dir = c.game_dir.take().or(o.game_dir);
        }
        c.offer_import = false;
    })?;
    Ok(message)
}

#[tauri::command]
fn save_options(options: Options, shared: State<Arc<Shared>>) -> Result<View, String> {
    if *shared.busy.lock().unwrap() {
        return Err(shared.busy_text("Wait for Leila to finish before changing settings."));
    }
    if launch::game_running() {
        return Err("Close the game first, then change the setting.".into());
    }
    options.validate()?;
    let cfg = Config::update(|cfg| cfg.set_options(options))?;
    let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(view(&shared))
}

#[tauri::command]
fn preset(name: String) -> Graphics {
    Graphics::preset(&name)
}

#[tauri::command]
fn recommended(tier: Option<String>) -> Result<Options, String> {
    let cfg = Config::load();
    let mut options = if tier.as_deref() == Some("reset") { Config::first().options } else { cfg.options };
    let facts = hardware::facts_of(specs());
    match tier.as_deref() {
        Some("reset") => presets::start(&mut options, &mut cfg.presets.clone(), &facts),
        None => presets::apply(presets::recommend(&facts).0, &mut options, &mut cfg.presets.clone()),
        Some(id) => presets::apply(presets::find(id).ok_or("That preset does not exist.")?, &mut options, &mut cfg.presets.clone()),
    }
    Ok(options)
}

#[tauri::command]
fn pc_picker() -> hardware::Picker {
    hardware::picker(specs(), &Config::load())
}

#[tauri::command]
fn preview_pc(pc: hardware::Pc) -> Result<hardware::Plan, String> {
    let pc = hardware::with_detected_platform(pc, specs());
    hardware::resolve(&pc, &Config::load())
}

#[tauri::command]
fn apply_pc(pc: Option<hardware::Pc>, shared: State<Arc<Shared>>) -> Result<View, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy {
        return Err(shared.busy_text("Wait for Leila to finish before changing presets."));
    }
    let pc = pc.map(|pc| hardware::with_detected_platform(pc, specs()));
    let next = pc.as_ref().map(|p| hardware::resolve(p, &Config::load())).transpose()?;
    let cfg = Config::try_update(|cfg| {
        if let Some(plan) = next {
            presets::choose(cfg, plan.options, plan.presets)?;
            cfg.my_pc = pc;
        }
        cfg.show_picker = false;
        Ok(())
    })?;
    let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
    drop(busy);
    Ok(view(&shared))
}

#[tauri::command]
fn reset_fixes() -> Options {
    let mut options = Config::load().options;
    fixes::reset(&mut options);
    options
}

#[tauri::command]
fn launcher_profile(path: String, import: bool) -> Result<Options, String> {
    share::launcher_profile(&PathBuf::from(path), import, Config::load().options)
}

fn first_start() {
    if let Ok(Some(false)) = Config::repair() {
        let _ = Config::update(|cfg| {
            presets::start(&mut cfg.options, &mut cfg.presets, &hardware::facts_of(specs()));
            cfg.show_picker = true;
        });
    }
    if Config::exists() {
        if Config::load().settings_version < config::SETTINGS_VERSION {
            let _ = Config::update(presets::upgrade);
        }
        return;
    }
    let mut cfg = Config::first();
    presets::start(&mut cfg.options, &mut cfg.presets, &hardware::facts_of(specs()));
    cfg.show_picker = true;
    cfg.offer_import = config::release_data().is_some();
    let _ = cfg.save();
}

pub(crate) fn migrate(cfg: &Config) -> Result<(), paths::Missed> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    paths::migrate_legacy(&cfg.install_dir).map(|_| ())
}

#[tauri::command]
async fn system_report() -> system::Report {
    report()
}

#[tauri::command]
async fn prerequisites() -> Result<Vec<prereqs::Check>, String> {
    tauri::async_runtime::spawn_blocking(prereqs::checks).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn fix(id: String, app: AppHandle, shared: State<'_, Arc<Shared>>) -> Result<(), String> {
    shared.require_idle()?;
    tauri::async_runtime::spawn_blocking(move || prereqs::fix(&app, &id)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pagefile() -> Result<prereqs::Check, String> {
    tauri::async_runtime::spawn_blocking(prereqs::pagefile).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn shader_heap() -> Option<launch::Heap> {
    tauri::async_runtime::spawn_blocking(|| launch::shader_heap(&Config::load(), specs())).await.ok().flatten()
}

#[tauri::command]
async fn raise_shader_heap(shared: State<'_, Arc<Shared>>) -> Result<launch::Heap, String> {
    shared.require_idle()?;
    tauri::async_runtime::spawn_blocking(|| launch::raise_shader_heap(&Config::load(), specs())).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn skip_shader_heap() -> Result<(), String> {
    launch::skip_shader_heap(&Config::load())
}

#[tauri::command]
async fn raise_shader_cache(shared: State<'_, Arc<Shared>>) -> Result<launch::Heap, String> {
    shared.require_idle()?;
    tauri::async_runtime::spawn_blocking(|| launch::raise_shader_cache(&Config::load(), specs())).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn dismiss(id: String) -> Result<(), String> {
    Config::update(|cfg| if !cfg.dismissed.contains(&id) { cfg.dismissed.push(id) })?;
    Ok(())
}

#[tauri::command]
fn launch(app: AppHandle, shared: State<Arc<Shared>>) -> Result<(), String> {
    shared.begin()?;
    let shared = shared.inner().clone();
    std::thread::spawn(move || launch::run(app, shared));
    Ok(())
}

#[tauri::command]
async fn stop(shared: State<'_, Arc<Shared>>) -> Result<(), String> {
    let shared = shared.inner().clone();
    tauri::async_runtime::spawn_blocking(move || launch::stop(&shared)).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn close_game(shared: State<'_, Arc<Shared>>) -> Result<(), String> {
    shared.require_idle()?;
    tauri::async_runtime::spawn_blocking(|| launch::close_own_game(&Config::load())).await.map_err(|e| e.to_string())?
}

async fn while_idle<T: Send + 'static>(
    shared: Arc<Shared>,
    f: impl FnOnce(&std::path::Path) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let _held = shared.hold()?;
        f(&idle_config()?.data_dir())
    }).await.map_err(|e| e.to_string())?
}

fn idle_config() -> Result<Config, String> {
    let cfg = Config::load();
    if launch::engine_running(&engine::exe(&cfg.install_dir)) {
        return Err("Close the game first.".into());
    }
    let _ = migrate(&cfg);
    Ok(cfg)
}

async fn with_idle_config<T: Send + 'static>(
    shared: Arc<Shared>,
    f: impl FnOnce(&Config) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let busy = shared.busy.try_lock().map_err(|_| "Another operation is in progress.")?;
        if *busy {
            return Err(shared.busy_text("Close the game first."));
        }
        f(&idle_config()?)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn share(kind: String, import: bool, path: String, shared: State<'_, Arc<Shared>>) -> Result<share::Outcome, String> {
    let path = PathBuf::from(path);
    while_idle(shared.inner().clone(), move |data| match (kind.as_str(), import) {
        ("settings", false) => share::export_settings(data, &path),
        ("settings", true) => share::import_settings(data, &path),
        ("backup", false) => share::backup_saves(data),
        ("saves", false) => share::export_saves(data, &path),
        ("saves", true) => share::import_saves(data, &path),
        ("folder", false) => saves::export_folder(data, &path),
        _ => Err("Unknown kind".into()),
    }).await
}

#[tauri::command]
async fn find_saves() -> Vec<saves::Install> {
    tauri::async_runtime::spawn_blocking(|| saves::find(&Config::load().data_dir())).await.unwrap_or_default()
}

#[tauri::command]
async fn preview_saves(path: String) -> Result<saves::Preview, String> {
    tauri::async_runtime::spawn_blocking(move || saves::preview(&Config::load().data_dir(), &PathBuf::from(path)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn import_saves(path: String, set: String, picks: Vec<String>, replace_all: bool, shared: State<'_, Arc<Shared>>) -> Result<share::Outcome, String> {
    while_idle(shared.inner().clone(), move |data| saves::import(data, &PathBuf::from(path), &set, &picks, replace_all)).await
}

#[tauri::command]
async fn save_backups() -> Vec<saves::Backup> {
    tauri::async_runtime::spawn_blocking(|| saves::backups(&Config::load().data_dir())).await.unwrap_or_default()
}

#[tauri::command]
async fn enhancement_panel() -> Result<enhancements::Panel, String> {
    tauri::async_runtime::spawn_blocking(|| enhancements::panel(&Config::load(), specs()))
        .await.map_err(|e| e.to_string())?
}

#[tauri::command]
async fn change_enhancement(action: enhancements::Change, shared: State<'_, Arc<Shared>>) -> Result<View, String> {
    while_idle(shared.inner().clone(), move |_| {
        Config::try_update(|cfg| enhancements::change(cfg, specs(), action))?;
        Ok(())
    }).await?;
    Ok(view(&shared))
}

#[tauri::command]
fn game_options() -> Vec<(String, Option<String>)> {
    engine_ini::get(&Config::load().data_dir())
}

#[tauri::command]
fn set_game_option(key: String, value: String, shared: State<Arc<Shared>>) -> Result<(), String> {
    shared.require_idle()?;
    engine_ini::set(&Config::load().data_dir(), &key, &value)
}

#[tauri::command]
fn open_folder(which: String) -> Result<(), String> {
    let cfg = Config::load();
    let path = match which.as_str() {
        "logs" => cfg.logs_dir(),
        "saves" => share::saves_dir(&cfg.data_dir()),
        "build" => cfg.game_dir.clone().ok_or("No build added yet")?,
        "backups" => share::title_dir(&cfg.data_dir())?.join("backups"),
        _ => cfg.install_dir.clone(),
    };
    std::fs::create_dir_all(&path).ok();
    tauri_plugin_opener::open_path(&path, None::<&str>).map_err(|e| e.to_string())
}

pub fn run() {
    let _instance = match Config::instance() {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            if !front::ask_running() {
                front::tell(front::ALREADY_OPEN);
            }
            return;
        }
        Err(_) => return front::tell(&front::settings_blocked(&Config::folder())),
    };
    if tauri::webview_version().is_err() {
        if front::offer(front::NO_WEBVIEW) {
            let _ = tauri_plugin_opener::open_url(front::WEBVIEW_PAGE, None::<&str>);
        }
        return;
    }
    front::explain_crashes();
    let started = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            first_start();
            if !launch::game_running() {
                launch::keep_picture();
            }
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title(config::TITLE);
            }
            app.manage(Arc::new(Shared::default()));
            front::answer(app.handle().clone());
            std::thread::spawn(|| {
                update::clean_up();
                specs();
                if !launch::game_running() {
                    let _ = migrate(&Config::load());
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            state,
            set_theme,
            set_game_dir,
            check_install_dir,
            set_install_dir,
            set_logs_dir,
            import_official,
            save_options,
            preset,
            presets::presets_list,
            presets::presets_status,
            presets::presets_apply,
            presets::presets_undo,
            presets::presets_reset,
            recommended,
            pc_picker,
            preview_pc,
            apply_pc,
            reset_fixes,
            launcher_profile,
            system_report,
            prerequisites,
            fix,
            pagefile,
            shader_heap,
            raise_shader_heap,
            skip_shader_heap,
            raise_shader_cache,
            dismiss,
            launch,
            stop,
            close_game,
            share,
            find_saves,
            preview_saves,
            import_saves,
            save_backups,
            open_folder,
            game_options,
            controls::control_panel,
            controls::edit_controls,
            controls::input_devices,
            controls::capture_input,
            controls::cancel_capture,
            enhancement_panel,
            change_enhancement,
            set_game_option
        ])
        .run(tauri::generate_context!());
    if started.is_err() {
        front::tell(front::NO_WINDOW);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_builds_have_their_own_webview_identity() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let config = context.config();
        if super::config::CHANNEL == "release" {
            assert_eq!(config.identifier, "dev.tshado.leila");
        } else {
            assert_eq!(config.identifier, "dev.tshado.leila.test");
            assert_eq!(config.product_name.as_deref(), Some("Leila Test"));
        }
    }
}
