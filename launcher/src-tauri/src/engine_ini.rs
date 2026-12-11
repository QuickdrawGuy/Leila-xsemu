
use std::path::{Path, PathBuf};

const SHOWN: [(&str, &str, &[&str]); 2] = [("reflex", "picture", &["off", "on", "boost"]), ("first_person", "picture", &["off", "on"])];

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

fn value_in(text: &str, key: &str) -> Option<String> {
    text.lines().filter_map(entry).find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.to_ascii_lowercase())
}

fn with_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if let Some(i) = lines.iter().position(|l| entry(l).is_some_and(|(k, _)| k.eq_ignore_ascii_case(key))) {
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
    let text = path(data).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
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
    let mut text = std::fs::read_to_string(&file).unwrap_or_default();
    for (section, key, value) in values {
        text = with_value(&text, section, key, value);
    }
    let temp = file.with_extension("ini.part");
    std::fs::write(&temp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_replaces_its_line_and_keeps_the_comment() {
        let text = "[picture]\r\nreflex = on ; low latency\r\nfirst_person = off\r\n";
        assert_eq!(with_value(text, "picture", "reflex", "boost"), "[picture]\r\nreflex = boost ; low latency\r\nfirst_person = off\r\n");
        assert_eq!(value_in(text, "reflex").as_deref(), Some("on"));
    }

    #[test]
    fn a_missing_value_goes_into_its_section_or_a_new_one() {
        let text = "[picture]\nlanguage = en\n\n[untested]\ncvv = off\n";
        assert_eq!(with_value(text, "picture", "first_person", "on"), "[picture]\nlanguage = en\nfirst_person = on\n\n[untested]\ncvv = off\n");
        assert_eq!(with_value("", "picture", "reflex", "off"), "[picture]\nreflex = off\n");
    }
}
