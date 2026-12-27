use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const SWITCH: &[&str] = &["off", "on"];
const LANGUAGES: &[&str] = &[
    "default", "en-us", "de-de", "fr-fr", "es-es", "es-mx", "it-it", "pt-br", "pl-pl", "ru-ru", "ja-jp", "ko-kr", "zh-cn", "zh-tw",
];
const SHOWN: [(&str, &str, &[&str]); 6] = [
    ("reflex", "picture", &["off", "on", "boost"]),
    ("first_person", "picture", SWITCH),
    ("antilag2", "picture", SWITCH),
    ("turn_fix", "picture", SWITCH),
    ("no_letterbox", "picture", SWITCH),
    ("game_language", "picture", LANGUAGES),
];

fn shown(key: &str) -> Option<(&'static str, &'static [&'static str])> {
    SHOWN.iter().find(|(k, _, _)| *k == key).map(|&(_, section, values)| (section, values))
}

fn path(data: &Path) -> Option<PathBuf> {
    crate::share::title_dir(data).ok().map(|d| d.join("settings.ini"))
}

fn entry(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with([';', '#', '[']) {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    let value = value.split([';', '#']).next().unwrap_or("").trim();
    Some((key.trim(), value))
}

pub fn read(data: &Path) -> Result<String, String> {
    let Some(file) = path(data) else { return Ok(String::new()) };
    read_file(&file)
}

pub(crate) fn read_file(file: &Path) -> Result<String, String> {
    let bytes = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.to_string()),
    };
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let decode = if bytes[0] == 0xff { u16::from_le_bytes } else { u16::from_be_bytes };
        let units: Vec<_> = bytes[2..].chunks_exact(2).map(|p| decode([p[0], p[1]])).collect();
        return Ok(String::from_utf16_lossy(&units));
    }
    Ok(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_owned())
}

pub fn value_in(text: &str, key: &str) -> Option<String> {
    text.lines().filter_map(entry).find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.to_ascii_lowercase())
}

pub fn left_by_launcher(data: &Path, key: &str) -> Option<String> {
    value_in(&std::fs::read_to_string(path(data)?.with_extension("ini.leila")).ok()?, key)
}

pub fn changed_by_player(data: &Path, key: &str) -> Option<String> {
    let file = path(data)?;
    let written = std::fs::read_to_string(file.with_extension("ini.leila")).ok()?;
    let now = value_in(&read_file(&file).ok()?, key)?;
    (value_in(&written, key)? != now).then_some(now)
}

fn with_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if key == "stream_budget" && value == "0" {
        lines.retain(|l| !entry(l).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key)));
    } else if let Some(i) = lines.iter().position(|l| entry(l).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key))) {
        let comment = lines[i].find([';', '#']).map(|at| format!(" {}", &lines[i][at..])).unwrap_or_default();
        lines[i] = format!("{key} = {value}{comment}");
    } else {
        let header = format!("[{section}]");
        match lines.iter().position(|l| l.trim().eq_ignore_ascii_case(&header)) {
            Some(at) => {
                let end = lines[at + 1..].iter().position(|l| l.trim().starts_with('[')).map_or(lines.len(), |n| at + 1 + n);
                let end = (at + 1..end).rev().find(|&i| !lines[i].trim().is_empty()).map_or(at + 1, |i| i + 1);
                lines.insert(end, format!("{key} = {value}"));
            }
            None => {
                if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(header);
                lines.push(format!("{key} = {value}"));
            }
        }
    }
    let mut out = lines.join(newline);
    out.push_str(newline);
    out
}

pub fn get(data: &Path) -> Vec<(String, Option<String>)> {
    let text = read(data).unwrap_or_default();
    SHOWN.iter().map(|(k, _, _)| (k.to_string(), value_in(&text, k))).collect()
}

pub fn set(data: &Path, key: &str, value: &str) -> Result<(), String> {
    let (section, values) = shown(key).ok_or("not an option the launcher sets")?;
    if !values.contains(&value) {
        return Err(format!("{value} is not a value of {key}"));
    }
    write(data, &[(section, key, value.to_owned())])
}

pub fn write(data: &Path, values: &[(&str, &str, String)]) -> Result<(), String> {
    let file = match path(data) {
        Some(p) => p,
        None => {
            let d = data.join("7952987A");
            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            d.join("settings.ini")
        }
    };
    let before = read_file(&file)?;
    let mut text = before.clone();
    for (section, key, value) in values {
        text = with_value(&text, section, key, value);
    }
    let ours = file.with_extension("ini.leila");
    let known = std::fs::read_to_string(&ours).ok();
    let left = |now: &str| known.as_deref().map_or_else(|| now.to_owned(), |k| with_values_left(now, k, values));
    let same = known.as_deref() == Some(left(&before).as_str());
    if text == before && (same || known.is_none()) {
        return Ok(());
    }
    if !before.is_empty() && !same {
        std::fs::write(file.with_extension("ini.backup"), &before).map_err(|e| e.to_string())?;
    }
    if text == before {
        let _ = std::fs::write(&ours, left(&before));
        return Ok(());
    }
    let temp = file.with_extension("ini.part");
    std::fs::write(&temp, &text).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &file).map_err(|e| e.to_string())?;
    let _ = std::fs::write(&ours, left(&text));
    Ok(())
}

fn with_values_left(now: &str, known: &str, written: &[(&str, &str, String)]) -> String {
    let left = |line: &str| {
        let (key, value) = entry(line)?;
        let old = value_in(known, key)?;
        let kept = !old.eq_ignore_ascii_case(value) && !written.iter().any(|(_, k, _)| k.eq_ignore_ascii_case(key));
        kept.then(|| format!("{key} = {old}{}", if line.ends_with('\r') { "\r" } else { "" }))
    };
    now.split('\n').map(|line| left(line).unwrap_or_else(|| line.to_owned())).collect::<Vec<_>>().join("\n")
}

pub fn more_levels(data: &Path) -> BTreeSet<String> {
    let Some(file) = path(data) else { return BTreeSet::new() };
    std::fs::read_to_string(file.with_extension("ini.levels")).unwrap_or_default().lines().map(str::to_owned).collect()
}

pub fn keep_more_levels(data: &Path, keys: &BTreeSet<&str>) -> Result<(), String> {
    if more_levels(data).iter().map(String::as_str).eq(keys.iter().copied()) {
        return Ok(());
    }
    let file = path(data).unwrap_or_else(|| data.join("7952987A").join("settings.ini")).with_extension("ini.levels");
    if keys.is_empty() {
        return std::fs::remove_file(file).map_err(|e| e.to_string());
    }
    std::fs::create_dir_all(file.parent().unwrap_or(data)).map_err(|e| e.to_string())?;
    let lines: Vec<&str> = keys.iter().copied().collect();
    std::fs::write(file, lines.join("\n")).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_made_settings_are_copied_before_a_change() {
        let data = std::env::temp_dir().join(format!("leila-ini-backup-{}", std::process::id()));
        let dir = data.join("7952987A");
        std::fs::create_dir_all(&dir).unwrap();
        let hand = "[picture]\nreflex = on\nresolution = 3440x1440\n";
        std::fs::write(dir.join("settings.ini"), hand).unwrap();
        set(&data, "reflex", "boost").unwrap();
        let backup = || std::fs::read_to_string(dir.join("settings.ini.backup")).unwrap();
        assert_eq!(backup(), hand);
        set(&data, "reflex", "off").unwrap();
        assert_eq!(backup(), hand);
        assert!(std::fs::read_to_string(dir.join("settings.ini")).unwrap().contains("reflex = off"));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_choice_made_in_the_game_shows_in_the_launcher_and_the_other_way() {
        let data = std::env::temp_dir().join(format!("leila-ini-shared-{}", std::process::id()));
        let dir = data.join("7952987A");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.ini"), "[picture]\r\ngame_language = pt-BR\r\nturn_fix = on\r\nno_letterbox = default\r\n").unwrap();
        let now = |key: &str| get(&data).into_iter().find(|(k, _)| k == key).unwrap().1;
        assert_eq!(now("game_language").as_deref(), Some("pt-br"));
        assert_eq!(now("turn_fix").as_deref(), Some("on"));
        assert_eq!(now("no_letterbox").as_deref(), Some("default"));
        assert_eq!(now("antilag2"), None);
        for (key, value) in [("game_language", "default"), ("turn_fix", "off"), ("no_letterbox", "on"), ("antilag2", "on")] {
            set(&data, key, value).unwrap();
            assert_eq!(now(key).as_deref(), Some(value));
        }
        assert!(set(&data, "game_language", "xx-xx").is_err());
        assert!(set(&data, "turn_fix", "auto").is_err());
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_setting_changed_in_the_game_can_be_changed_back_there() {
        let data = std::env::temp_dir().join(format!("leila-ini-back-{}", std::process::id()));
        let dir = data.join("7952987A");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.ini");
        let gamma = |v: &str| write(&data, &[("picture", "gamma", v.to_owned())]).unwrap();
        let in_game = |from: &str, to: &str| {
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, text.replace(&format!("gamma = {from}"), &format!("gamma = {to}"))).unwrap();
        };
        gamma("15");
        assert_eq!(changed_by_player(&data, "gamma"), None);
        in_game("15", "20");
        assert_eq!(changed_by_player(&data, "gamma").as_deref(), Some("20"));
        gamma("20");
        assert_eq!(changed_by_player(&data, "gamma"), None);
        assert!(std::fs::read_to_string(dir.join("settings.ini.backup")).unwrap().contains("gamma = 20"));
        in_game("20", "15");
        assert_eq!(changed_by_player(&data, "gamma").as_deref(), Some("15"));
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_value_replaces_its_line_and_keeps_the_comment() {
        let text = "[picture]\r\nreflex = on ; low latency\r\nfirst_person = off\r\n";
        assert_eq!(with_value(text, "picture", "reflex", "boost"), "[picture]\r\nreflex = boost ; low latency\r\nfirst_person = off\r\n");
        assert_eq!(value_in(text, "reflex").as_deref(), Some("on"));
    }

    #[test]
    fn a_change_made_in_the_game_is_still_seen_after_another_value_is_written() {
        let data = std::env::temp_dir().join(format!("leila-ini-left-{}", std::process::id()));
        let dir = data.join("7952987A");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.ini");
        write(&data, &[("picture", "reflex", "on".into()), ("untested", "texture_level_bias", "default".into())]).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("texture_level_bias = default", "texture_level_bias = -1")).unwrap();
        for value in ["boost", "off", "off"] {
            set(&data, "reflex", value).unwrap();
            assert_eq!(changed_by_player(&data, "texture_level_bias").as_deref(), Some("-1"));
            assert_eq!(left_by_launcher(&data, "texture_level_bias").as_deref(), Some("default"));
            assert_eq!(changed_by_player(&data, "reflex"), None);
        }
        write(&data, &[("untested", "texture_level_bias", "-1".into())]).unwrap();
        assert_eq!(changed_by_player(&data, "texture_level_bias"), None);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn automatic_streaming_clears_only_the_saved_override() {
        let ini = "[layer]\r\nstream_budget = 2048\r\ncard_budget = 6000\r\n";
        assert_eq!(with_value(ini, "layer", "stream_budget", "0"), "[layer]\r\ncard_budget = 6000\r\n");
    }

    #[test]
    fn a_missing_value_goes_into_its_section_or_a_new_one() {
        let text = "[picture]\nlanguage = en\n\n[untested]\ncvv = off\n";
        assert_eq!(with_value(text, "picture", "first_person", "on"), "[picture]\nlanguage = en\nfirst_person = on\n\n[untested]\ncvv = off\n");
        assert_eq!(with_value("", "picture", "reflex", "off"), "[picture]\nreflex = off\n");
    }
}
