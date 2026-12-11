use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const FORMAT: &str = "leila-settings";
const VERSION: u32 = 1;
const SETTINGS_MAX: u64 = 1 << 20;
const PENDING: &str = "leila-settings-pending.ini";
const SAVES_MAX: u64 = 512 << 20;
const SAVES_FILES_MAX: usize = 20_000;
const SAVE_MARK: &str = "leila-saves.txt";
const KEEP_BACKUPS: usize = 10;
const EXCLUDED: &[&str] = &["stream_budget", "card_budget", "pipeline_cache_dir", "dstorage_cache_dir", "cache_dir", "data_dir"];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub count: usize,
    pub skipped: usize,
    pub backup: Option<String>,
    pub file: String,
}

fn excluded(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    EXCLUDED.contains(&k.as_str())
        || k.ends_with("_dir")
        || k.ends_with("_id")
        || ["path", "folder", "dll", "device", "guid", "serial"].iter().any(|w| k.contains(w))
}

fn looks_like_path(value: &str) -> bool {
    value.contains(":\\") || value.contains(":/") || value.starts_with("\\\\") || value.starts_with('/') || value.contains('\\')
}

fn title_dirs(data: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(data) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.len() == 8 && n != "00000000" && n.chars().all(|c| c.is_ascii_hexdigit()))
        })
        .collect();
    dirs.sort();
    dirs
}

pub fn title_dir(data: &Path) -> Result<PathBuf, String> {
    let dirs = title_dirs(data);
    dirs.iter()
        .find(|d| d.join("settings.ini").is_file() || d.join("saves").is_dir())
        .or(dirs.first())
        .cloned()
        .ok_or_else(|| "Play the game once first, so it has settings and saves to share".to_string())
}

fn stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = secs / 86_400;
    let (y, m, d) = civil(days as i64);
    let rest = secs % 86_400;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rest / 3600, rest / 60 % 60, rest % 60)
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn prune(dir: &Path, prefix: &str) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(prefix)))
        .collect();
    names.sort();
    while names.len() > KEEP_BACKUPS {
        let old = names.remove(0);
        let _ = if old.is_dir() { std::fs::remove_dir_all(&old) } else { std::fs::remove_file(&old) };
    }
}

fn ini_lines(text: &str) -> Vec<(String, String, String)> {
    let mut section = String::new();
    let mut out = Vec::new();
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let t = raw.split([';', '#']).next().unwrap_or("").trim();
        if t.is_empty() {
            continue;
        }
        if let Some(name) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            out.push((section.clone(), k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    out
}

pub fn export_settings(data: &Path, to: &Path) -> Result<Outcome, String> {
    let title = title_dir(data)?;
    let text = std::fs::read_to_string(title.join("settings.ini")).map_err(|_| "No settings saved yet: change something in the F1 menu first".to_string())?;
    let mut out = String::from(
        "; Leila settings export. Import it in the launcher or with F1 > Import settings.\n\
         ; Never in it: folders, paths, DLLs, device names, memory budgets.\n\n",
    );
    out.push_str(&format!("[{FORMAT}]\nformat = {FORMAT}\nversion = {VERSION}\n\n[settings]\n"));
    let mut count = 0;
    let mut skipped = 0;
    for (section, key, value) in ini_lines(&text) {
        if !matches!(section.as_str(), "picture" | "untested" | "settings") {
            continue;
        }
        if excluded(&key) || looks_like_path(&value) {
            skipped += 1;
            continue;
        }
        out.push_str(&format!("{key} = {value}\n"));
        count += 1;
    }
    if count == 0 {
        return Err("The settings file has no options to share".into());
    }
    std::fs::write(to, out).map_err(|e| e.to_string())?;
    Ok(Outcome { count, skipped, backup: None, file: to.to_string_lossy().into_owned() })
}

fn check_settings(text: &str) -> Result<(usize, usize), String> {
    let lines = ini_lines(text);
    let header = |key: &str| lines.iter().rev().find(|(s, k, _)| s == FORMAT && k == key).map(|(_, _, v)| v.as_str());
    let version = header("version")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|_| header("format").is_none_or(|f| f.eq_ignore_ascii_case(FORMAT)))
        .ok_or("This is not a Leila settings file")?;
    if version == 0 || version > VERSION {
        return Err(format!("This settings file is from a newer Leila (version {version})"));
    }
    let mut count = 0;
    let mut skipped = 0;
    for (section, key, value) in &lines {
        if !matches!(section.as_str(), "settings" | "menu" | "controls") {
            continue;
        }
        if excluded(key) || looks_like_path(value) || key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            skipped += 1;
        } else {
            count += 1;
        }
    }
    if count == 0 {
        return Err("The file has no settings in it".into());
    }
    Ok((count, skipped))
}

pub fn import_settings(data: &Path, from: &Path) -> Result<Outcome, String> {
    let meta = std::fs::metadata(from).map_err(|e| e.to_string())?;
    if meta.len() > SETTINGS_MAX {
        return Err("The file is too large to be a settings file".into());
    }
    let bytes = std::fs::read(from).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "This is not a Leila settings file".to_string())?;
    let (count, skipped) = check_settings(&text)?;
    let title = title_dir(data).or_else(|_| {
        let d = data.join("7952987A");
        std::fs::create_dir_all(&d).map(|_| d).map_err(|e| e.to_string())
    })?;
    let backups = title.join("backups");
    let mut backup = None;
    let present: Vec<&str> = ["settings.ini", "controls.ini", "menu_style.ini"].into_iter().filter(|f| title.join(f).is_file()).collect();
    if !present.is_empty() {
        let dir = backups.join(format!("settings-{}", stamp()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        for f in present {
            std::fs::copy(title.join(f), dir.join(f)).map_err(|e| e.to_string())?;
        }
        prune(&backups, "settings-");
        backup = Some(dir.to_string_lossy().into_owned());
    }
    let pending = title.join(PENDING);
    let temp = title.join(format!("{PENDING}.part"));
    std::fs::write(&temp, &text).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &pending).map_err(|e| e.to_string())?;
    Ok(Outcome { count, skipped, backup, file: pending.to_string_lossy().into_owned() })
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| hex(p, n))
}

fn container(s: &str) -> bool {
    s.split_once('~').is_some_and(|(name, id)| {
        !name.is_empty() && name.len() <= 256 && hex(id, 16) && name.chars().all(|c| c.is_ascii_graphic() && !"\\/:*?\"<>|".contains(c))
    })
}

fn version(s: &str) -> bool {
    s.strip_prefix('v').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn blob(s: &str) -> bool {
    s == "manifest" || (!s.is_empty() && s.len() <= 10 && s.chars().all(|c| c.is_ascii_digit()))
}

fn save_path_ok(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [user] => hex(user, 16),
        [user, scid] => hex(user, 16) && uuid(scid),
        [user, scid, c] => hex(user, 16) && uuid(scid) && container(c),
        [user, scid, c, v] => hex(user, 16) && uuid(scid) && container(c) && version(v),
        [user, scid, c, v, b] => hex(user, 16) && uuid(scid) && container(c) && version(v) && blob(b),
        _ => false,
    }
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        if p.is_dir() {
            out.push((format!("{rel}/"), p.clone()));
            walk(&p, base, out)?;
        } else {
            out.push((rel, p));
        }
    }
    Ok(())
}

fn zip_saves(saves: &Path, to: &Path) -> Result<usize, String> {
    let mut entries = Vec::new();
    walk(saves, saves, &mut entries).map_err(|e| e.to_string())?;
    let file = std::fs::File::create(to).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(SAVE_MARK, opts).map_err(|e| e.to_string())?;
    zip.write_all(b"leila-saves 1\n").map_err(|e| e.to_string())?;
    let mut files = 0;
    for (rel, path) in entries {
        if let Some(dir) = rel.strip_suffix('/') {
            zip.add_directory(dir, opts).map_err(|e| e.to_string())?;
        } else {
            zip.start_file(&rel, opts).map_err(|e| e.to_string())?;
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            zip.write_all(&bytes).map_err(|e| e.to_string())?;
            files += 1;
        }
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok(files)
}

pub fn export_saves(data: &Path, to: &Path) -> Result<Outcome, String> {
    let saves = title_dir(data)?.join("saves");
    if !saves.is_dir() {
        return Err("No saves yet: play the game once first".into());
    }
    let count = zip_saves(&saves, to)?;
    if count == 0 {
        let _ = std::fs::remove_file(to);
        return Err("No saves yet: play the game once first".into());
    }
    Ok(Outcome { count, skipped: 0, backup: None, file: to.to_string_lossy().into_owned() })
}

fn read_saves(from: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let file = std::fs::File::open(from).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "This is not a Leila saves file".to_string())?;
    if zip.len() > SAVES_FILES_MAX {
        return Err("The saves file has too many entries".into());
    }
    let mut marked = false;
    let mut total = 0u64;
    let mut out = Vec::new();
    let mut versions = std::collections::BTreeMap::<String, bool>::new();
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = f.enclosed_name().ok_or("The saves file has an unsafe path in it")?.to_string_lossy().replace('\\', "/");
        if name == SAVE_MARK {
            let mut s = String::new();
            f.take(64).read_to_string(&mut s).map_err(|e| e.to_string())?;
            marked = s.trim() == "leila-saves 1";
            continue;
        }
        let rel = name.trim_end_matches('/');
        if !save_path_ok(rel) {
            return Err(format!("The saves file has something that is not a save in it: {rel}"));
        }
        if f.is_dir() {
            continue;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.len() != 5 {
            return Err(format!("The saves file has a stray file: {rel}"));
        }
        let key = parts[..4].join("/");
        let entry = versions.entry(key).or_insert(false);
        *entry |= parts[4] == "manifest";
        total += f.size();
        if total > SAVES_MAX {
            return Err("The saves file is too large".into());
        }
        let mut bytes = Vec::with_capacity(f.size() as usize);
        f.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        out.push((rel.to_string(), bytes));
    }
    if !marked {
        return Err("This is not a Leila saves file".into());
    }
    if out.is_empty() {
        return Err("The saves file is empty".into());
    }
    if let Some((v, _)) = versions.iter().find(|(_, has)| !**has) {
        return Err(format!("A save in the file is incomplete (no manifest): {v}"));
    }
    Ok(out)
}

pub fn import_saves(data: &Path, from: &Path) -> Result<Outcome, String> {
    let files = read_saves(from)?;
    let title = title_dir(data).or_else(|_| {
        let d = data.join("7952987A");
        std::fs::create_dir_all(&d).map(|_| d).map_err(|e| e.to_string())
    })?;
    let saves = title.join("saves");
    let backups = title.join("backups");
    std::fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
    let mut backup = None;
    if saves.is_dir() {
        let zip = backups.join(format!("saves-{}.zip", stamp()));
        zip_saves(&saves, &zip)?;
        prune(&backups, "saves-");
        backup = Some(zip.to_string_lossy().into_owned());
    }
    let incoming = title.join("saves.incoming");
    if incoming.exists() {
        std::fs::remove_dir_all(&incoming).map_err(|e| e.to_string())?;
    }
    for (rel, bytes) in &files {
        let p = incoming.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
    }
    let old = title.join("saves.old");
    if old.exists() {
        std::fs::remove_dir_all(&old).map_err(|e| e.to_string())?;
    }
    if saves.exists() {
        std::fs::rename(&saves, &old).map_err(|e| e.to_string())?;
    }
    if let Err(e) = std::fs::rename(&incoming, &saves) {
        if old.exists() {
            let _ = std::fs::rename(&old, &saves);
        }
        return Err(e.to_string());
    }
    if old.exists() {
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(Outcome { count: files.len(), skipped: 0, backup, file: saves.to_string_lossy().into_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("leila-share-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn save_paths_are_checked() {
        let base = "0009000000000001/00000000-0000-0000-0000-00007952987a/Player~333dc56ddffd8ea0/v88";
        assert!(save_path_ok(&format!("{base}/0")));
        assert!(save_path_ok(&format!("{base}/manifest")));
        assert!(!save_path_ok(&format!("{base}/x.exe")));
        assert!(!save_path_ok("evil.dll"));
        assert!(!save_path_ok(&format!("{base}/0/extra")));
        assert!(!save_path_ok("0009000000000001/not-a-uuid"));
    }

    #[test]
    fn settings_round_trip_through_a_pending_import() {
        let data = temp("settings");
        let title = data.join("7952987A");
        std::fs::create_dir_all(&title).unwrap();
        std::fs::write(
            title.join("settings.ini"),
            "; c\n[picture]\nupscaler = dlss\nframe_rate = 60\npipeline_cache_dir = D:\\x\n[untested]\nlod_scale = 1.5\n",
        )
        .unwrap();
        let file = data.join("share.ini");
        let out = export_settings(&data, &file).unwrap();
        assert_eq!(out.count, 3);
        assert_eq!(out.skipped, 1);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("[leila-settings]") && text.contains("upscaler = dlss") && !text.contains("pipeline_cache_dir"));
        let back = import_settings(&data, &file).unwrap();
        assert_eq!(back.count, 3);
        assert!(back.backup.is_some());
        assert_eq!(std::fs::read_to_string(title.join(PENDING)).unwrap(), text);
        std::fs::write(&file, "[picture]\nupscaler = dlss\n").unwrap();
        assert!(import_settings(&data, &file).is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn saves_round_trip_with_a_backup() {
        let data = temp("saves");
        let v = data.join("7952987A/saves/0009000000000001/00000000-0000-0000-0000-00007952987a/Player~333dc56ddffd8ea0/v88");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join("0"), b"one").unwrap();
        std::fs::write(v.join("manifest"), b"m").unwrap();
        let file = data.join("s.zip");
        assert_eq!(export_saves(&data, &file).unwrap().count, 2);
        std::fs::write(v.join("0"), b"changed").unwrap();
        let out = import_saves(&data, &file).unwrap();
        assert_eq!(out.count, 2);
        assert!(out.backup.as_deref().is_some_and(|b| Path::new(b).is_file()));
        assert_eq!(std::fs::read(v.join("0")).unwrap(), b"one");
        let bad = data.join("bad.zip");
        {
            let mut z = zip::ZipWriter::new(std::fs::File::create(&bad).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            z.start_file(SAVE_MARK, o).unwrap();
            z.write_all(b"leila-saves 1\n").unwrap();
            z.start_file("../../evil.dll", o).unwrap();
            z.write_all(b"x").unwrap();
            z.finish().unwrap();
        }
        assert!(import_saves(&data, &bad).is_err());
        assert_eq!(std::fs::read(v.join("0")).unwrap(), b"one");
        let _ = std::fs::remove_dir_all(&data);
    }
}
