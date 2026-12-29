use crate::config::Config;
use crate::{engine, prereqs, reason, redact, share, system, workshop};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const HEAD: usize = 200;
const END: usize = 2500;
const BETWEEN: usize = 400;
const LINE: usize = 2000;
const LOGS: usize = 3;
const CRASHES: usize = 8;
const ENDS: usize = 5;
const KEPT: usize = 10;
const NAME: &str = "Leila report ";
const STAND_INS: &[&str] = &[
    "dxgi.dll", "d3d11.dll", "d3d12.dll", "version.dll", "winmm.dll", "dinput8.dll", "xinput1_1.dll", "xinput1_2.dll", "xinput1_3.dll", "xinput1_4.dll",
    "xinput9_1_0.dll", "dsound.dll", "winhttp.dll",
];
static LAST: Mutex<Option<PathBuf>> = Mutex::new(None);

struct Hide {
    names: Vec<String>,
    folders: Vec<(String, &'static str)>,
}

fn lower(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase()
}

fn starts(text: &str, wanted: &str) -> Option<usize> {
    let mut rest = text.char_indices();
    let mut end = 0;
    for w in wanted.chars() {
        let (at, c) = rest.next()?;
        if !lower(c).eq(lower(w)) {
            return None;
        }
        end = at + c.len_utf8();
    }
    Some(end)
}

fn found(text: &str, from: usize, wanted: &str, word: bool) -> Option<(usize, usize)> {
    let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    text[from..].char_indices().map(|(i, _)| from + i).find_map(|at| {
        let end = at + starts(&text[at..], wanted)?;
        (!word || !letter(text[..at].chars().next_back()) && !letter(text[end..].chars().next())).then_some((at, end))
    })
}

fn swap(text: String, wanted: &str, with: &str, word: bool) -> String {
    let mut out = String::new();
    let mut at = 0;
    while let Some((from, to)) = found(&text, at, wanted, word) {
        out.push_str(&text[at..from]);
        out.push_str(with);
        at = to;
    }
    if at == 0 {
        return text;
    }
    out.push_str(&text[at..]);
    out
}

fn short(name: &str) -> bool {
    name.chars().count() < 5
}

impl Hide {
    fn new(mut names: Vec<String>, folders: Vec<(PathBuf, &'static str)>) -> Hide {
        names.sort_by_key(|n| std::cmp::Reverse(n.len()));
        names.dedup();
        let mut all = Vec::new();
        for (path, name) in folders {
            let path = path.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches(['\\', '/']).to_string();
            if path.len() > 3 {
                all.extend([path.replace('\\', "/"), path.replace('/', "\\").replace('\\', "\\\\"), path.replace('/', "\\")].map(|p| (p, name)));
            }
        }
        all.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        all.dedup();
        Hide { names, folders: all }
    }

    fn here(cfg: &Config) -> Hide {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
        let mut names = redact::names();
        names.extend(home.as_ref().and_then(|h| h.file_name()).map(|n| n.to_string_lossy().into_owned()).filter(|n| redact::telling(n)));
        let mut folders = vec![(cfg.install_dir.clone(), "[leila]"), (cfg.logs_dir(), "[logs]"), (Config::folder(), "[settings]")];
        folders.extend(cfg.game_dir.clone().map(|g| (g, "[game]")));
        folders.extend(home.map(|h| (h, "[home]")));
        Hide::new(names, folders)
    }

    fn clean(&self, text: &str) -> String {
        let mut out = text.replace('\0', "");
        for (path, name) in &self.folders {
            out = swap(out, path, name, false);
        }
        out = redact::clean(&out, &self.names);
        for name in &self.names {
            out = swap(out, name, "<name>", short(name));
        }
        out
    }

    fn told_by(&self, text: &str) -> bool {
        self.names.iter().any(|n| found(text, 0, n, short(n)).is_some()) || self.folders.iter().any(|(p, _)| found(text, 0, p, false).is_some())
    }
}

fn weight(line: &str) -> Option<&str> {
    let at = [" WARN", "ERROR", "panicked at ", "failed"].iter().filter_map(|w| line.find(w)).min()?;
    Some(&line[at..])
}

fn shorten(from: impl BufRead, head: usize, end: usize) -> String {
    let mut out = String::new();
    let mut last: VecDeque<String> = VecDeque::new();
    let mut told: Vec<(String, usize)> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    let (mut count, mut gone) = (0, 0);
    for bytes in from.split(b'\n').map_while(Result::ok) {
        let line: String = String::from_utf8_lossy(&bytes).trim_end().chars().take(LINE).collect();
        count += 1;
        if count <= head {
            out.push_str(&line);
            out.push('\n');
            continue;
        }
        last.push_back(line);
        if last.len() <= end {
            continue;
        }
        let line = last.pop_front().unwrap();
        gone += 1;
        let Some(key) = weight(&line) else { continue };
        if let Some(at) = known.get(key) {
            told[*at].1 += 1;
        } else if told.len() < BETWEEN {
            known.insert(key.to_string(), told.len());
            told.push((line, 1));
        }
    }
    if gone > 0 {
        out.push_str(&format!("[{gone} lines left out here, only their warnings and errors follow]\n"));
        for (line, times) in told {
            out.push_str(&line);
            out.push_str(&if times > 1 { format!(" [{times} times]\n") } else { "\n".into() });
        }
        out.push_str("[the end of the log follows]\n");
    }
    for line in last {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn read(path: &Path) -> Option<String> {
    std::fs::File::open(path).ok().map(|f| shorten(BufReader::new(f), HEAD, END))
}

fn newest(logs: &Path) -> Vec<PathBuf> {
    let mut out: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("game-") && name.ends_with(".log")
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    out.sort();
    out.into_iter().rev().take(LOGS).map(|(_, p)| p).collect()
}

fn ends(journal: &str) -> Vec<&str> {
    let marks = ["game ended", "game stopped", "start failed", "lost contact with the game"];
    let all: Vec<&str> = journal.lines().filter(|l| marks.iter().any(|m| l.contains(m))).collect();
    all[all.len().saturating_sub(ENDS)..].to_vec()
}

fn changed(now: &serde_json::Value, usual: &serde_json::Value, name: &str, out: &mut Vec<String>) {
    if now == usual {
        return;
    }
    match (now.as_object(), usual.as_object()) {
        (Some(now), usual) if usual.is_some() || name.is_empty() => {
            for (key, value) in now {
                let path = if name.is_empty() { key.clone() } else { format!("{name}.{key}") };
                changed(value, usual.and_then(|u| u.get(key)).unwrap_or(&serde_json::Value::Null), &path, out);
            }
        }
        _ => out.push(format!("{name} = {now}")),
    }
}

fn hash(file: &Path) -> Option<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open(file).ok()?, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

fn mods(files: &[PathBuf]) -> Vec<String> {
    files.iter().map(|f| {
        let size = std::fs::metadata(f).map_or(0, |m| m.len());
        format!("{}  {size} bytes  {}", f.file_name().unwrap_or_default().to_string_lossy(), hash(f).unwrap_or_else(|| "could not be read".into()))
    }).collect()
}

fn stand_ins(dirs: &[PathBuf]) -> Vec<String> {
    let there = |d: &PathBuf| STAND_INS.iter().filter(|n| d.join(n).is_file()).map(|n| n.to_string()).collect::<Vec<_>>();
    dirs.iter().flat_map(there).collect()
}

fn list(title: &str, lines: Vec<String>) -> String {
    let lines = if lines.is_empty() { vec!["none".into()] } else { lines };
    format!("\n{title}\n  {}\n", lines.join("\n  "))
}

fn summary(cfg: &Config, specs: &system::Specs, checks: &[prereqs::Check], journal: &str) -> String {
    let gb = |mb: u64| format!("{:.1} GB", mb as f64 / 1024.0);
    let mut lines = vec![
        format!("Leila {}, engine {}", crate::update::current(), engine::build()),
        format!("system: {}, build {}", specs.os, specs.os_build),
        format!("processor: {}, {} cores, {} threads", specs.cpu, specs.cores, specs.threads),
        format!("memory: {}", gb(specs.ram_mb)),
    ];
    if let Some(free) = system::available_commit_mb() {
        lines.push(format!("free with the page file: {}", gb(free)));
    }
    if let Some(gpu) = &specs.gpu {
        let driver = system::driver(gpu).map_or("not known".into(), |d| d.text());
        lines.push(format!("card: {}, {} own, {} shared, driver {driver}", gpu.name, gb(gpu.vram_mb), gb(gpu.shared_mb)));
    }
    let values = |o: &crate::config::Options| serde_json::to_value(o).unwrap_or_default();
    let mut options = Vec::new();
    changed(&values(&cfg.options), &values(&Config::first().options), "", &mut options);
    let mut out = lines.join("\n") + "\n";
    out += &list("last ends", ends(journal).into_iter().map(String::from).collect());
    out += &list("check of this PC", checks.iter().map(|c| format!("{} {}: {}", if c.ok { "ok  " } else { "look" }, c.name, c.detail)).collect());
    out += &list("options that are not the usual ones", options);
    out += &list(if workshop::all_off(cfg) { "mods, all turned off" } else { "mods" }, mods(&workshop::mod_files(cfg)));
    let mut dirs = vec![engine::dir(&cfg.install_dir)];
    dirs.extend(cfg.game_dir.clone());
    out += &list("files that stand in for Windows' own", stand_ins(&dirs));
    out
}

fn parts(cfg: &Config, summary: String, journal: String) -> Vec<(String, String)> {
    let mut out = vec![("summary.txt".to_string(), summary)];
    if !journal.is_empty() {
        out.push(("launcher.log".into(), journal));
    }
    let records = reason::records(&reason::file(&cfg.data_dir()));
    let newest = &records[records.len().saturating_sub(CRASHES)..];
    if !newest.is_empty() {
        out.push(("crashes.txt".into(), newest.iter().map(|r| format!("{}, process {}\n{}\n", crate::journal::time(r.at), r.pid, r.text)).collect()));
    }
    let title = share::title_dir(&cfg.data_dir()).unwrap_or_else(|_| cfg.data_dir().join("7952987A"));
    for (name, file) in [("settings.ini", title.join("settings.ini")), ("controls.ini", crate::launch::controls_ini(cfg))] {
        out.extend(read(&file).map(|text| (name.to_string(), text)));
    }
    for (i, log) in newest_logs(cfg).into_iter().enumerate() {
        out.extend(read(&log).map(|text| (format!("game-{}.log", i + 1), text)));
    }
    out
}

fn newest_logs(cfg: &Config) -> Vec<PathBuf> {
    newest(&cfg.logs_dir())
}

fn own_name(name: &str) -> bool {
    let Some(date) = name.strip_prefix(NAME).and_then(|n| n.strip_suffix(".zip")) else { return false };
    date.len() == 15 && date.bytes().enumerate().all(|(i, b)| if i == 8 { b == b'-' } else { b.is_ascii_digit() })
}

fn prune(dir: &Path) {
    let mut old: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| own_name(n)).collect();
    old.sort();
    for name in old.iter().rev().skip(KEPT) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

fn pack(dir: &Path, parts: Vec<(String, String)>, hide: &Hide) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{NAME}{:.15}.zip", share::stamp()));
    let mut left = Vec::new();
    let mut kept: Vec<(String, String)> = Vec::new();
    for (name, text) in parts {
        let text = hide.clean(&text);
        if hide.told_by(&text) || hide.told_by(&name) { left.push(name) } else { kept.push((name, text)) }
    }
    if !left.is_empty() {
        kept.push(("left out.txt".into(), format!("{} of the files could not be cleaned and were left out.\n", left.len())));
    }
    let write = || -> Result<(), String> {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&file).map_err(|e| e.to_string())?);
        for (name, text) in &kept {
            zip.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).map_err(|e| e.to_string())?;
            zip.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
        }
        zip.finish().map(|_| ()).map_err(|e| e.to_string())
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&file);
    })?;
    prune(dir);
    Ok(file)
}

fn make() -> Result<PathBuf, String> {
    let cfg = Config::load();
    let journal = std::fs::read(cfg.logs_dir().join("launcher.log")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let summary = summary(&cfg, &system::specs(), &prereqs::checks(), &journal);
    let parts = parts(&cfg, summary, shorten(journal.as_bytes(), HEAD, END));
    let hide = Hide::here(&cfg);
    let place = cfg.logs_dir().join("reports");
    pack(&place, parts.clone(), &hide)
        .or_else(|_| pack(&std::env::temp_dir().join("Leila reports"), parts, &hide))
        .map_err(|e| format!("The report could not be written. {e}"))
}

fn dropped(path: &Path) -> Vec<u8> {
    let path = path.to_string_lossy();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let mut out = Vec::new();
    for word in [20u32, 0, 0, 0, 1] {
        out.extend(word.to_le_bytes());
    }
    for unit in path.encode_utf16().chain([0, 0]) {
        out.extend(unit.to_le_bytes());
    }
    out
}

mod clipboard {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(window: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, data: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, size: usize) -> *mut c_void;
        fn GlobalLock(data: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(data: *mut c_void) -> i32;
        fn GlobalFree(data: *mut c_void) -> *mut c_void;
    }

    pub const FILES: u32 = 15;

    pub fn put(window: isize, format: u32, bytes: &[u8]) -> bool {
        unsafe {
            let open = (0..10).any(|i| {
                if i > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                OpenClipboard(window as *mut c_void) != 0
            });
            if !open {
                return false;
            }
            let data = GlobalAlloc(2, bytes.len());
            let to = if data.is_null() { data } else { GlobalLock(data) };
            let mut done = false;
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
                GlobalUnlock(data);
                done = EmptyClipboard() != 0 && !SetClipboardData(format, data).is_null();
            }
            if !done && !data.is_null() {
                GlobalFree(data);
            }
            CloseClipboard();
            done
        }
    }
}

#[derive(Serialize)]
pub struct Made {
    copied: bool,
}

#[tauri::command]
pub async fn report_problem(app: tauri::AppHandle) -> Result<Made, String> {
    use tauri::Manager;
    let window = app.get_webview_window("main").and_then(|w| w.hwnd().ok()).map_or(0, |h| h.0 as isize);
    tauri::async_runtime::spawn_blocking(move || {
        let file = make()?;
        let copied = clipboard::put(window, clipboard::FILES, &dropped(&file));
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
        Ok(Made { copied })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn show_report() -> Result<(), String> {
    let file = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|f| f.is_file()).ok_or("The report is no longer there. Make a new one.")?;
    tauri_plugin_opener::reveal_item_in_dir(file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("leila-report-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn unpacked(file: &Path) -> Vec<(String, String)> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(file).unwrap()).unwrap();
        (0..zip.len()).map(|i| {
            let mut f = zip.by_index(i).unwrap();
            let mut text = String::new();
            f.read_to_string(&mut text).unwrap();
            (f.name().to_string(), text)
        }).collect()
    }

    fn cfg(dir: &Path) -> Config {
        Config { install_dir: dir.join("Leila"), game_dir: Some(dir.join("Quentin's Games").join("game")), ..Default::default() }
    }

    fn hide(cfg: &Config) -> Hide {
        let names = vec!["Quentin.Mock".to_string(), "QUENTINS-PC".into(), "Quentin".into(), "Quo".into()];
        Hide::new(names, vec![(cfg.game_dir.clone().unwrap(), "[game]"), (cfg.install_dir.clone(), "[leila]"), (PathBuf::from(r"C:\Users\Quentin.Mock"), "[home]")])
    }

    #[test]
    fn an_empty_folder_still_gives_a_report() {
        let dir = temp("empty");
        let cfg = cfg(&dir);
        let parts = parts(&cfg, summary(&cfg, &crate::launch::test_specs(), &[], ""), String::new());
        assert_eq!(parts.len(), 1);
        let file = pack(&dir.join("reports"), parts, &hide(&cfg)).unwrap();
        let inside = unpacked(&file);
        assert_eq!(inside[0].0, "summary.txt");
        assert!(inside[0].1.contains("RTX 2060") && inside[0].1.contains("last ends\n  none"), "{}", inside[0].1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_in_a_report_names_the_player() {
        let dir = temp("names");
        let cfg = cfg(&dir);
        let title = cfg.data_dir().join("7952987A");
        std::fs::create_dir_all(title.join("saves/Quentin")).unwrap();
        std::fs::create_dir_all(cfg.logs_dir()).unwrap();
        std::fs::write(title.join("saves/Quentin/slot"), "a save").unwrap();
        std::fs::write(title.join("settings.ini"), "cache_dir=C:\\Users\\Quentin.Mock\\cache\nfps=30\n").unwrap();
        std::fs::write(title.join("crashes.log"), "unix time 1700000000, process 7\nleila: unhandled exception 0xc0000005 at QuentinMenu.asi+0x10\n").unwrap();
        let game = cfg.game_dir.clone().unwrap();
        let line = format!("open {}\\data\\a.rpf by QUENTIN.mock on quentins-pc, {}\n", game.display(), game.display().to_string().replace('\\', "/"));
        std::fs::write(cfg.logs_dir().join("game-1.log"), format!("{line}{{\"p\":\"{}\"}}\nquo said status quo, quota 5\n", game.display().to_string().replace('\\', "\\\\"))).unwrap();
        let mods = dir.join("Quentin-trainer.asi");
        std::fs::write(&mods, b"mod").unwrap();
        let summary = list("mods", super::mods(&[mods]));
        let file = pack(&dir.join("reports"), parts(&cfg, summary, "game ended for Quentin\n".into()), &hide(&cfg)).unwrap();
        let inside = unpacked(&file);
        let names: Vec<&str> = inside.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["summary.txt", "launcher.log", "crashes.txt", "settings.ini", "game-1.log"]);
        for (name, text) in &inside {
            let low = text.to_lowercase();
            assert!(!low.contains("quentin") && !low.contains("a save") && !low.contains("games\\"), "{name}: {text}");
        }
        assert!(inside[0].1.contains("-trainer.asi  3 bytes  "), "{}", inside[0].1);
        assert!(inside[2].1.contains("Menu.asi+0x10") && inside[3].1.contains("fps=30"));
        assert!(inside[4].1.contains("a.rpf") && inside[4].1.contains("quota 5") && !inside[4].1.contains("status quo"), "{}", inside[4].1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_part_that_still_tells_a_name_is_left_out() {
        let dir = temp("left");
        let cfg = cfg(&dir);
        let hide = hide(&cfg);
        assert!(hide.told_by("x QUENTIN") && hide.told_by("quo") && !hide.told_by("quota"));
        let file = pack(&dir, vec![("Quentin.txt".into(), "fine".into()), ("summary.txt".into(), "fine".into())], &hide).unwrap();
        let names: Vec<String> = unpacked(&file).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["summary.txt", "left out.txt"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_logs_keep_their_ends_and_every_warning() {
        let mut text = String::new();
        for i in 0..1000 {
            text += &match i {
                300 | 400 => format!("{i} WARN the same\n"),
                350 => "350 ERROR only once\n".into(),
                _ => format!("{i} INFO line\n"),
            };
        }
        let out = shorten(text.as_bytes(), 5, 10);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 5 + 1 + 2 + 1 + 10, "{out}");
        assert!(lines[5].starts_with("[985 lines left out") && lines[6] == "300 WARN the same [2 times]" && lines[7] == "350 ERROR only once");
        assert_eq!((lines[0], lines[18]), ("0 INFO line", "999 INFO line"));
        assert_eq!(shorten("a\nb\n".as_bytes(), 5, 10), "a\nb\n");
    }

    #[test]
    fn only_old_reports_are_removed() {
        let dir = temp("old");
        for i in 0..14 {
            std::fs::write(dir.join(format!("{NAME}202612{:02}-101010.zip", i + 1)), b"x").unwrap();
        }
        for other in ["Leila report mine.zip", "game-1.log"] {
            std::fs::write(dir.join(other), b"x").unwrap();
        }
        prune(&dir);
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        assert_eq!(names.len(), KEPT + 2);
        assert!(names.contains(&"Leila report mine.zip".to_string()) && !names.contains(&format!("{NAME}20261204-101010.zip")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_last_ends_and_the_changed_options_are_listed() {
        let journal = (0..8).map(|i| format!("{i}  start\n{i}  game ended, code 0x0\n")).collect::<String>();
        assert_eq!(ends(&journal), ["3  game ended, code 0x0", "4  game ended, code 0x0", "5  game ended, code 0x0", "6  game ended, code 0x0", "7  game ended, code 0x0"]);
        let mut out = Vec::new();
        changed(&serde_json::json!({"a": 1, "b": {"c": 2, "d": 3}, "e": [1]}), &serde_json::json!({"a": 1, "b": {"c": 2, "d": 4}, "e": []}), "", &mut out);
        assert_eq!(out, ["b.d = 3", "e = [1]"]);
    }

    #[test]
    fn the_clipboard_gets_a_file_with_its_plain_path() {
        let bytes = dropped(Path::new(r"\\?\C:\a\b.zip"));
        assert_eq!(&bytes[..20], [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
        let units: Vec<u16> = bytes[20..].chunks(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(String::from_utf16(&units).unwrap(), "C:\\a\\b.zip\0\0");
    }
}
