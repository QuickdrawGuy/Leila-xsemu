use super::{Catalog, KeyAction};
use crate::engine_ini::read_file;
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path};

pub type Bindings = BTreeMap<String, String>;
pub type Profiles = BTreeMap<String, Bindings>;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Edit {
    Keyboard {
        id: String,
        value: Option<String>,
    },
    Controller {
        family: String,
        device: Option<String>,
        raw: bool,
        bindings: BTreeMap<String, Option<String>>,
    },
    Reset,
}

fn family(s: &str) -> bool {
    matches!(s, "xbox" | "playstation" | "generic")
}

fn device(s: &str) -> bool {
    let valid = |id: &str| id.len() == 4 && id.bytes().all(|b| b.is_ascii_hexdigit()) && id != "0000";
    s.split_once(':').is_some_and(|(v, p)| valid(v) && valid(p))
}

fn content(line: &str) -> &str {
    line.split([';', '#']).next().unwrap().trim()
}

fn parse(text: &str, pad: bool) -> Profiles {
    let mut profiles = Profiles::new();
    let mut section = String::new();
    for line in text.lines().map(content) {
        if line.starts_with('[') && line.ends_with(']') {
            if pad {
                section = line[1..line.len() - 1].to_ascii_lowercase();
            }
        } else if let Some((id, value)) = line.split_once('=') {
            let value = value.trim();
            if !value.is_empty() {
                profiles.entry(section.clone()).or_default().insert(
                    id.trim().to_ascii_lowercase(),
                    if pad { value.to_ascii_lowercase() } else { value.into() },
                );
            }
        }
    }
    profiles
}

fn patch(text: &str, section: Option<&str>, edits: BTreeMap<String, Option<String>>) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = Vec::new();
    let mut inside = section.is_none();
    let mut at = None;
    for line in text.lines() {
        let body = content(line);
        if let Some(name) = body.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some(section) = section {
                inside = name.eq_ignore_ascii_case(section);
            }
        } else if inside
            && body
                .split_once('=')
                .is_some_and(|(k, _)| edits.contains_key(&k.trim().to_ascii_lowercase()))
        {
            if let Some(i) = line.find([';', '#']) {
                out.push(line[i..].to_string());
            }
            continue;
        }
        out.push(line.to_string());
        if inside {
            at = Some(out.len());
        }
    }
    let additions: Vec<_> = edits
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k} = {v}")))
        .collect();
    if !additions.is_empty() {
        if let Some(section) = section.filter(|_| at.is_none()) {
            if !out.is_empty() {
                out.push(String::new());
            }
            out.push(format!("[{section}]"));
        }
        let i = at.unwrap_or(out.len());
        out.splice(i..i, additions);
    }
    if out.is_empty() {
        String::new()
    } else {
        out.join(newline) + newline
    }
}

fn keys(list: &[String]) -> String {
    if list.is_empty() {
        "none".into()
    } else {
        list.join(", ")
    }
}

fn key_value<'a>(entries: &'a Bindings, action: &KeyAction) -> Option<&'a String> {
    let alias = action.aliases.iter().find_map(|k| entries.get(k));
    let canonical = entries.get(&action.id);
    if matches!(action.id.as_str(), "menu" | "view") || action.id.starts_with("flight_") {
        canonical.or(alias)
    } else {
        alias.or(canonical)
    }
}

pub(super) fn key_name(token: &str) -> Option<String> {
    static NAMES: std::sync::LazyLock<Bindings> = std::sync::LazyLock::new(|| {
        let table: BTreeMap<String, Vec<String>> = serde_json::from_str(include_str!("keys.json")).unwrap();
        let mut names = Bindings::new();
        for (vk, aliases) in table {
            let name = aliases[0].clone();
            for alias in aliases.into_iter().chain([vk]) {
                names.insert(alias, name.clone());
            }
        }
        names
    });
    let mut name = token.trim().to_ascii_uppercase();
    if let Some(hex) = name.strip_prefix("0X") {
        let code = u8::from_str_radix(hex, 16).ok()?;
        name = if code.is_ascii_uppercase() || code.is_ascii_digit() {
            (code as char).to_string()
        } else {
            format!("0x{code:02X}")
        };
    }
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(name);
    }
    NAMES
        .get(&name)
        .cloned()
        .or_else(|| name.starts_with("0x").then_some(name))
}

fn keyboard(text: &str, actions: &[KeyAction]) -> Bindings {
    let entries = parse(text, false).remove("").unwrap_or_default();
    let mut result = Bindings::new();
    for a in actions {
        let mut value = keys(&a.defaults.modern);
        if let Some(raw) = key_value(&entries, a) {
            let mut list: Vec<_> = raw.split(',').filter_map(key_name).collect();
            if raw.eq_ignore_ascii_case("unbound") || raw.eq_ignore_ascii_case("none") {
                value = "none".into();
            } else if !list.is_empty() {
                if matches!(
                    a.id.as_str(),
                    "aim_key" | "shoot_key" | "handbrake" | "right_stick_mouse"
                ) {
                    list.truncate(1);
                }
                value = keys(&list);
            }
        }
        result.insert(a.id.clone(), value);
    }
    let can_be_classic = !entries
        .get("profile")
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "modern" | "default" | "custom"));
    let classic = can_be_classic
        && (actions.iter().all(|a| key_value(&entries, a).is_none())
            || actions.iter().all(|a| {
                let addition = a.id.starts_with("flight_") || a.id.ends_with("_stick_drag");
                (addition && key_value(&entries, a).is_none())
                    || result[&a.id].eq_ignore_ascii_case(&keys(&a.defaults.classic))
            }));
    if classic {
        for a in actions {
            result.insert(a.id.clone(), keys(&a.defaults.classic));
        }
    }
    result
}

fn edit_keyboard(
    text: &str,
    actions: &[KeyAction],
    change: Option<(String, Option<String>)>,
) -> Result<String, String> {
    let mut bindings = keyboard(text, actions);
    let entries = parse(text, false).remove("").unwrap_or_default();
    let mut edited = None;
    if let Some((id, value)) = change {
        let action = actions.iter().find(|a| a.id == id).ok_or("Unknown keyboard action.")?;
        let value = value.unwrap_or_else(|| keys(&action.defaults.classic));
        let value = if value.eq_ignore_ascii_case("none") {
            "none".to_owned()
        } else {
            let list = value
                .split(',')
                .map(key_name)
                .collect::<Option<Vec<_>>>()
                .ok_or("Choose a valid keyboard or mouse input.")?;
            keys(&list)
        };
        bindings.insert(id.clone(), value);
        edited = Some(id);
    }
    let reset = edited.is_none()
        || actions
            .iter()
            .all(|a| bindings[&a.id].eq_ignore_ascii_case(&keys(&a.defaults.classic)));
    let mut edits = BTreeMap::new();
    edits.insert("profile".into(), (!reset).then(|| "custom".into()));
    for a in actions {
        let current = &bindings[&a.id];
        let differs = !current.eq_ignore_ascii_case(&keys(&a.defaults.modern));
        if reset || edited.as_ref() == Some(&a.id) || (differs && key_value(&entries, a).is_none()) {
            for alias in &a.aliases {
                edits.insert(alias.clone(), None);
            }
            edits.insert(a.id.clone(), (!reset && differs).then(|| current.clone()));
        }
    }
    Ok(patch(text, None, edits))
}

fn valid_source(term: &str, catalog: &Catalog) -> bool {
    let full = term.starts_with('~');
    let term = term.strip_prefix('~').unwrap_or(term);
    let invert = term.starts_with('!');
    let term = term.strip_prefix('!').unwrap_or(term);
    let term = term.strip_suffix(['+', '-']).unwrap_or(term);
    let axis = matches!(term, "lx" | "ly" | "rx" | "ry") || term.starts_with("raw_axis.");
    if !axis && (full || (invert && !matches!(term, "lt" | "rt"))) {
        return false;
    }
    if catalog.actions.pad_actions.iter().any(|a| a.id == term) {
        return true;
    }
    let mut parts = term.split('.');
    let kind = parts.next();
    let Some(index) = parts.next().and_then(|s| s.parse::<u8>().ok()) else {
        return false;
    };
    let valid = match kind {
        Some("raw_button" | "raw_axis") => true,
        Some("sdl_button") => index < 26,
        Some("raw_hat") => matches!(parts.next(), Some("up" | "right" | "down" | "left")),
        _ => false,
    };
    valid && parts.next().is_none()
}

fn valid_route(value: &str, c: &Catalog) -> bool {
    value == "none" || value.split(',').all(|t| valid_source(t.trim(), c))
}

fn controller_warning(c: &Catalog, text: &str) -> Option<String> {
    if text.len() > 256 * 1024 {
        return Some("Leila ignores controller-remaps.ini over 256 KiB.".into());
    }
    let mut section = String::new();
    let mut seen = std::collections::BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = content(line).to_ascii_lowercase();
        if line.is_empty() {
            continue;
        }
        let valid = if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name.to_string();
            family(name) || name.strip_prefix("device ").is_some_and(device)
        } else if let Some((id, value)) = line.split_once('=') {
            !section.is_empty()
                && c.actions.pad_actions.iter().any(|a| a.id == id.trim())
                && seen.insert((section.clone(), id.trim().to_owned()))
                && valid_route(value.trim(), c)
        } else {
            false
        };
        if !valid {
            return Some(format!("Check controller-remaps.ini at line {}. Leila ignores all controller mappings while this file is invalid.", i+1));
        }
    }
    None
}

fn write(path: &Path, before: &str, after: &str) -> Result<(), String> {
    if before == after {
        return Ok(());
    }
    let temp = path.with_extension("ini.part");
    fs::create_dir_all(path.parent().unwrap())
        .and_then(|_| fs::write(&temp, after))
        .and_then(|_| fs::rename(&temp, path))
        .map_err(|e| format!("Could not save {}. {e}", path.display()))
}

pub(super) fn shared_ok(c: &Catalog, keys: Option<&str>, pads: Option<&str>) -> bool {
    let known = |id: &String| {
        id == "profile" || id == super::AIM_SPEED || c.actions.keyboard_actions.iter().any(|a| a.id == *id || a.aliases.contains(id))
    };
    let small = |text: &str| text.len() <= 256 * 1024 && !text.contains('\0');
    (keys.is_some() || pads.is_some())
        && keys.is_none_or(|t| small(t) && parse(t, false).get("").is_some_and(|b| b.keys().any(known)))
        && pads.is_none_or(|t| small(t) && !parse(t, true).is_empty() && controller_warning(c, t).is_none())
}

pub(super) fn aim_speed(file: &Path) -> Option<String> {
    parse(&read_file(file).ok()?, false).get("")?.get(super::AIM_SPEED).cloned()
}

pub(super) fn set_aim_speed(file: &Path, value: &str) -> Result<(), String> {
    let speed = value.parse::<f32>().ok().filter(|v| (0.1..=2.0).contains(v)).ok_or("Choose a valid aiming speed.")?;
    let before = read_file(file)?;
    let line = (speed != 1.0).then(|| speed.to_string());
    write(file, &before, &patch(&before, None, BTreeMap::from([(super::AIM_SPEED.to_owned(), line)])))
}

pub(super) fn value(file: &Path, key: &str) -> Option<String> {
    parse(&read_file(file).ok()?, false).get("")?.get(key).cloned()
}

pub(super) fn set_value(file: &Path, key: &str, value: Option<&str>) -> Result<(), String> {
    let before = read_file(file)?;
    write(file, &before, &patch(&before, None, BTreeMap::from([(key.to_owned(), value.map(str::to_owned))])))
}

pub(super) fn files(c: &Catalog, edit: Option<Edit>) -> Result<(Bindings, Profiles, Option<String>), String> {
    let kb = read_file(&c.controls_file)?;
    let pad = read_file(&c.controller_file)?;
    let mut profiles = parse(&pad, true);
    let keys = &c.actions.keyboard_actions;
    let outputs = &c.actions.pad_actions;
    let mut next_kb = kb.clone();
    let mut next_pad = pad.clone();
    match edit {
        None => (),
        Some(Edit::Keyboard { id, value }) => {
            next_kb = edit_keyboard(&kb, keys, Some((id, value)))?;
        }
        Some(Edit::Controller {
            family: group,
            device: usb,
            raw,
            mut bindings,
        }) => {
            if !family(&group) || usb.as_deref().is_some_and(|s| !device(s)) {
                return Err("Invalid controller profile.".into());
            }
            let section = usb
                .as_ref()
                .map(|s| format!("device {s}"))
                .unwrap_or_else(|| group.clone());
            for (id, value) in &mut bindings {
                if !outputs.iter().any(|a| a.id == *id) {
                    return Err("Unknown controller output.".into());
                }
                let Some(v) = value else { continue };
                if v.len() > 512 || v.contains(['\r', '\n']) || !valid_route(v, c) {
                    return Err("Invalid controller source.".into());
                }
                let baseline = if raw && usb.is_some() { "none" } else { id.as_str() };
                let inherited = usb
                    .as_ref()
                    .and_then(|_| profiles.get(&group)?.get(id))
                    .map_or(baseline, String::as_str);
                if v == inherited {
                    *value = None;
                }
            }
            next_pad = patch(&pad, Some(&section), bindings);
        }
        Some(Edit::Reset) => {
            next_kb = edit_keyboard(&kb, keys, None)?;
            for section in profiles.keys() {
                if family(section) || section.strip_prefix("device ").is_some_and(device) {
                    let edits = outputs.iter().map(|a| (a.id.clone(), None)).collect();
                    next_pad = patch(&next_pad, Some(section), edits);
                }
            }
        }
    }
    if next_pad != pad {
        if next_pad.len() > 256 * 1024 {
            return Err("Controller mappings would exceed the engine's 256 KiB limit.".into());
        }
        write(&c.controller_file, &pad, &next_pad)?;
        profiles = parse(&next_pad, true);
    }
    write(&c.controls_file, &kb, &next_kb)?;
    Ok((keyboard(&next_kb, keys), profiles, controller_warning(c, &next_pad)))
}
