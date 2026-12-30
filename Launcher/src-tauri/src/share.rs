use serde::Serialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::config::Options;

#[derive(serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    format: String,
    version: u32,
    options: Options,
}

pub fn launcher_profile(path: &Path, import: bool, current: Options) -> Result<Options, String> {
    let format = "leila-launcher";
    if import {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        if file.metadata().map_err(|e| e.to_string())?.len() > SETTINGS_MAX {
            return Err("This profile is too large.".into());
        }
        let profile: Profile = serde_json::from_reader(file.take(SETTINGS_MAX))
            .map_err(|_| "Select a launcher profile exported as JSON.")?;
        if profile.version != 1 || profile.format != format {
            return Err("Unknown launcher profile version.".into());
        }
        profile.options.validate()?;
        return Ok(keep_own(profile.options, &current));
    }
    let profile = Profile { format: format.into(), version: 1, options: current };
    let bytes = serde_json::to_vec_pretty(&profile).map_err(|e| e.to_string())?;
    std::fs::write(path, bytes).map_err(|e| e.to_string())?;
    Ok(profile.options)
}

const OWN_EXTRAS: &[&str] = &["seasons", "changing-weather", "memory-back", "memory-ease", "whole-world"];

fn keep_own(mut theirs: Options, mine: &Options) -> Options {
    theirs.graphics.extras.retain(|id| !OWN_EXTRAS.contains(&id.as_str()));
    theirs.graphics.extras.extend(mine.graphics.extras.iter().filter(|id| OWN_EXTRAS.contains(&id.as_str())).cloned());
    for switch in ["LEILA_MESH_LEAN", "LEILA_CARD_WINDOW", "LEILA_HEAP_DIRECT", "LEILA_CARD_ROOM"] {
        theirs.fixes.remove(switch);
        theirs.fixes.extend(mine.fixes.get(switch).map(|on| (switch.to_string(), *on)));
    }
    theirs.stream_budget_mb = mine.stream_budget_mb;
    theirs.kept_mips_mb = mine.kept_mips_mb;
    theirs.hdr = mine.hdr;
    theirs.paper_white = mine.paper_white;
    theirs.resolution = mine.resolution.clone();
    theirs.upscaler = mine.upscaler.clone();
    theirs
}

const FORMAT: &str = "leila-settings";
const VERSION: u32 = 1;
const SETTINGS_MAX: u64 = 1 << 20;
const PENDING: &str = "leila-settings-pending.ini";
pub(crate) const SAVES_MAX: u64 = 512 << 20;
pub(crate) const SAVES_FILES_MAX: usize = 20_000;
const SAVE_MARK: &str = "leila-saves.txt";
const KEEP_BACKUPS: usize = 30;
const LAST_BACKUP: &str = "saves-last.txt";
const EXCLUDED: &[&str] = &["graphics_card", "cores_fit", "light_shapes", "straight_to_card", "weather", "memory_back", "memory_ease", "whole_world", "kept_textures", "card_uploads", "upload_order", "card_pack", "pc_memory", "reset_clean", "save_beside", "texture_scale", "shadow_detail", "card_pace", "menu_rate", "volume", "mute_background", "sound_device", "warp_smooth", "fg_wake", "storage_held", "lists_ahead", "late_unmap", "volume_alias", "card_tables", "async_compute", "fg_own_queue", "native_draws", "compare", "hdr", "hdr_brightness", "display_mode", "fg_backend", "resolution", "upscaler", "stream_budget", "card_budget", "pipeline_cache_dir", "dstorage_cache_dir", "cache_dir", "data_dir"];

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

fn never_sent(key: &str, value: &str) -> bool {
    matches!(key, "upscaler_mode" | "upscaler_sharpening" | "reflex" | "frame_rate" | "texture_detail" | "frame_generation" | "frame_generator") && value.eq_ignore_ascii_case("default")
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

pub fn saves_dir(data: &Path) -> PathBuf {
    title_dir(data).unwrap_or_else(|_| data.join("7952987A")).join("saves")
}

pub fn has_saves(data: &Path) -> bool {
    std::fs::read_dir(saves_dir(data)).is_ok_and(|mut entries| entries.next().is_some())
}

pub fn backup_saves(data: &Path) -> Result<Outcome, String> {
    let dir = title_dir(data)?.join("backups");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let print = save_files(&saves_dir(data)).and_then(|(files, _)| fingerprint(&files));
    let name = format!("saves-{}.zip", stamp());
    let out = export_saves(data, &dir.join(&name))?;
    prune(&dir, "saves-");
    if let Ok(print) = print {
        let _ = std::fs::write(dir.join(LAST_BACKUP), format!("{print}\n{name}\n"));
    }
    Ok(out)
}

pub fn auto_backup(data: &Path) -> Result<Option<Outcome>, String> {
    let saves = saves_dir(data);
    if !saves.is_dir() {
        return Ok(None);
    }
    let (files, skipped) = save_files(&saves)?;
    if !holds_files(&files) {
        return if skipped == 0 { Ok(None) } else { Err("No complete save was found to back up.".into()) };
    }
    let print = fingerprint(&files)?;
    let dir = title_dir(data)?.join("backups");
    let last = std::fs::read_to_string(dir.join(LAST_BACKUP)).unwrap_or_default();
    let mut lines = last.lines();
    if lines.next() == Some(print.as_str()) && lines.next().is_some_and(|name| !name.contains(['/', '\\']) && dir.join(name).is_file()) {
        return Ok(None);
    }
    backup_saves(data).map(Some)
}

fn fingerprint(entries: &[(String, PathBuf)]) -> Result<String, String> {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for (rel, path) in entries {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default().as_nanos();
        for b in rel.bytes().chain(meta.len().to_le_bytes()).chain(time.to_le_bytes()) {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    Ok(format!("{hash:016x}"))
}

pub(crate) fn stamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs();
    let days = secs / 86_400;
    let (y, m, d) = civil(days as i64);
    let rest = secs % 86_400;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}-{:09}", rest / 3600, rest / 60 % 60, rest % 60, now.subsec_nanos())
}

pub(crate) fn civil(z: i64) -> (i64, u32, u32) {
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

fn days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((i64::from(m) + 9) % 12) + 2) / 5 + i64::from(d) - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub(crate) fn zip_time(secs: u64) -> zip::DateTime {
    let (y, m, d) = civil((secs / 86_400) as i64);
    let rest = secs % 86_400;
    zip::DateTime::from_date_and_time(y.clamp(1980, 2107) as u16, m as u8, d as u8, (rest / 3600) as u8, (rest / 60 % 60) as u8, (rest % 60) as u8)
        .unwrap_or_default()
}

pub(crate) fn unix(t: zip::DateTime) -> u64 {
    let day = days(i64::from(t.year()), u32::from(t.month()), u32::from(t.day()));
    (day * 86_400 + i64::from(t.hour()) * 3600 + i64::from(t.minute()) * 60 + i64::from(t.second())).max(0) as u64
}

pub(crate) fn modified(meta: &std::fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

fn prune(dir: &Path, prefix: &str) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let Some(name) = p.file_name().and_then(|s| s.to_str()).and_then(|n| n.strip_prefix(prefix)) else { return false };
            let stamp = if prefix == "saves-" && p.is_file() {
                let Some(stamp) = name.strip_suffix(".zip") else { return false };
                stamp
            } else if prefix == "settings-" && p.is_dir() {
                name
            } else { return false };
            let parts: Vec<_> = stamp.split('-').collect();
            parts.len() == 3 && parts.iter().zip([8, 6, 9]).all(|(s, len)| s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
        })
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

fn check_settings(text: &str) -> Result<(usize, usize, String), String> {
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
    let mut filtered = format!("[{FORMAT}]\nformat = {FORMAT}\nversion = {version}\n");
    let mut active = "";
    for (section, key, value) in &lines {
        if !matches!(section.as_str(), "settings" | "menu" | "controls") {
            continue;
        }
        if excluded(key) || never_sent(key, value) || looks_like_path(value) || key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            skipped += 1;
        } else {
            if active != section {
                active = section;
                filtered.push_str(&format!("\n[{section}]\n"));
            }
            filtered.push_str(&format!("{key} = {value}\n"));
            count += 1;
        }
    }
    if count == 0 {
        return Err("The file has no settings in it".into());
    }
    Ok((count, skipped, filtered))
}

pub fn import_settings(data: &Path, from: &Path) -> Result<Outcome, String> {
    let meta = std::fs::metadata(from).map_err(|e| e.to_string())?;
    if meta.len() > SETTINGS_MAX {
        return Err("The file is too large to be a settings file".into());
    }
    let bytes = std::fs::read(from).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "This is not a Leila settings file".to_string())?;
    let (count, skipped, filtered) = check_settings(&text)?;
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
    std::fs::write(&temp, filtered).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &pending).map_err(|e| e.to_string())?;
    Ok(Outcome { count, skipped, backup, file: pending.to_string_lossy().into_owned() })
}

pub(crate) fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.chars().all(|c| c.is_ascii_hexdigit())
}

pub(crate) fn uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5 && parts.iter().zip([8, 4, 4, 4, 12]).all(|(p, n)| hex(p, n))
}

pub(crate) fn container(s: &str) -> bool {
    s.split_once('~').is_some_and(|(name, id)| {
        !name.is_empty() && name.len() <= 256 && hex(id, 16) && name.chars().all(|c| c.is_ascii_graphic() && !"\\/:*?\"<>|".contains(c))
    })
}

fn version(s: &str) -> bool {
    s.strip_prefix('v').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

pub(crate) fn blob(s: &str) -> bool {
    s == "manifest" || (!s.is_empty() && s.len() <= 10 && s.chars().all(|c| c.is_ascii_digit()))
}

pub(crate) fn save_path_ok(rel: &str) -> bool {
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

fn unfinished(name: &str) -> bool {
    name.ends_with(".new") || name.ends_with(".gone")
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<usize> {
    let mut skipped = 0;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        if unfinished(&e.file_name().to_string_lossy()) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&p)?;
        let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        let depth = rel.split('/').count();
        if crate::saves::linked(&meta)
            || !save_path_ok(&rel)
            || meta.is_dir() != (depth < 5)
            || (depth == 4 && !p.join("manifest").is_file())
        {
            skipped += 1;
            continue;
        }
        if out.len() >= SAVES_FILES_MAX - 1 {
            return Err(std::io::Error::other("The save folder holds too many files to back up."));
        }
        if meta.is_dir() {
            out.push((format!("{rel}/"), p.clone()));
            skipped += walk(&p, base, out)?;
        } else {
            out.push((rel, p));
        }
    }
    Ok(skipped)
}

type SaveFiles = Vec<(String, PathBuf)>;

fn save_files(saves: &Path) -> Result<(SaveFiles, usize), String> {
    let mut files = Vec::new();
    let skipped = walk(saves, saves, &mut files).map_err(|e| e.to_string())?;
    Ok((files, skipped))
}

fn holds_files(files: &[(String, PathBuf)]) -> bool {
    files.iter().any(|(rel, _)| !rel.ends_with('/'))
}

fn zip_saves(entries: Vec<(String, PathBuf)>, file: std::fs::File) -> Result<usize, String> {
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file(SAVE_MARK, opts).map_err(|e| e.to_string())?;
    zip.write_all(b"leila-saves 1\n").map_err(|e| e.to_string())?;
    let mut files = 0;
    let mut remaining = SAVES_MAX;
    for (rel, path) in entries {
        if let Some(dir) = rel.strip_suffix('/') {
            zip.add_directory(dir, opts).map_err(|e| e.to_string())?;
        } else {
            if rel.split('/').count() != 5 || !path.with_file_name("manifest").is_file() {
                return Err(format!("Incomplete save at {rel}. The original files have been kept."));
            }
            let input = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            let time = zip_time(modified(&input.metadata().map_err(|e| e.to_string())?));
            zip.start_file(&rel, opts.last_modified_time(time)).map_err(|e| e.to_string())?;
            let size = std::io::copy(&mut input.take(remaining + 1), &mut zip).map_err(|e| e.to_string())?;
            remaining = remaining.checked_sub(size).ok_or("The saves exceed the 512 MB import limit.")?;
            files += 1;
        }
    }
    zip.finish().map_err(|e| e.to_string())?;
    Ok(files)
}

pub fn export_saves(data: &Path, to: &Path) -> Result<Outcome, String> {
    let saves = saves_dir(data);
    if !saves.is_dir() {
        return Err("No saves yet: play the game once first".into());
    }
    let parent = to.parent().ok_or("Choose a destination for the ZIP.")?;
    if parent.canonicalize().map_err(|e| e.to_string())?.starts_with(saves.canonicalize().map_err(|e| e.to_string())?) {
        return Err("Choose a location outside the active saves folder.".into());
    }
    let (entries, skipped) = save_files(&saves)?;
    let part = parent.join(format!("leila-{}.zip.part", stamp()));
    let file = std::fs::File::create_new(&part).map_err(|e| e.to_string())?;
    let count = zip_saves(entries, file).and_then(|count| {
        if count == 0 {
            return Err("No saves yet. Play the game once first.".into());
        }
        std::fs::rename(&part, to).map_err(|e| e.to_string())?;
        Ok(count)
    }).inspect_err(|_| { let _ = std::fs::remove_file(&part); })?;
    Ok(Outcome { count, skipped, backup: None, file: to.to_string_lossy().into_owned() })
}

fn read_saves(from: &Path) -> Result<Vec<(String, Vec<u8>, u64)>, String> {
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
        total = total.checked_add(f.size()).ok_or("Save size overflow")?;
        if total > SAVES_MAX {
            return Err("The saves file is too large".into());
        }
        let size = f.size();
        let mut bytes = Vec::new();
        f.by_ref().take(size + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 != size {
            return Err("The save entry size is invalid.".into());
        }
        out.push((rel.to_string(), bytes, f.last_modified().map_or(0, unix)));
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
    replace_saves(data, |incoming| {
        for (rel, bytes, time) in &files {
            write_save(&incoming.join(rel), bytes, *time)?;
        }
        Ok(files.len())
    })
}

pub(crate) fn write_save(path: &Path, bytes: &[u8], time: u64) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    if time > 315_619_200 {
        let _ = file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(time));
    }
    Ok(())
}

const OLD: &str = "saves.old-";
const HELD: &str = "Another program is using your saves, so nothing was changed. A virus scanner or OneDrive may be working on them. Wait a moment, then try again.";
static SWAP: Mutex<()> = Mutex::new(());
static LEFT: Mutex<Left> = Mutex::new(Left::Nothing);

#[derive(Clone, Copy)]
pub(crate) struct Patience {
    pub ahead: Duration,
    pub back: Duration,
}

pub(crate) const PATIENCE: Patience = Patience { ahead: Duration::from_secs(3), back: Duration::from_secs(15) };

fn held(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

pub(crate) fn move_patiently(from: &Path, to: &Path, limit: Duration) -> std::io::Result<()> {
    let began = Instant::now();
    let mut wait = Duration::from_millis(50);
    loop {
        let left = limit.saturating_sub(began.elapsed());
        match std::fs::rename(from, to) {
            Err(e) if held(&e) && !left.is_zero() && !to.exists() => std::thread::sleep(wait.min(left)),
            done => return done,
        }
        wait = (wait * 2).min(Duration::from_millis(500));
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Left {
    #[default]
    Nothing,
    Back,
    Held(PathBuf),
    Several(Vec<PathBuf>),
}

fn left_over(title: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(title) else { return Vec::new() };
    let mut out: Vec<PathBuf> =
        entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(OLD) && e.path().is_dir()).map(|e| e.path()).collect();
    out.sort();
    out
}

fn put_back(title: &Path, limit: Duration) -> Left {
    let saves = title.join("saves");
    if !matches!(saves.try_exists(), Ok(false)) {
        return Left::Nothing;
    }
    let mut old = left_over(title);
    match old.len() {
        0 => Left::Nothing,
        1 if move_patiently(&old[0], &saves, limit).is_ok() => Left::Back,
        1 => Left::Held(old.remove(0)),
        _ => Left::Several(old),
    }
}

pub fn restore_left(data: &Path) -> Left {
    let _one = SWAP.lock().unwrap_or_else(|e| e.into_inner());
    let found = title_dir(data).map_or(Left::Nothing, |title| put_back(&title, PATIENCE.ahead));
    let mut told = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    if found != Left::Nothing || *told != Left::Back {
        *told = found.clone();
    }
    found
}

pub fn left() -> Left {
    LEFT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn left_text(old: &Path) -> String {
    format!("Your saves are safe, but another program is using them, so Leila could not put them back yet. They are in {}. Close other programs or restart Windows, then try again.", old.display())
}

pub(crate) fn replace_saves(data: &Path, fill: impl FnOnce(&Path) -> Result<usize, String>) -> Result<Outcome, String> {
    replace_with(data, PATIENCE, fill)
}

fn replace_with(data: &Path, patience: Patience, fill: impl FnOnce(&Path) -> Result<usize, String>) -> Result<Outcome, String> {
    let _one = SWAP.lock().unwrap_or_else(|e| e.into_inner());
    let title = title_dir(data).or_else(|_| {
        let d = data.join("7952987A");
        std::fs::create_dir_all(&d).map(|_| d).map_err(|e| e.to_string())
    })?;
    if let Left::Held(old) = put_back(&title, patience.ahead) {
        return Err(left_text(&old));
    }
    let saves = title.join("saves");
    let backups = title.join("backups");
    std::fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
    let mut backup = None;
    let mut keep_old = false;
    if saves.is_dir() {
        let (files, skipped) = save_files(&saves)?;
        keep_old = skipped > 0;
        if holds_files(&files) {
            backup = Some(backup_saves(data)?.file);
        }
    }
    let token = stamp();
    let incoming = title.join(format!("saves.incoming-{token}"));
    std::fs::create_dir(&incoming).map_err(|e| e.to_string())?;
    let count = match fill(&incoming) {
        Ok(count) => count,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&incoming);
            return Err(e);
        }
    };
    let why = |e: std::io::Error| if held(&e) { HELD.to_string() } else { format!("Your saves were not changed. {e}") };
    let old = title.join(format!("{OLD}{token}"));
    if saves.exists() {
        if let Err(e) = move_patiently(&saves, &old, patience.ahead) {
            let _ = std::fs::remove_dir_all(&incoming);
            return Err(why(e));
        }
    }
    if let Err(e) = move_patiently(&incoming, &saves, patience.ahead) {
        if old.exists() && move_patiently(&old, &saves, patience.back).is_err() {
            return Err(format!("Another program is using your saves. They are safe in {}. Leila puts them back when it starts again.", old.display()));
        }
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(why(e));
    }
    if old.exists() && !keep_old {
        let _ = std::fs::remove_dir_all(&old);
    }
    Ok(Outcome { count, skipped: 0, backup, file: saves.to_string_lossy().into_owned() })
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
    fn profile_import_only_accepts_supported_options() {
        let dir = temp("profile");
        let file = dir.join("profile.json");
        launcher_profile(&file, false, Options { texture_detail: 2, ..Default::default() }).unwrap();
        let data = std::fs::read_to_string(&file).unwrap();
        assert!(!data.contains("installDir"));
        assert_eq!(launcher_profile(&file, true, Options::default()).unwrap().texture_detail, 2);
        std::fs::write(&file, data.replace("series-s", "invalid")).unwrap();
        assert!(launcher_profile(&file, true, Options::default()).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_paths_are_checked() {
        let base = "0009000000000001/00000000-0000-0000-0000-00007952987a/Player~a000000000000005/v88";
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
        assert_eq!(out.count, 2);
        assert_eq!(out.skipped, 2);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("[leila-settings]") && text.contains("frame_rate = 60") && !text.contains("upscaler") && !text.contains("pipeline_cache_dir"));
        let back = import_settings(&data, &file).unwrap();
        assert_eq!(back.count, 2);
        assert!(back.backup.is_some());
        let pending = std::fs::read_to_string(title.join(PENDING)).unwrap();
        assert!(pending.contains("frame_rate = 60") && pending.contains("lod_scale = 1.5"));
        std::fs::write(&file, format!("{text}cache_dir = D:\\unsafe\ncard_budget = 1\n")).unwrap();
        assert_eq!(import_settings(&data, &file).unwrap().skipped, 2);
        let pending = std::fs::read_to_string(title.join(PENDING)).unwrap();
        assert!(!pending.contains("cache_dir") && !pending.contains("card_budget"));
        std::fs::write(&file, "[picture]\nupscaler = dlss\n").unwrap();
        assert!(import_settings(&data, &file).is_err());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn failed_exports_keep_the_previous_backup() {
        let data = temp("empty-save");
        let saves = saves_dir(&data);
        std::fs::create_dir_all(&saves).unwrap();
        let zip = data.join("last.zip");
        std::fs::write(&zip, b"previous").unwrap();
        assert!(export_saves(&data, &zip).is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), b"previous");
        let v = saves.join("0009000000000001/00000000-0000-0000-0000-00007952987a/Player~a000000000000005/v88");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join("0"), b"no manifest").unwrap();
        assert!(export_saves(&data, &zip).is_err());
        assert_eq!(std::fs::read(&zip).unwrap(), b"previous");
        assert!(export_saves(&data, &saves.join("bad.zip")).is_err());
        assert!(!saves.join("bad.zip").exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn stray_files_do_not_stop_a_backup() {
        let data = temp("stray");
        let user = saves_dir(&data).join("0009000000000001/00000000-0000-0000-0000-00007952987a");
        let slot = user.join("Player~a000000000000005");
        for dir in [slot.join("v88"), slot.join("v89.new"), slot.join("v90"), user.join("Old layout")] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("0"), b"one").unwrap();
        }
        assert!(auto_backup(&data).err().unwrap().contains("No complete save"));
        std::fs::write(slot.join("v88/manifest"), b"m").unwrap();
        std::fs::write(user.join("desktop.ini"), b"x").unwrap();
        let out = auto_backup(&data).unwrap().unwrap();
        assert_eq!((out.count, out.skipped), (2, 3));
        assert_eq!(read_saves(Path::new(&out.file)).unwrap().len(), 2);
        assert!(auto_backup(&data).unwrap().is_none());

        import_saves(&data, Path::new(&out.file)).unwrap();
        let title = data.join("7952987A");
        let old = std::fs::read_dir(&title).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("saves.old-"));
        let old = old.expect("what the backup left out stays on the disk").path();
        assert!(old.join("0009000000000001/00000000-0000-0000-0000-00007952987a/Old layout/0").is_file());
        assert!(!user.join("desktop.ini").exists() && slot.join("v88/0").is_file());

        let empty = temp("stray-empty");
        std::fs::create_dir_all(saves_dir(&empty)).unwrap();
        assert!(auto_backup(&empty).unwrap().is_none(), "nothing to back up is no failure");
        for d in [data, empty] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn another_players_seasons_memory_and_screen_choices_stay_out() {
        let dir = temp("theirs");
        let mut theirs = Options::default();
        theirs.graphics.extras = crate::picture::extras(&["seasons", "whole-world", "memory-ease", "rain", "clean-glass"]);
        (theirs.stream_budget_mb, theirs.kept_mips_mb, theirs.hdr, theirs.paper_white) = (Some(6000), Some(512), true, 400);
        (theirs.resolution, theirs.upscaler) = ("4k".into(), "dlss".into());
        let file = dir.join("profile.json");
        launcher_profile(&file, false, theirs).unwrap();
        let mut mine = Options::default();
        mine.graphics.extras = crate::picture::extras(&["memory-back", "steady-light"]);
        let got = launcher_profile(&file, true, mine).unwrap();
        assert_eq!(got.graphics.extras, crate::picture::extras(&["memory-back", "rain", "clean-glass"]));
        assert_eq!((got.stream_budget_mb, got.kept_mips_mb, got.hdr, got.paper_white), (None, None, false, 150));
        assert_eq!((got.resolution, got.upscaler), (Options::default().resolution, Options::default().upscaler));

        let text = format!("[{FORMAT}]\nversion = 1\n[settings]\nresolution = 5120x1440\nreflex = on\n[menu]\nweather = seasons\nwhole_world = 1\nkept_textures = 512\nrain = 1\n");
        let (count, skipped, kept) = check_settings(&text).unwrap();
        assert_eq!((count, skipped), (2, 4));
        assert!(kept.contains("rain = 1") && kept.contains("reflex = on") && !kept.contains("weather"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_export_lowers_nothing() {
        let text = format!("[{FORMAT}]\nversion = 1\n[settings]\nupscaler = default\nupscaler_mode = default\nupscaler_sharpening = Default\nreflex = default\nframe_rate = default\ntexture_detail = default\nframe_generation = default\nframe_generator = default\ngamma = default\n[menu]\ndisplay_mode = windowed\nfg_backend = ngx\nrain = 1\n");
        let (count, skipped, kept) = check_settings(&text).unwrap();
        assert_eq!((count, skipped), (2, 10));
        assert!(kept.contains("gamma = default") && kept.contains("rain = 1"));
        assert!(["upscaler", "reflex", "display_mode", "frame_", "texture_detail", "fg_backend"].iter().all(|k| !kept.contains(k)), "{kept}");
        let (_, _, kept) = check_settings(&format!("[{FORMAT}]\nversion = 1\n[settings]\nupscaler_mode = quality\nreflex = off\n")).unwrap();
        assert!(kept.contains("upscaler_mode = quality") && kept.contains("reflex = off"));
    }

    #[test]
    fn rotation_keeps_unrelated_files() {
        let dir = temp("retention");
        for i in 0..KEEP_BACKUPS + 2 {
            std::fs::write(dir.join(format!("saves-20261212-120000-{i:09}.zip")), b"test").unwrap();
        }
        let manual = dir.join("saves-000-my-backup.zip");
        std::fs::write(&manual, b"keep").unwrap();
        prune(&dir, "saves-");
        assert!(manual.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEEP_BACKUPS + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saves_round_trip_with_a_backup() {
        let data = temp("saves");
        let v = data.join("7952987A/saves/0009000000000001/00000000-0000-0000-0000-00007952987a/Player~a000000000000005/v88");
        std::fs::create_dir_all(&v).unwrap();
        std::fs::write(v.join("0"), b"one").unwrap();
        std::fs::write(v.join("manifest"), b"m").unwrap();
        assert_eq!(saves_dir(&data), data.join("7952987A/saves"));
        let saved = backup_saves(&data).unwrap();
        assert_eq!(read_saves(Path::new(&saved.file)).unwrap().len(), 2);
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

    fn hold(file: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(file).unwrap()
    }

    fn names(title: &Path) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(title).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("saves")).collect();
        out.sort();
        out
    }

    fn slot(title: &Path) -> PathBuf {
        let dir = title.join("saves");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("slot"), b"mine").unwrap();
        dir.join("slot")
    }

    fn theirs(dir: &Path) -> Result<usize, String> {
        std::fs::write(dir.join("slot"), b"theirs").map(|_| 1).map_err(|e| e.to_string())
    }

    #[test]
    fn saves_that_are_in_use_for_a_moment_are_waited_for() {
        let data = temp("held-short");
        let title = data.join("7952987A");
        let slot = slot(&title);
        let held = hold(&slot);
        let free = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            drop(held);
        });
        std::fs::create_dir_all(title.join("saves.other")).unwrap();
        let began = Instant::now();
        move_patiently(&title.join("saves"), &title.join("moved"), PATIENCE.ahead).unwrap();
        assert!(began.elapsed() >= Duration::from_millis(900));
        free.join().unwrap();
        assert_eq!(std::fs::read(title.join("moved/slot")).unwrap(), b"mine");
        std::fs::rename(title.join("moved"), title.join("saves")).unwrap();
        replace_with(&data, PATIENCE, theirs).unwrap();
        assert_eq!(std::fs::read(&slot).unwrap(), b"theirs");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn saves_that_stay_in_use_are_left_as_they_are() {
        let data = temp("held-long");
        let title = data.join("7952987A");
        let slot = slot(&title);
        let quick = Patience { ahead: Duration::from_millis(200), back: Duration::from_millis(300) };
        let mut held = None;
        let error = replace_with(&data, quick, |dir| {
            held = Some(hold(&slot));
            theirs(dir)
        })
        .err().unwrap();
        assert_eq!(error, HELD);
        drop(held.take());
        assert_eq!((std::fs::read(&slot).unwrap(), names(&title)), (b"mine".to_vec(), vec!["saves".to_string()]));

        let error = replace_with(&data, quick, |dir| {
            let count = theirs(dir)?;
            held = Some(hold(&dir.join("slot")));
            Ok(count)
        })
        .err().unwrap();
        assert_eq!(error, HELD);
        drop(held.take());
        assert_eq!(std::fs::read(&slot).unwrap(), b"mine", "the way back worked");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn saves_left_beside_their_place_are_put_back_only_when_it_is_clear() {
        let data = temp("left");
        let title = data.join("7952987A");
        std::fs::create_dir_all(title.join("backups")).unwrap();
        let quick = Duration::from_millis(200);
        assert_eq!(put_back(&title, quick), Left::Nothing);
        slot(&title);
        let old = title.join("saves.old-1");
        std::fs::rename(title.join("saves"), &old).unwrap();

        let held = hold(&old.join("slot"));
        assert_eq!(put_back(&title, quick), Left::Held(old.clone()));
        assert!(replace_with(&data, Patience { ahead: quick, back: quick }, |_| panic!("nothing may be written")).err().unwrap().contains("saves.old-1"));
        drop(held);
        assert_eq!(names(&title), ["saves.old-1"]);
        assert_eq!(put_back(&title, quick), Left::Back);
        assert_eq!(std::fs::read(title.join("saves/slot")).unwrap(), b"mine");
        std::fs::create_dir(title.join("saves.old-0")).unwrap();
        assert_eq!(put_back(&title, quick), Left::Nothing, "saves in their place are never touched");

        std::fs::rename(title.join("saves"), &old).unwrap();
        assert_eq!(put_back(&title, quick), Left::Several(vec![title.join("saves.old-0"), old.clone()]));
        assert_eq!(names(&title), ["saves.old-0", "saves.old-1"]);
        std::fs::remove_dir_all(data).unwrap();
    }
}
