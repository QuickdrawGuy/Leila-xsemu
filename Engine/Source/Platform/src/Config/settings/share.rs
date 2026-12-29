use std::path::{Path, PathBuf};
use std::sync::Mutex;

use leila_game::settings::{SETTINGS, When};

use crate::modules::gameinput::mouse::{self, AutoCenterMode, ControlsImport, Profile};

use super::extra::{self, STARTS, Store};
use super::{LAYER_KEYS, Pick, State, look, menu, parse as parse_choice, save};

const NOTE_COLUMNS: usize = 74;

pub(super) const FILE_NAME: &str = "leila-settings-export.ini";
const FORMAT: &str = "leila-settings";
const VERSION: u32 = 1;
const MAX_BYTES: u64 = 1 << 20;

const HEADER: &str = "leila-settings";
const SETTINGS_SECTION: &str = "settings";
const MENU_SECTION: &str = "menu";
const CONTROLS_SECTION: &str = "controls";

const EXCLUDED: &[&str] = &["stream_budget", "card_budget"];

pub(super) fn excluded(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    LAYER_KEYS.contains(&k.as_str())
        || EXCLUDED.contains(&k.as_str())
        || k.ends_with("_dir")
        || k.ends_with("_id")
        || ["path", "folder", "dll", "device", "guid", "serial"].iter().any(|w| k.contains(w))
}

fn looks_like_path(value: &str) -> bool {
    value.contains(":\\") || value.contains(":/") || value.starts_with("\\\\") || value.starts_with('/') || value.contains('\\')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) section: &'static str,
    pub(super) key: String,
    pub(super) value: String,
}

fn entry(section: &'static str, key: &str, value: impl Into<String>) -> Entry {
    Entry { section, key: key.to_owned(), value: value.into() }
}

fn not_kept(key: &str) -> bool {
    matches!(
        key,
        "graphics_preset"
            | "panel_shown"
            | "weather"
            | "memory_back"
            | "memory_ease"
            | "whole_world"
            | "light_shapes"
            | "straight_to_card"
            | "graphics_card"
            | "cores_fit"
            | "card_uploads"
            | "upload_order"
            | "card_pack"
            | "pc_memory"
            | "reset_clean"
            | "save_beside"
            | "warp_smooth"
            | "fg_wake"
            | "storage_held"
            | "lists_ahead"
            | "late_unmap"
            | "volume_alias"
            | "card_tables"
            | "async_compute"
            | "fg_own_queue"
            | "native_draws"
            | "compare"
            | "fsr_multi"
            | "kept_textures"
            | "hdr"
            | "hdr_brightness"
            | "display_mode"
            | "fg_backend"
            | "discord"
            | "long_loads"
            | "effect_wait"
            | "processor"
            | "texture_scale"
            | "shadow_detail"
            | "card_pace"
            | "menu_rate"
            | "volume"
            | "mute_background"
            | "sound_device"
    )
}

pub(super) fn snapshot(s: &State) -> Vec<Entry> {
    let mut out = Vec::new();
    for o in &s.opts {
        let text = o.wanted.map_or("default", |i| o.def.choices[i].text);
        out.push(entry(SETTINGS_SECTION, o.def.key, text));
    }
    out.push(entry(MENU_SECTION, "style", if menu::classic(s) { "classic" } else { "new" }));
    out.push(entry(MENU_SECTION, "see", menu::see(s).to_string()));
    out.push(entry(MENU_SECTION, "text", look::text_name(s)));
    if menu::value(s, "console").is_some() {
        out.push(entry(MENU_SECTION, "console", if menu::series_s(s) { "series-s" } else { "series-x" }));
    }
    for (i, start) in STARTS.iter().enumerate() {
        if start.store == Store::Menu && !not_kept(start.key) {
            out.push(entry(MENU_SECTION, start.key, start.all()[extra::current(s, i)].0));
        }
    }
    let profile = mouse::profile();
    out.push(entry(CONTROLS_SECTION, "profile", profile.as_str()));
    out.push(entry(CONTROLS_SECTION, "enabled", if mouse::live_enabled() { "1" } else { "0" }));
    out.push(entry(CONTROLS_SECTION, "sensitivity", format!("{:.2}", mouse::look_sensitivity())));
    out.push(entry(CONTROLS_SECTION, "ads_sensitivity", mouse::ads_sensitivity().to_string()));
    out.push(entry(CONTROLS_SECTION, "invert_y", if mouse::look_invert_y() { "1" } else { "0" }));
    out.push(entry(CONTROLS_SECTION, "wheel_invert", if mouse::wheel_invert() { "1" } else { "0" }));
    out.push(entry(CONTROLS_SECTION, "vehicle_auto_center", mouse::vehicle_auto_center_mode().ini_value()));
    out.push(entry(CONTROLS_SECTION, "keyboard_driving", if mouse::keyboard_driving_wanted() { "1" } else { "0" }));
    if profile == Profile::Custom {
        for m in mouse::CONTROLS {
            if let Some(text) = mouse::binding_text(m.key) {
                out.push(entry(CONTROLS_SECTION, m.key, text));
            }
        }
    }
    out.retain(|e| !excluded(&e.key));
    out
}

pub(super) fn render(entries: &[Entry]) -> String {
    let mut out = String::from(
        "; Leila settings export (F1 menu). Share this file and import it with\n\
         ; F1 > Import settings, or with Import in the launcher.\n\
         ; Never in it: folders (pipeline cache), paths, DLLs, device names,\n\
         ; memory budgets. Unknown keys are ignored and invalid values skipped.\n\n",
    );
    out.push_str(&format!("[{HEADER}]\nformat = {FORMAT}\nversion = {VERSION}\n"));
    for section in [SETTINGS_SECTION, MENU_SECTION, CONTROLS_SECTION] {
        let mut any = false;
        for e in entries.iter().filter(|e| e.section == section) {
            if !any {
                out.push_str(&format!("\n[{section}]\n"));
                any = true;
            }
            out.push_str(&format!("{} = {}\n", e.key, e.value));
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub(super) number: usize,
    pub(super) section: String,
    pub(super) key: String,
    pub(super) value: String,
}

pub(super) fn parse(text: &str) -> Result<Vec<Line>, String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut section = String::new();
    let mut lines = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let t = raw.split([';', '#']).next().unwrap_or("").trim();
        if t.is_empty() {
            continue;
        }
        if let Some(name) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            lines.push(Line { number: i + 1, section: section.clone(), key: k.trim().to_ascii_lowercase(), value: v.trim().to_owned() });
        }
    }
    let header = |key: &str| lines.iter().rev().find(|l| l.section == HEADER && l.key == key).map(|l| l.value.as_str());
    let version = header("version")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|_| header("format").is_none_or(|f| f.eq_ignore_ascii_case(FORMAT)))
        .ok_or_else(|| "not a settings file made by the export (no [leila-settings] version)".to_owned())?;
    if version == 0 || version > VERSION {
        return Err(format!("version {version} is not one this build reads (it reads up to {VERSION})"));
    }
    Ok(lines)
}

#[derive(Debug, PartialEq)]
pub(super) enum MenuSet {
    Style { classic: bool },
    See(u8),
    Text(&'static str),
    Console { series_s: bool },
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) settings: Vec<(usize, Pick)>,
    pub(super) menu: Vec<MenuSet>,
    pub(super) starts: Vec<(usize, usize)>,
    pub(super) controls: ControlsImport,
    pub(super) skipped: Vec<(String, String)>,
    pub(super) ignored: Vec<String>,
}

impl Plan {
    #[cfg(test)]
    pub(super) fn count(&self) -> usize {
        self.settings.len() + self.menu.len() + self.starts.len() + self.controls.count()
    }
}

fn flag(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn not_a_value(plan: &mut Plan, name: &str, value: &str) {
    plan.skipped.push((name.to_owned(), format!("`{value}` is not a value it takes")));
}

fn last_line_wins(lines: &[Line]) -> Vec<&Line> {
    let mut seen = std::collections::HashSet::new();
    let mut kept: Vec<&Line> = lines.iter().rev().filter(|l| seen.insert((l.section.as_str(), l.key.as_str()))).collect();
    kept.reverse();
    kept
}

pub(super) fn plan(lines: &[Line]) -> Plan {
    plan_for(lines, look::from_launcher())
}

fn launcher_keeps(key: &str, value: &str) -> bool {
    let sent = menu::own_default(key, true).is_some() || matches!(key, "frame_generation" | "frame_generator");
    matches!(key, "resolution" | "upscaler") || (sent && value.eq_ignore_ascii_case("default"))
}

fn plan_for(lines: &[Line], launcher: bool) -> Plan {
    let mut plan = Plan::default();
    for l in last_line_wins(lines) {
        if l.section == HEADER {
            continue;
        }
        let name = format!("{}.{}", l.section, l.key);
        if excluded(&l.key) {
            plan.skipped.push((name, "machine-specific, never imported".to_owned()));
            continue;
        }
        if looks_like_path(&l.value) {
            plan.skipped.push((name, "a path, never imported".to_owned()));
            continue;
        }
        let bad = |plan: &mut Plan| not_a_value(plan, &name, &l.value);
        match l.section.as_str() {
            SETTINGS_SECTION => match SETTINGS.iter().position(|d| d.key == leila_game::settings::renamed_key(&l.key).unwrap_or(&l.key)) {
                None => plan.ignored.push(name),
                Some(i) if launcher && launcher_keeps(SETTINGS[i].key, &l.value) => plan.ignored.push(name),
                Some(i) => match parse_choice(&SETTINGS[i], &l.value) {
                    Some(pick) => plan.settings.push((i, pick)),
                    None => bad(&mut plan),
                },
            },
            MENU_SECTION => match l.key.as_str() {
                "style" => match l.value.to_ascii_lowercase().as_str() {
                    "classic" => plan.menu.push(MenuSet::Style { classic: true }),
                    "new" => plan.menu.push(MenuSet::Style { classic: false }),
                    _ => bad(&mut plan),
                },
                "see" => match l.value.parse::<u8>().ok().filter(|v| menu::SEES.contains(v)) {
                    Some(v) => plan.menu.push(MenuSet::See(v)),
                    None => bad(&mut plan),
                },
                "text" => match look::text_names().iter().find(|t| t.eq_ignore_ascii_case(&l.value)) {
                    Some(t) => plan.menu.push(MenuSet::Text(t)),
                    None => bad(&mut plan),
                },
                "console" => match l.value.to_ascii_lowercase().as_str() {
                    "series-s" => plan.menu.push(MenuSet::Console { series_s: true }),
                    "series-x" => plan.menu.push(MenuSet::Console { series_s: false }),
                    _ => bad(&mut plan),
                },
                key => match STARTS.iter().position(|st| st.key == key && st.store == Store::Menu && !not_kept(key)) {
                    None => plan.ignored.push(name),
                    Some(i) => match STARTS[i].all().iter().position(|v| v.0.eq_ignore_ascii_case(&l.value)) {
                        Some(v) => plan.starts.push((i, v)),
                        None => bad(&mut plan),
                    },
                },
            },
            CONTROLS_SECTION => match l.key.as_str() {
                "profile" => match Profile::parse(&l.value) {
                    Some(p) => plan.controls.profile = Some(p),
                    None => bad(&mut plan),
                },
                "enabled" => match flag(&l.value) {
                    Some(v) => plan.controls.enabled = Some(v),
                    None => bad(&mut plan),
                },
                "invert_y" => match flag(&l.value) {
                    Some(v) => plan.controls.invert_y = Some(v),
                    None => bad(&mut plan),
                },
                "wheel_invert" => match flag(&l.value) {
                    Some(v) => plan.controls.wheel_invert = Some(v),
                    None => bad(&mut plan),
                },
                "sensitivity" => match l.value.parse::<f32>().ok().filter(|v| (mouse::MIN_SENS..=mouse::MAX_SENS).contains(v)) {
                    Some(v) => plan.controls.sensitivity = Some(v),
                    None => bad(&mut plan),
                },
                "ads_sensitivity" => match l.value.parse::<f32>().ok().filter(|v| (0.1..=2.0).contains(v)) {
                    Some(v) => plan.controls.ads_sensitivity = Some(v),
                    None => bad(&mut plan),
                },
                "keyboard_driving" => match flag(&l.value) {
                    Some(v) => plan.controls.keyboard_driving = Some(v),
                    None => bad(&mut plan),
                },
                "vehicle_auto_center" => match AutoCenterMode::parse(&l.value) {
                    Some(m) => plan.controls.vehicle_auto_center = Some(m),
                    None => bad(&mut plan),
                },
                key => match mouse::CONTROLS.iter().find(|m| m.key == key) {
                    None => plan.ignored.push(name),
                    Some(m) => match mouse::clean_binding(&l.value) {
                        Some(text) => plan.controls.binds.push((m.key, text)),
                        None => bad(&mut plan),
                    },
                },
            },
            _ => plan.ignored.push(name),
        }
    }
    plan
}

pub(super) struct Outcome {
    pub(super) applied: usize,
    pub(super) skipped: Vec<(String, String)>,
    pub(super) ignored: usize,
    pub(super) restart: bool,
}

impl Outcome {
    pub(super) fn note(&self) -> String {
        let mut note = leila_core::i18n::format("share.imported", &[&self.applied, &self.skipped.len(), &self.ignored]);
        if self.restart {
            note.push(' ');
            note.push_str(leila_core::i18n::text("share.restart"));
        }
        note
    }
}

fn start_needs_restart(key: &str) -> bool {
    start_needs_restart_with_haptics(key, crate::modules::gameinput::dualsense_haptics_live())
}

fn start_needs_restart_with_haptics(key: &str, haptics_live: bool) -> bool {
    !matches!(key, "display_mode" | "ds_trigger_strength" | "ds_lightbar" | "haptics_gain")
        && !key.starts_with("panel_")
        && !(key == "ds_haptics" && haptics_live)
}

fn controls_need_restart(c: &ControlsImport, running_keyboard_driving: bool, auto_center_now: AutoCenterMode, hook_active: bool) -> bool {
    c.keyboard_driving.is_some_and(|v| v != running_keyboard_driving)
        || (!hook_active && c.vehicle_auto_center.is_some_and(|m| m != auto_center_now))
}

pub(super) fn apply(s: &mut State, mut plan: Plan) -> Outcome {
    let mut applied = 0;
    let mut restart = false;
    for (i, pick) in std::mem::take(&mut plan.settings) {
        let key = SETTINGS[i].key;
        if let Some(var) = s.opts[i].def.env.filter(|_| s.opts[i].env.is_some()) {
            plan.skipped.push((format!("{SETTINGS_SECTION}.{key}"), format!("fixed by {var} in the environment")));
            continue;
        }
        if s.opts[i].wanted != pick && matches!(s.opts[i].when(s.live), When::Start(_)) {
            restart = true;
        }
        menu::change(s, i, pick);
        applied += 1;
    }
    for set in std::mem::take(&mut plan.menu) {
        match set {
            MenuSet::Style { classic } => {
                if menu::classic(s) != classic {
                    menu::switch_style(s);
                }
            }
            MenuSet::See(v) => menu::set_see(s, v),
            MenuSet::Text(name) => menu::set_value(s, "text", (name != look::text_names()[0]).then_some(name)),
            MenuSet::Console { series_s } => {
                if menu::console_fixed() {
                    plan.skipped.push((format!("{MENU_SECTION}.console"), "fixed on the command line".to_owned()));
                    continue;
                }
                if menu::series_s(s) != series_s {
                    menu::switch_console(s);
                    restart = true;
                }
            }
        }
        applied += 1;
    }
    for (i, v) in std::mem::take(&mut plan.starts) {
        let key = STARTS[i].key;
        if extra::fixed(i) {
            plan.skipped.push((format!("{MENU_SECTION}.{key}"), "fixed by the environment or command line".to_owned()));
            continue;
        }
        if extra::current(s, i) != v {
            extra::set(s, i, v);
            restart |= start_needs_restart(key);
        }
        applied += 1;
    }
    let mut controls = std::mem::take(&mut plan.controls);
    if controls.enabled.is_some() && mouse::controls_mode() == mouse::ControlsMode::Pad {
        controls.enabled = None;
        plan.skipped.push((format!("{CONTROLS_SECTION}.enabled"), "fixed by LEILA_CONTROLS=pad".to_owned()));
    }
    let controls_count = controls.count();
    let controls_restart = controls_need_restart(
        &controls,
        crate::vehicle::keyboard_driving(),
        mouse::vehicle_auto_center_mode(),
        crate::vehicle::auto_center_hook_active(),
    );
    if controls_count > 0 {
        match mouse::import_controls(&controls) {
            Ok(path) => {
                applied += controls_count;
                restart |= controls_restart;
                leila_core::say!("settings       import: controls saved to {}", path.display());
            }
            Err(e) => plan.skipped.push((format!("{CONTROLS_SECTION}.*"), format!("controls.ini not saved ({e})"))),
        }
    }
    for (key, why) in &plan.skipped {
        leila_core::say!("settings       import: skipped {key}: {why}");
    }
    for key in &plan.ignored {
        leila_core::say!("settings       import: ignored unknown key {key}");
    }
    Outcome { applied, skipped: plan.skipped, ignored: plan.ignored.len(), restart }
}

pub(super) fn import_file(s: &mut State, path: &Path) -> String {
    let result = (|| -> Result<Outcome, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > MAX_BYTES {
            return Err("the file is too large to be a settings file".to_owned());
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let lines = parse(&mouse::decode_controls(&bytes))?;
        Ok(apply(s, plan(&lines)))
    })();
    match result {
        Ok(outcome) => {
            leila_core::say!(
                "settings       import: {}: {} applied, {} skipped, {} ignored{}",
                path.display(),
                outcome.applied,
                outcome.skipped.len(),
                outcome.ignored,
                if outcome.restart { ", some at the next start" } else { "" }
            );
            outcome.note()
        }
        Err(e) => {
            leila_core::say!("settings       import: {} not imported ({e})", path.display());
            leila_core::i18n::format("share.import_failed", &[&e])
        }
    }
}

pub(super) const PENDING_NAME: &str = "leila-settings-pending.ini";

pub(super) fn write_waiting(settings: &Path) {
    let read = |path: &Path| std::fs::read(path).map(|bytes| mouse::decode_controls(&bytes));
    let pending = settings.with_file_name(PENDING_NAME);
    if std::fs::metadata(&pending).is_ok_and(|m| m.len() > MAX_BYTES) {
        return;
    }
    let Some(lines) = read(&pending).ok().and_then(|text| parse(&text).ok()) else { return };
    let plan = plan(&lines);
    let before = match super::read_text(settings) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => super::file::default_text(),
        Err(_) => return,
    };
    let after = with_settings(&before, &plan.settings);
    let menu_before = super::menu_values(settings);
    let menu_after = with_starts(menu_before.clone(), &plan.starts, extra::fixed);
    if after != before && let Err(e) = save(settings, &after) {
        leila_core::say!("settings       import: {} not written ({e})", settings.display());
    }
    if menu_after != menu_before {
        let text: String = menu_after.iter().map(|(k, v)| format!("{k} = {v}\n")).collect();
        if let Err(e) = save(&super::menu_path(settings), &text) {
            leila_core::say!("settings       import: the menu's file not written ({e})");
        }
    }
}

fn with_settings(text: &str, picks: &[(usize, Pick)]) -> String {
    let mut file = super::file::File::parse(text);
    let mut changed = false;
    for &(i, pick) in picks {
        let def = &SETTINGS[i];
        if super::env(def).is_some() || in_file(&file, def.key) == Some(pick) {
            continue;
        }
        let choice = pick.map(|p| def.choices[p].text);
        file.set(def.key, choice.unwrap_or("default"), def.page);
        changed = true;
        let on = |key: &str| {
            let Some(other) = SETTINGS.iter().find(|d| d.key == key) else { return false };
            let value = super::env(other).map(|(_, v)| v);
            value.or_else(|| in_file(&file, key).flatten().map(|p| other.choices[p].value)).is_some_and(|v| v != 0.0)
        };
        if let Some((key, value)) = menu::goes_with(def.key, choice, on)
            && let Some(other) = SETTINGS.iter().find(|d| d.key == key && super::env(d).is_none())
        {
            file.set(key, value, other.page);
        }
    }
    if changed { file.text() } else { text.to_owned() }
}

fn in_file(file: &super::file::File, key: &str) -> Option<Pick> {
    let def = SETTINGS.iter().find(|d| d.key == key)?;
    file.entries().filter(|e| e.key == key).filter_map(|e| parse_choice(def, e.value)).last()
}

fn with_starts(
    mut menu: std::collections::BTreeMap<String, String>,
    starts: &[(usize, usize)],
    fixed: impl Fn(usize) -> bool,
) -> std::collections::BTreeMap<String, String> {
    for &(i, v) in starts {
        let start = &STARTS[i];
        if fixed(i) || start.key.starts_with("panel_") {
            continue;
        }
        let value = start.all()[v].0;
        if v == extra::default_of(start) || value.is_empty() {
            menu.remove(start.key);
        } else {
            menu.insert(start.key.to_owned(), value.to_owned());
        }
    }
    menu
}

pub(super) fn apply_pending(s: &mut State) -> bool {
    let pending = s.path.with_file_name(PENDING_NAME);
    if !pending.is_file() {
        return false;
    }
    let _ = import_file(s, &pending);
    if let Err(e) = std::fs::remove_file(&pending) {
        leila_core::say!("settings       import: {} not removed ({e})", pending.display());
    }
    true
}

pub(super) fn absolute_clean(path: &Path) -> PathBuf {
    let path = if path.as_os_str().is_empty() { Path::new(".") } else { path };
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(strip_verbatim(&abs.to_string_lossy()))
}

fn strip_verbatim(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.to_owned()
    }
}

fn shorten_tail(text: &str, width: usize) -> String {
    let n = text.chars().count();
    if n <= width {
        return text.to_owned();
    }
    let keep = width.saturating_sub(3);
    let tail: String = text.chars().skip(n - keep).collect();
    format!("...{tail}")
}

pub(super) fn export_path(s: &State) -> PathBuf {
    s.path.with_file_name(FILE_NAME)
}

pub(super) fn export(s: &State) -> String {
    let entries = snapshot(s);
    let path = export_path(s);
    match save(&path, &render(&entries)) {
        Ok(()) => {
            let full = absolute_clean(&path);
            leila_core::say!("settings       export: {} values written to {}", entries.len(), full.display());
            show_in_explorer(&full);
            let room = NOTE_COLUMNS.saturating_sub(leila_core::i18n::display_width(&leila_core::i18n::format("share.exported", &[&entries.len(), &""])));
            leila_core::i18n::format("share.exported", &[&entries.len(), &shorten_tail(&full.to_string_lossy(), room)])
        }
        Err(e) => {
            leila_core::say!("settings       export: {} not written ({e})", path.display());
            leila_core::i18n::format("share.export_failed", &[&e])
        }
    }
}

#[cfg(windows)]
fn show_in_explorer(file: &Path) {
    use std::os::windows::process::CommandExt;
    let arg = format!("/select,\"{}\"", file.display());
    let _ = std::thread::Builder::new().name("leila-show-export".into()).spawn(move || {
        if let Err(e) = std::process::Command::new("explorer.exe").raw_arg(arg).spawn() {
            tracing::warn!("settings: explorer.exe did not open the export ({e})");
        }
    });
}

#[cfg(not(windows))]
fn show_in_explorer(_file: &Path) {}

#[derive(Default)]
enum Dialog {
    #[default]
    Idle,
    Running,
    Done(Result<Option<PathBuf>, String>),
}

static DIALOG: Mutex<Dialog> = Mutex::new(Dialog::Idle);

fn dialog() -> std::sync::MutexGuard<'static, Dialog> {
    DIALOG.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn picking() -> bool {
    matches!(*dialog(), Dialog::Running)
}

pub(super) fn take_picked() -> Option<Result<Option<PathBuf>, String>> {
    let mut state = dialog();
    if matches!(*state, Dialog::Done(_)) {
        match std::mem::take(&mut *state) {
            Dialog::Done(result) => Some(result),
            _ => None,
        }
    } else {
        None
    }
}

pub(super) fn start_picker(start: Option<PathBuf>) -> bool {
    {
        let mut state = dialog();
        if !matches!(*state, Dialog::Idle) {
            return false;
        }
        *state = Dialog::Running;
    }
    let owner = game_window();
    let spawned = std::thread::Builder::new().name("leila-import-dialog".into()).spawn(move || {
        let result = std::panic::catch_unwind(|| pick_file(owner, start.as_deref()))
            .unwrap_or_else(|_| Err("the file dialog failed".to_owned()));
        *dialog() = Dialog::Done(result);
    });
    if spawned.is_err() {
        *dialog() = Dialog::Idle;
        return false;
    }
    true
}

#[cfg(windows)]
fn game_window() -> isize {
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return 0;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == GetCurrentProcessId() { hwnd as isize } else { 0 }
    }
}

#[cfg(not(windows))]
fn game_window() -> isize {
    0
}

#[cfg(windows)]
fn pick_file(owner: isize, start: Option<&Path>) -> Result<Option<PathBuf>, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FileOpenDialog, IFileOpenDialog, IShellItem,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::{HRESULT, PCWSTR, w};

    const ERROR_CANCELLED: u32 = 1223;
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if init.is_err() {
            return Err(format!("COM did not start ({init:?})"));
        }
        let result = (|| -> windows::core::Result<Option<PathBuf>> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let options = dialog.GetOptions()?;
            dialog.SetOptions(options | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR)?;
            dialog.SetTitle(w!("Import settings (.ini)"))?;
            let types = [
                COMDLG_FILTERSPEC { pszName: w!("Settings (*.ini)"), pszSpec: w!("*.ini") },
                COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
            ];
            dialog.SetFileTypes(&types)?;
            if let Some(start) = start {
                let wide: Vec<u16> = start.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None) {
                    let _ = dialog.SetFolder(&item);
                }
            }
            let parent = (owner != 0).then(|| HWND(owner as *mut core::ffi::c_void));
            if let Err(e) = dialog.Show(parent) {
                if e.code() == HRESULT::from_win32(ERROR_CANCELLED) {
                    return Ok(None);
                }
                return Err(e);
            }
            let item = dialog.GetResult()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            Ok(Some(path))
        })();
        CoUninitialize();
        result.map_err(|e| e.to_string())
    }
}

#[cfg(not(windows))]
fn pick_file(_owner: isize, _start: Option<&Path>) -> Result<Option<PathBuf>, String> {
    Err("no file dialog on this host".to_owned())
}

pub(super) fn finish_pick(s: &mut State, result: Result<Option<PathBuf>, String>) -> String {
    match result {
        Ok(None) => leila_core::i18n::text("share.cancelled").to_owned(),
        Err(e) => leila_core::i18n::format("share.dialog_failed", &[&e]),
        Ok(Some(path)) => import_file(s, &path),
    }
}

pub(super) fn start_import(s: &State) -> String {
    let start = Some(absolute_clean(s.path.parent().unwrap_or(Path::new(""))));
    if start_picker(start) {
        leila_core::i18n::text("share.choose").to_owned()
    } else {
        leila_core::i18n::text("share.dialog_busy").to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<Entry> {
        vec![
            entry(SETTINGS_SECTION, "gamma", "default"),
            entry(SETTINGS_SECTION, "upscaler", "default"),
            entry(MENU_SECTION, "style", "new"),
            entry(MENU_SECTION, "see", "30"),
            entry(MENU_SECTION, "text", "large"),
            entry(MENU_SECTION, "advisor", "0"),
            entry(CONTROLS_SECTION, "profile", "custom"),
            entry(CONTROLS_SECTION, "sensitivity", "1.50"),
            entry(CONTROLS_SECTION, "invert_y", "1"),
            entry(CONTROLS_SECTION, "vehicle_auto_center", "auto"),
            entry(CONTROLS_SECTION, "keyboard_driving", "1"),
            entry(CONTROLS_SECTION, "move_up", "Up"),
            entry(CONTROLS_SECTION, "enter_vehicle", "F, E"),
            entry(CONTROLS_SECTION, "jump", "none"),
        ]
    }

    #[test]
    fn what_is_exported_is_imported_as_it_was() {
        let text = render(&entries());
        assert!(text.contains("[leila-settings]\nformat = leila-settings\nversion = 1"), "{text}");
        let plan = plan(&parse(&text).expect("our own export parses"));
        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert!(plan.ignored.is_empty(), "{:?}", plan.ignored);
        let keys: Vec<&str> = plan.settings.iter().map(|&(i, _)| SETTINGS[i].key).collect();
        assert_eq!(keys, ["gamma", "upscaler"]);
        assert!(plan.settings.iter().all(|&(_, pick)| pick.is_none()), "default stays default");
        assert_eq!(plan.menu, [MenuSet::Style { classic: false }, MenuSet::See(30), MenuSet::Text("large")]);
        assert_eq!(plan.starts.len(), 1);
        let (i, v) = plan.starts[0];
        assert_eq!((STARTS[i].key, STARTS[i].values[v].0), ("advisor", "0"));
        let c = &plan.controls;
        assert_eq!(c.profile, Some(Profile::Custom));
        assert_eq!(c.sensitivity, Some(1.5));
        assert_eq!(c.invert_y, Some(true));
        assert_eq!(c.vehicle_auto_center, Some(AutoCenterMode::Auto));
        assert_eq!(
            c.binds,
            [("move_up", "Up".to_owned()), ("enter_vehicle", "F, E".to_owned()), ("jump", "none".to_owned())]
        );
        assert_eq!(c.keyboard_driving, Some(true));
        assert_eq!(plan.count(), 2 + 3 + 1 + 5 + 3);
    }

    #[test]
    fn a_choice_of_every_option_round_trips() {
        for def in SETTINGS.iter() {
            let mut texts = vec!["default"];
            texts.extend(def.choices.iter().map(|c| c.text));
            for (n, text) in texts.iter().enumerate() {
                let file = render(&[entry(SETTINGS_SECTION, def.key, *text)]);
                let plan = plan(&parse(&file).unwrap());
                assert!(plan.skipped.is_empty(), "{} = {text}: {:?}", def.key, plan.skipped);
                let (i, pick) = plan.settings[0];
                assert_eq!(SETTINGS[i].key, def.key);
                assert_eq!(pick, n.checked_sub(1), "{} = {text}", def.key);
            }
        }
    }

    const OLD_EXPORT: &str = "[leila-settings]\nversion = 1\n[settings]\nresolution = 3840x2160\nupscaler = default\n\
        upscaler_mode = default\nupscaler_sharpening = default\nreflex = default\nframe_rate = default\ntexture_detail = default\n\
        frame_generation = default\nframe_generator = default\ngamma = default\n\
        [menu]\ndisplay_mode = windowed\nfg_backend = ngx\nrain = 1\n";

    #[test]
    fn an_older_export_lowers_nothing_in_a_run_of_the_launcher() {
        let lines = parse(OLD_EXPORT).unwrap();
        let settings = |plan: &Plan| plan.settings.iter().map(|&(i, _)| SETTINGS[i].key).collect::<Vec<_>>();
        let plan = plan_for(&lines, true);
        assert_eq!(settings(&plan), ["gamma"]);
        assert_eq!(
            plan.ignored,
            [
                "settings.resolution",
                "settings.upscaler",
                "settings.upscaler_mode",
                "settings.upscaler_sharpening",
                "settings.reflex",
                "settings.frame_rate",
                "settings.texture_detail",
                "settings.frame_generation",
                "settings.frame_generator",
                "menu.display_mode",
                "menu.fg_backend",
            ]
        );
        assert_eq!(plan.starts.iter().map(|&(i, _)| STARTS[i].key).collect::<Vec<_>>(), ["rain"]);
        assert!(plan.skipped.is_empty());
        let chosen = parse("[leila-settings]\nversion = 1\n[settings]\nupscaler_mode = quality\nreflex = off\n").unwrap();
        assert_eq!(settings(&plan_for(&chosen, true)), ["upscaler_mode", "reflex"]);
        let alone = plan_for(&lines, false);
        assert_eq!(alone.settings.len(), 10);
        assert_eq!(alone.ignored, ["menu.display_mode", "menu.fg_backend"]);
    }

    #[test]
    fn a_waiting_import_is_in_the_files_before_the_start_reads_them() {
        let dir = std::env::temp_dir().join(format!("leila-waiting-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let settings = dir.join("settings.ini");
        let pending = dir.join(PENDING_NAME);
        write_waiting(&settings);
        assert!(!settings.exists(), "nothing waits, nothing is written");
        std::fs::write(&settings, "[picture]\nray_reconstruction = off\ngamma = 9\n").unwrap();
        std::fs::write(dir.join("menu_style.ini"), "rain = 1\ntext = large\n").unwrap();
        std::fs::write(
            &pending,
            "[leila-settings]\nversion = 1\n[settings]\nraw_reflections = on\n[menu]\nrain = 0\nsharp_angles = 1\npanel_scale = 90\n[controls]\ninvert_y = 1\n",
        )
        .unwrap();
        write_waiting(&settings);
        let text = std::fs::read_to_string(&settings).unwrap();
        let menu = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap();
        let waits = pending.is_file();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(text.contains("raw_reflections = on") && text.contains("ray_reconstruction = on") && text.contains("gamma = 9"), "{text}");
        assert_eq!(menu, "sharp_angles = 1\ntext = large\n");
        assert!(waits, "the rest of it is imported later");
    }

    #[test]
    fn an_export_with_an_old_key_still_imports() {
        let text = "[leila-settings]\nversion = 1\n[settings]\ntex_lod_scale_global = 0.75\n";
        let plan = plan(&parse(text).unwrap());
        assert_eq!(plan.settings.len(), 1);
        assert_eq!(SETTINGS[plan.settings[0].0].key, "texture_distance_all");
        assert!(plan.ignored.is_empty());
    }

    #[test]
    fn unknown_keys_are_ignored_and_invalid_values_are_skipped() {
        let text = "[leila-settings]\nversion = 1\n[settings]\nno_such_option = 3\ngamma = banana\nupscaler = default\n\
                    [menu]\nsee = 33\nstyle = sideways\nfuture_thing = 1\n[controls]\nsensitivity = 99\nmove_up = NotAKey\n\
                    invert_y = maybe\n[extras]\nx = 1\n";
        let plan = plan(&parse(text).unwrap());
        assert_eq!(plan.settings.len(), 1);
        assert_eq!(SETTINGS[plan.settings[0].0].key, "upscaler");
        assert!(plan.menu.is_empty());
        let skipped: Vec<&str> = plan.skipped.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            skipped,
            ["settings.gamma", "menu.see", "menu.style", "controls.sensitivity", "controls.move_up", "controls.invert_y"]
        );
        assert_eq!(plan.ignored, ["settings.no_such_option", "menu.future_thing", "extras.x"]);
        assert_eq!(plan.count(), 1);
    }

    #[test]
    fn machine_specific_keys_and_paths_are_never_imported() {
        let text = "[leila-settings]\nversion = 1\n[layer]\nkeep_graphics_pipelines = 1\npipeline_cache_dir = E:\\pso\n\
                    [settings]\npipeline_cache_dir = default\ngamma = D:\\x\n[menu]\nstream_budget = 4000\ncard_budget = 8192\n\
                    dlss_dll_path = C:\\a.dll\nstyle = /etc/passwd\n";
        let plan = plan(&parse(text).unwrap());
        assert_eq!(plan.count(), 0);
        assert_eq!(plan.skipped.len(), 8, "{:?}", plan.skipped);
        assert!(plan.ignored.is_empty());
    }

    #[test]
    fn the_export_never_has_a_machine_specific_key() {
        for key in LAYER_KEYS.iter().chain(EXCLUDED) {
            assert!(excluded(key), "{key}");
        }
        for def in SETTINGS.iter() {
            assert!(!excluded(def.key), "{} would never be exported", def.key);
        }
        for st in STARTS {
            assert_eq!(excluded(st.key), matches!(st.key, "stream_budget" | "card_budget" | "sound_device"), "{}", st.key);
        }
        for m in mouse::CONTROLS {
            assert!(!excluded(m.key), "{} would never be exported", m.key);
        }
        let mut e = entries();
        e.push(entry(SETTINGS_SECTION, "pipeline_cache_dir", "default"));
        e.retain(|x| !excluded(&x.key));
        let text: String = render(&e).lines().filter(|l| !l.starts_with(';')).collect::<Vec<_>>().join("\n");
        for bad in [
            "pipeline_cache_dir",
            "keep_graphics_pipelines",
            "ray_tracing",
            "stream_budget",
            "card_budget",
            ":\\",
            "dll",
        ] {
            assert!(!text.to_ascii_lowercase().contains(bad), "{bad} in {text}");
        }
    }

    #[test]
    fn a_file_that_is_not_an_export_is_refused() {
        assert!(parse("gamma = default\n").is_err());
        assert!(parse("[leila-settings]\nversion = 0\n").is_err());
        assert!(parse("[leila-settings]\nversion = 2\n").is_err());
        assert!(parse("[leila-settings]\nformat = something-else\nversion = 1\n").is_err());
        assert!(parse("[leila-settings]\nversion = x\n").is_err());
        assert!(parse("\u{feff}[LEILA-SETTINGS]\nVersion = 1\n").is_ok());
        assert!(parse("[leila-settings]\nversion = 1 ; ours\n").is_ok());
    }

    #[test]
    fn an_import_changes_options_through_the_menus_own_save() {
        let dir = std::env::temp_dir().join(format!("leila-share-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("settings.ini");
        let mut s = State {
            path: path.clone(),
            file: super::super::file::File::parse(&super::super::file::default_text()),
            opts: SETTINGS
                .iter()
                .map(|def| super::super::Opt { def, wanted: None, running: None, queued: None, kept: false, title: None, env: None, host: None })
                .collect(),
            menu: Default::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let gamma = SETTINGS.iter().position(|d| d.key == "gamma").unwrap();
        let choice = SETTINGS[gamma].choices[0].text;
        let text = format!(
            "[leila-settings]\nversion = 1\n[settings]\ngamma = {choice}\nbogus = 1\nresolution = D:\\x\n[menu]\nsee = 50\n"
        );
        let outcome = apply(&mut s, plan(&parse(&text).unwrap()));
        let saved = std::fs::read_to_string(&path).unwrap_or_default();
        let menu_file = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((outcome.applied, outcome.skipped.len(), outcome.ignored), (2, 1, 1));
        assert_eq!(s.opts[gamma].wanted, Some(0));
        assert!(saved.contains(&format!("gamma = {choice}")), "{saved}");
        assert_eq!(menu_file, "see = 50\n");
    }

    #[test]
    fn a_key_written_twice_counts_once_and_the_last_line_wins() {
        let def = &SETTINGS[0];
        let first = def.choices[0].text;
        let adv = STARTS.iter().position(|d| d.key == "advisor").expect("advisor start option");
        let (v0, v1) = (STARTS[adv].values[0].0, STARTS[adv].values[1].0);
        let text = format!(
            "[leila-settings]\nversion = 1\n[settings]\n{k} = default\n{k} = {first}\n\
             [menu]\nsee = 10\nsee = 40\nadvisor = {v0}\nadvisor = {v1}\n\
             [controls]\nsensitivity = 1\nsensitivity = 2\nmove_up = Up\nmove_up = Down\n",
            k = def.key
        );
        let planned = plan(&parse(&text).unwrap());
        assert!(planned.skipped.is_empty() && planned.ignored.is_empty(), "{:?}", planned.skipped);
        assert_eq!(planned.settings.len(), 1);
        assert_eq!(planned.settings[0].1, Some(0), "the second line's choice");
        assert_eq!(planned.menu, [MenuSet::See(40)]);
        assert_eq!(planned.starts.len(), 1);
        assert_eq!(STARTS[planned.starts[0].0].values[planned.starts[0].1].0, v1);
        assert_eq!(planned.controls.sensitivity, Some(2.0));
        assert_eq!(planned.controls.binds, [("move_up", "Down".to_owned())]);
        assert_eq!(planned.count(), 1 + 1 + 1 + 2);
        let text = "[leila-settings]\nversion = 1\n[menu]\nsee = 40\nsee = banana\n";
        let later = plan(&parse(text).unwrap());
        assert!(later.menu.is_empty());
        assert_eq!(later.skipped.len(), 1);
    }

    #[test]
    fn panels_and_the_display_mode_do_not_ask_for_a_restart() {
        assert!(!start_needs_restart("display_mode"));
        assert!(!start_needs_restart("ds_trigger_strength"));
        assert!(!start_needs_restart("panel_shown"));
        assert!(!start_needs_restart("panel_anything"));
        assert!(!start_needs_restart("ds_lightbar"));
        assert!(!start_needs_restart("haptics_gain"));
        assert!(!start_needs_restart_with_haptics("ds_haptics", true));
        assert!(start_needs_restart_with_haptics("ds_haptics", false));
        assert!(start_needs_restart("advisor"));
    }

    #[test]
    fn keyboard_driving_and_the_auto_center_without_its_hook_ask_for_a_restart() {
        let none = ControlsImport::default();
        let drive = |on| ControlsImport { keyboard_driving: Some(on), ..Default::default() };
        let center = |m| ControlsImport { vehicle_auto_center: Some(m), ..Default::default() };
        assert!(!controls_need_restart(&none, false, AutoCenterMode::Auto, false));
        assert!(controls_need_restart(&drive(true), false, AutoCenterMode::Auto, true));
        assert!(controls_need_restart(&drive(false), true, AutoCenterMode::Auto, true));
        assert!(!controls_need_restart(&drive(true), true, AutoCenterMode::Auto, true), "as it runs");
        assert!(!controls_need_restart(&center(AutoCenterMode::Off), false, AutoCenterMode::Auto, true));
        assert!(controls_need_restart(&center(AutoCenterMode::Off), false, AutoCenterMode::Auto, false));
        assert!(!controls_need_restart(&center(AutoCenterMode::Auto), false, AutoCenterMode::Auto, false));
    }

    #[test]
    fn paths_are_made_absolute_and_clean() {
        assert_eq!(strip_verbatim(r"\\?\C:\Games\leila\settings.ini"), r"C:\Games\leila\settings.ini");
        assert_eq!(strip_verbatim(r"\\?\UNC\host\share\x.ini"), r"\\host\share\x.ini");
        assert_eq!(strip_verbatim(r"D:\plain.ini"), r"D:\plain.ini");
        let cwd = std::env::current_dir().unwrap();
        let bare = Path::new("settings.ini");
        assert_eq!(bare.parent(), Some(Path::new("")));
        assert_eq!(absolute_clean(bare.parent().unwrap()), absolute_clean(&cwd));
        let rel = absolute_clean(Path::new(r"sub\..\leila-settings-export.ini"));
        assert!(rel.is_absolute(), "{rel:?}");
        assert_eq!(rel, absolute_clean(&cwd).join("leila-settings-export.ini"));
        assert!(!rel.to_string_lossy().starts_with(r"\\?\"));
        #[cfg(windows)]
        {
            let slashes = absolute_clean(Path::new("C:/Games/leila/settings.ini"));
            assert_eq!(slashes, Path::new(r"C:\Games\leila\settings.ini"));
        }
    }

    #[test]
    fn a_long_path_keeps_its_end_in_the_note() {
        assert_eq!(shorten_tail("short", 10), "short");
        let s = shorten_tail(r"C:\Users\someone\AppData\Local\Game\leila-settings-export.ini", 30);
        assert_eq!(s.chars().count(), 30);
        assert!(s.starts_with("...") && s.ends_with("leila-settings-export.ini"), "{s}");
    }
}
