mod bar;
mod best;
mod config;
mod controls;
mod download;
mod engine;
mod engine_ini;
mod enhancements;
mod fits;
mod fixes;
mod folders;
mod front;
mod game_settings;
mod hardware;
mod hdr;
mod journal;
mod launch;
mod last_run;
mod latewarp;
mod menu_rows;
mod older;
mod one_setting;
mod paths;
mod picture;
mod prereqs;
mod reason;
mod redact;
mod report;
mod presets;
mod saves;
mod share;
mod shell;
mod shortcut;
mod switches;
mod sound;
mod system;
mod update;
mod workshop;
mod xess;

use config::{Config, Graphics, Options, Theme};
use launch::Shared;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, State};

#[derive(Serialize)]
struct Warning {
    id: &'static str,
    title: String,
    text: String,
    code: Option<&'static str>,
}

impl Warning {
    fn new(id: &'static str, title: &str, text: impl Into<String>) -> Warning {
        Warning { id, title: title.into(), text: text.into(), code: None }
    }
}

fn left_saves(left: share::Left) -> Option<Warning> {
    match left {
        share::Left::Nothing => None,
        share::Left::Back => Some(Warning::new("saves-back", "Your saves are back in their place", "They were left in a folder beside it when Leila was interrupted. Nothing is lost.")),
        share::Left::Held(old) => Some(Warning::new("saves-held", "Your saves could not be put back yet", share::left_text(&old))),
        share::Left::Several(old) => {
            let list: Vec<String> = old.iter().map(|p| p.display().to_string()).collect();
            Some(Warning::new("saves-several", "Leila found several folders with older saves", format!("Your save folder is missing. Leila changed nothing, because it cannot tell which one is yours. They are here: {}", list.join(", "))))
        }
    }
}

fn warnings(shared: &Shared) -> Vec<Warning> {
    let mut out = Vec::new();
    if Config::was_reset() {
        out.push(Warning::new(
            "settings-reset",
            "Your launcher settings were damaged and have been reset",
            "Your saves are safe. Check your settings and your game folder. If you had moved Leila, choose its folder again in Settings.",
        ));
    }
    out.extend(left_saves(share::left()));
    if shared.backup_failed.load(Ordering::SeqCst) {
        out.push(Warning::new(
            "backup",
            "Your saves were not backed up last time",
            "Your saves were not changed. Free some space on this drive, then start the game again.",
        ));
    }
    if let Some(kind) = &*shared.cut_short.lock().unwrap() {
        let (title, text) = kind.last_time();
        out.push(Warning { code: Some(kind.code()), ..Warning::new("cut-short", title, text) });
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
    ask_run: bool,
    run_change: Option<String>,
    presets: presets::Status,
    dlss_ready: bool,
    ditto_ready: bool,
    dlss5_found: bool,
    busy: bool,
    settings_found: bool,
    app_version: &'static str,
    title: &'static str,
    test_build: bool,
    logs_dir: PathBuf,
    import_from: Option<PathBuf>,
    warnings: Vec<Warning>,
    status: Option<launch::Status>,
}

fn view(shared: &Shared) -> View {
    let config = Config::load();
    follow_card(&config);
    let mode = launch::mode(&config, specs());
    let presets = presets::status(&config, specs());
    View {
        ask_run: presets.best.is_some() && *shared.ran.lock().unwrap() == presets.best,
        run_change: shared.changed.lock().unwrap().clone().filter(|(wish, _)| Some(*wish) == presets.best).map(|(_, text)| text),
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
        presets,
        dlss_ready: download::streamline_ready(&launch::streamline_dir(&config)),
        ditto_ready: launch::ditto_dir(&config).is_some(),
        dlss5_found: [config.nvidia_dir(), engine::dir(&config.install_dir)].iter().any(|d| d.join("nvngx_dlssnr.dll").is_file()),
        status: shared.status.lock().unwrap().clone(),
        busy: *shared.busy.lock().unwrap(),
        settings_found: !game_settings::files(&config.data_dir()).is_empty(),
        app_version: update::current(),
        config,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Rated {
    view: View,
    at_the_end: bool,
}

#[tauri::command]
fn run_rated(felt: best::Felt, shared: State<Arc<Shared>>) -> Result<Rated, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy || launch::game_running() {
        return Err(shared.busy_text("Close the game first, then change the setting."));
    }
    let facts = hardware::facts_here(specs());
    let ran = *shared.ran.lock().unwrap();
    let mut next = None;
    if ran.is_some() && ran == presets::status(&Config::load(), specs()).best {
        let cfg = Config::try_update(|cfg| best::rate(cfg, &facts, felt).map(|n| next = n))?;
        let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
    }
    *shared.ran.lock().unwrap() = None;
    let at_the_end = felt != best::Felt::Good && next.is_none();
    *shared.changed.lock().unwrap() = next;
    drop(busy);
    Ok(Rated { view: view(&shared), at_the_end })
}

fn specs() -> &'static system::Specs {
    static SPECS: Mutex<Option<&'static system::Specs>> = Mutex::new(None);
    let mut known = SPECS.lock().unwrap_or_else(|e| e.into_inner());
    let changed = NEW_CARD.swap(false, std::sync::atomic::Ordering::SeqCst);
    match *known {
        Some(specs) if !changed => specs,
        _ => known.insert(Box::leak(Box::new(system::specs()))),
    }
}

static NEW_CARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn follow_card(cfg: &Config) {
    if system::follow_card(&cfg.data_dir()) {
        NEW_CARD.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn pc_report() -> system::Report {
    let specs = specs();
    system::Report {
        specs: specs.clone(),
        xess_frames: launch::xess_frames_block(specs).is_none(),
        rtx: specs.gpu.as_ref().and_then(system::rtx_series).unwrap_or(0),
        cards: system::cards(),
        outputs: sound::outputs(),
    }
}

#[tauri::command]
async fn state(shared: State<'_, Arc<Shared>>) -> Result<View, String> {
    let shared = shared.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        finish_start();
        specs();
        view(&shared)
    }).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn launcher_language() -> String {
    Config::load().language
}

#[tauri::command]
fn set_launcher_language(language: String) -> Result<(), String> {
    Config::update(|cfg| cfg.language = language)?;
    Ok(())
}

#[tauri::command]
fn set_theme(theme: Theme) -> Result<(), String> {
    Config::update(|cfg| cfg.theme = theme)?;
    Ok(())
}

#[tauri::command]
async fn set_game_dir(path: String, shared: State<'_, Arc<Shared>>) -> Result<(View, Option<PathBuf>), String> {
    let shared = shared.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        shared.require_idle()?;
        let picked = PathBuf::from(path);
        let found = match folders::game(&picked).text() {
            None => None,
            Some(why) => Some(folders::find_game(&picked).ok_or(why)?),
        };
        Config::update(|cfg| {
            cfg.game_dir = Some(found.clone().unwrap_or(picked));
        })?;
        Ok((view(&shared), found))
    })
    .await
    .map_err(|e| e.to_string())?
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
            let mine = c.presets.mine.take();
            c.presets = o.presets;
            c.presets.mine = c.presets.mine.take().or(mine);
            presets::upgrade(c);
            c.theme = o.theme;
            c.language = o.language;
            c.my_pc = o.my_pc.or(c.my_pc.take());
            c.show_picker &= c.my_pc.is_none();
            c.ask_wish = false;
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
    let options = launch::with_game_choices(options);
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
    let facts = hardware::facts_here(specs());
    match tier.as_deref() {
        Some("reset") => presets::start(&mut options, &mut cfg.presets.clone(), &facts),
        None => {
            best::fit(&facts, best::Wish::Balanced, &mut options, &mut cfg.presets.clone());
        }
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
    if launch::game_running() {
        return Err("Close the game first, then change the setting.".into());
    }
    launch::keep_picture();
    let pc = pc.map(|pc| hardware::with_detected_platform(pc, specs()));
    let next = pc.as_ref().map(|p| hardware::resolve(p, &Config::load())).transpose()?;
    let facts = hardware::facts_here(specs());
    let cfg = Config::try_update(|cfg| {
        if let Some(plan) = next {
            presets::choose(cfg, plan.options, plan.presets, &facts)?;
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
fn first_wish(wish: Option<best::Wish>, shared: State<Arc<Shared>>) -> Result<View, String> {
    let busy = shared.busy.lock().unwrap();
    let playing = *busy || launch::game_running();
    if wish.is_some_and(|w| w != best::Wish::Balanced) && playing {
        return Err(shared.busy_text("Close the game first, then change the setting."));
    }
    let facts = hardware::facts_here(specs());
    let fixes = hardware::own_fixes(&hardware::detect_for(specs(), &Config::load()));
    let cfg = Config::try_update(|cfg| best::first_answer(cfg, &facts, wish, &fixes))?;
    if !playing {
        let _ = game_settings::apply(&cfg.data_dir(), &cfg.options);
    }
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
    let options = share::launcher_profile(&PathBuf::from(path), import, Config::load().options)?;
    if import {
        let facts = hardware::facts_here(specs());
        Config::update(|cfg| {
            let mut before = presets::Undo::of(&cfg.options, &cfg.presets);
            before.look = enhancements::look(cfg);
            presets::remember(&mut cfg.presets, &before, &facts);
        })?;
    }
    Ok(options)
}

fn start_fresh(cfg: &mut Config, facts: &presets::Facts) {
    presets::start(&mut cfg.options, &mut cfg.presets, facts);
    cfg.ask_wish = true;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Setup {
    Known,
    Repaired,
    New,
}

static TO_FINISH: Mutex<Option<Setup>> = Mutex::new(None);

fn first_start() {
    let lost = matches!(Config::repair(), Ok(Some(false)));
    let setup = if lost { Setup::Repaired } else if Config::exists() { Setup::Known } else { Setup::New };
    if setup != Setup::New {
        let cfg = Config::load();
        if cfg.settings_version < config::SETTINGS_VERSION || cfg.options.validate().is_err() {
            let _ = Config::update(presets::upgrade);
        }
    }
    *TO_FINISH.lock().unwrap_or_else(|e| e.into_inner()) = Some(setup);
}

pub(crate) fn finish_start() {
    let mut left = TO_FINISH.lock().unwrap_or_else(|e| e.into_inner());
    let Some(setup) = left.take() else { return };
    if setup != Setup::Known {
        let facts = hardware::facts_here(specs());
        let _ = Config::update(|cfg| {
            start_fresh(cfg, &facts);
            if setup == Setup::New {
                cfg.offer_import = config::release_data().is_some();
            }
        });
    } else if presets::seeks_mine(&Config::load()) {
        let facts = hardware::facts_here(specs());
        if presets::find_mine(&mut Config::load(), &facts) {
            let _ = Config::update(|cfg| {
                presets::find_mine(cfg, &facts);
            });
        }
    }
    if !launch::game_running() {
        launch::keep_picture();
    }
}

pub(crate) fn migrate(cfg: &Config) -> Result<(), paths::Missed> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !launch::game_running() {
        match share::restore_left(&cfg.data_dir()) {
            share::Left::Nothing => {}
            share::Left::Back => journal::note(&cfg.logs_dir(), "saves that were left beside their folder were put back"),
            share::Left::Held(_) => {
                journal::note(&cfg.logs_dir(), "saves lie beside their folder and are in use");
                return Ok(());
            }
            share::Left::Several(old) => journal::note(&cfg.logs_dir(), &format!("the save folder is missing and {} older ones lie beside it", old.len())),
        }
    }
    launch::keep_controls(cfg);
    paths::migrate_legacy(&cfg.install_dir).map(|_| ())
}

#[tauri::command]
async fn system_report() -> system::Report {
    follow_card(&Config::load());
    pc_report()
}

#[tauri::command]
async fn card_state() -> Option<bar::CardState> {
    tauri::async_runtime::spawn_blocking(|| bar::look(&system::specs())).await.ok()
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

#[tauri::command(async)]
fn remove_older() -> usize {
    let count = older::remove();
    shortcut::follow();
    count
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
    tauri::async_runtime::spawn_blocking(|| {
        launch::close_own_game(&Config::load())?;
        if !launch::game_running() {
            launch::keep_picture();
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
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
    match share::left() {
        share::Left::Held(old) => Err(share::left_text(&old)),
        _ => Ok(cfg),
    }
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
        launch::keep_picture();
        Config::try_update(|cfg| enhancements::change(cfg, specs(), action))?;
        Ok(())
    }).await?;
    Ok(view(&shared))
}

#[tauri::command]
fn game_options() -> Vec<(String, Option<String>)> {
    let cfg = Config::load();
    let mut values = engine_ini::get(&cfg.data_dir());
    values.push((controls::AIM_SPEED.to_string(), controls::aim_speed(&cfg)));
    values.extend(menu_rows::get(&cfg));
    values
}

#[tauri::command]
fn set_game_option(key: String, value: String, shared: State<Arc<Shared>>) -> Result<(), String> {
    shared.require_idle()?;
    if launch::game_running() {
        return Err("Close the game first, then change the setting.".into());
    }
    launch::keep_picture();
    let cfg = Config::load();
    if key == controls::AIM_SPEED {
        return controls::set_aim_speed(&cfg, &value);
    }
    menu_rows::set(&cfg, &key, &value).unwrap_or_else(|| engine_ini::set(&cfg.data_dir(), &key, &value))?;
    follow_card(&cfg);
    Ok(())
}

#[tauri::command]
async fn warp_file(shared: State<'_, Arc<Shared>>) -> Result<latewarp::Found, String> {
    let _ = shared;
    tauri::async_runtime::spawn_blocking(|| latewarp::found(&Config::load(), specs())).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn choose_warp_file(path: Option<String>, shared: State<'_, Arc<Shared>>) -> Result<latewarp::Found, String> {
    while_idle(shared.inner().clone(), move |_| {
        let file = path.map(std::path::PathBuf::from);
        if let Some(file) = &file {
            latewarp::check(file)?;
        }
        Config::try_update(|cfg| {
            cfg.warp_file = file;
            Ok(())
        })?;
        Ok(latewarp::found(&Config::load(), specs()))
    }).await
}

#[tauri::command]
async fn pack_logs(shared: State<'_, Arc<Shared>>) -> Result<String, String> {
    while_idle(shared.inner().clone(), |_| launch::pack_logs(&Config::load(), specs())).await
}

#[tauri::command]
fn compared() -> Option<String> {
    launch::compared(&Config::load())
}

#[tauri::command]
async fn hdr_screen() -> Option<bool> {
    tauri::async_runtime::spawn_blocking(hdr::supported).await.ok().flatten()
}

#[tauri::command]
fn open_folder(which: String) -> Result<(), String> {
    let cfg = Config::load();
    let path = match which.as_str() {
        "logs" => cfg.logs_dir(),
        "nvidia" => cfg.nvidia_dir(),
        "saves" => share::saves_dir(&cfg.data_dir()),
        "build" => cfg.game_dir.clone().ok_or("No build added yet")?,
        "backups" => share::title_dir(&cfg.data_dir())?.join("backups"),
        _ => cfg.install_dir.clone(),
    };
    std::fs::create_dir_all(&path).ok();
    tauri_plugin_opener::open_path(&path, None::<&str>).map_err(|e| e.to_string())
}

pub fn own_dlls_only() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetDefaultDllDirectories(flags: u32) -> i32;
    }
    const SYSTEM32: u32 = 0x800;
    unsafe { SetDefaultDllDirectories(SYSTEM32) != 0 }
}

pub fn run() {
    let play = front::asked_to_play();
    let mut context = tauri::generate_context!();
    if play {
        context.config_mut().app.windows.iter_mut().for_each(|w| w.visible = false);
    }
    let _instance = match Config::instance() {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            if !front::ask_running(play) {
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
        .setup(move |app| {
            first_start();
            let playing = launch::game_running();
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_title(config::TITLE);
            }
            let shared = Arc::new(Shared::default());
            app.manage(shared.clone());
            hdr::watch(Config::folder(), move || *shared.busy.lock().unwrap() || launch::game_running());
            front::answer(app.handle().clone());
            {
                let app = app.handle().clone();
                std::thread::spawn(move || {
                    let kind = last_run::settle(launch::last_exit);
                    if kind.is_some() {
                        let shared = app.state::<Arc<Shared>>();
                        *shared.cut_short.lock().unwrap() = kind;
                        if !*shared.busy.lock().unwrap() {
                            launch::emit_status(&app, "idle", "Ready");
                        }
                    }
                });
            }
            if play {
                let app = app.handle().clone();
                std::thread::spawn(move || launch::play_now(app, true));
            }
            if playing {
                let app = app.handle().clone();
                std::thread::spawn(move || launch::keep_after_the_game(&app));
            }
            let app = app.handle().clone();
            std::thread::spawn(move || {
                finish_start();
                update::clean_up();
                specs();
                if !launch::game_running() {
                    let cfg = Config::load();
                    let left = engine::clean_up(&cfg.install_dir);
                    if left > 0 {
                        journal::note(&cfg.logs_dir(), &format!("removed {left} unfinished engine folders"));
                    }
                    let _ = migrate(&cfg);
                    if share::left() != share::Left::Nothing && !*app.state::<Arc<Shared>>().busy.lock().unwrap() {
                        launch::emit_status(&app, "idle", "Ready");
                    }
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            let tauri::WindowEvent::CloseRequested { api, .. } = event else { return };
            let shared = window.state::<Arc<Shared>>();
            if shared.close(hdr::pending(&Config::folder())) == launch::Closing::AfterTheGame {
                api.prevent_close();
                let _ = window.hide();
            } else if shared.child.lock().is_ok_and(|child| child.is_some()) {
                journal::note(&Config::load().logs_dir(), "Leila was closed while the game runs");
            }
        })
        .invoke_handler(tauri::generate_handler![
            state,
            card_state,
            warp_file,
            choose_warp_file,
            pack_logs,
            shortcut::add_shortcut,
            report::report_problem,
            report::show_report,
            compared,
            set_theme,
            launcher_language,
            set_launcher_language,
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
            best::best_plans,
            best::best_apply,
            presets::presets_undo,
            presets::presets_mine,
            fits::card_fit,
            fits::fit_apply,
            presets::presets_reset,
            recommended,
            pc_picker,
            preview_pc,
            apply_pc,
            first_wish,
            run_rated,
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
            remove_older,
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
            hdr_screen,
            controls::control_panel,
            controls::edit_controls,
            controls::input_devices,
            controls::capture_input,
            controls::cancel_capture,
            enhancement_panel,
            change_enhancement,
            set_game_option,
            workshop::workshop_state,
            workshop::workshop_picture,
            workshop::workshop_check,
            workshop::workshop_install,
            workshop::workshop_stop,
            workshop::workshop_turn,
            workshop::workshop_remove,
            workshop::workshop_like,
            workshop::workshop_all,
            workshop::workshop_add_file
        ])
        .run(context);
    if started.is_err() {
        front::tell(front::NO_WINDOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use best::Wish;

    #[test]
    fn only_a_long_run_that_ended_well_counts() {
        let seconds = std::time::Duration::from_secs;
        assert!(launch::worth_asking(Some(0), seconds(300)));
        for (exit, ran) in [(Some(0), 299), (Some(1), 900), (Some(-1073741819), 900), (None, 900)] {
            assert!(!launch::worth_asking(exit, seconds(ran)));
        }
    }

    #[test]
    fn the_run_is_asked_about_only_on_an_unchanged_plan_and_not_for_ever() {
        let mut cfg = Config::default();
        assert!(launch::may_ask(&cfg, Some(Wish::Balanced), Some(Wish::Balanced)));
        for (now, ran) in [(Some(Wish::Balanced), None), (None, None), (None, Some(Wish::Balanced)), (Some(Wish::Smoother), Some(Wish::Balanced))] {
            assert!(!launch::may_ask(&cfg, now, ran));
        }
        cfg.run_asked = best::QUESTIONS;
        assert!(!launch::may_ask(&cfg, Some(Wish::Balanced), Some(Wish::Balanced)));
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
        fn FreeLibrary(module: *mut std::ffi::c_void) -> i32;
    }

    fn loads(name: &str) -> bool {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        !module.is_null() && unsafe { FreeLibrary(module) } != 0
    }

    #[test]
    fn a_library_beside_the_launcher_is_not_loaded() {
        const CHILD: &str = "LEILA_TEST_OWN_DLLS";
        if std::env::var_os(CHILD).is_some() {
            let beside = std::env::current_dir().unwrap().join("leila-probe.dll");
            assert!(loads("leila-probe.dll"), "found the normal way");
            assert!(own_dlls_only());
            assert!(!loads("leila-probe.dll") && loads("version.dll") && loads(&beside.to_string_lossy()));
            return;
        }
        let dir = std::env::temp_dir().join(format!("leila-own-dlls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(shell::system32("version.dll"), dir.join("leila-probe.dll")).unwrap();
        let ended = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::a_library_beside_the_launcher_is_not_loaded"])
            .env(CHILD, "1")
            .current_dir(&dir)
            .output()
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(ended.status.success() && String::from_utf8_lossy(&ended.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&ended.stdout));
    }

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
