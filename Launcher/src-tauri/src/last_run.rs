use crate::config::Config;
use crate::journal;
use crate::reason::{self, Kind};
use crate::shell::Process;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FILE: &str = "last-run.json";
const TAIL: u64 = 256 << 10;
const QUIET_AFTER: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Memory,
    Card,
    Engine,
}

impl Hint {
    fn text(self) -> &'static str {
        match self {
            Hint::Memory => "the PC ran out of memory",
            Hint::Card => "the graphics card stopped answering",
            Hint::Engine => "an error of the game engine",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Mark {
    pid: u32,
    born: u64,
    began: u64,
    log: PathBuf,
    logs: PathBuf,
    exe: PathBuf,
    #[serde(flatten)]
    around: Around,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Around {
    pub data: PathBuf,
    pub game: Option<PathBuf>,
    pub mods: Vec<String>,
}

impl Around {
    pub fn why(&self, exit: Option<i32>, pid: u32, log: &Path, began: u64, ended: u64) -> Kind {
        reason::find(exit, &reason::Run { data: &self.data, game: self.game.as_deref(), mods: &self.mods, log, pid, began, ended })
    }
}

pub fn because(kind: &Kind) -> String {
    if *kind == Kind::Unknown { String::new() } else { format!(", reason: {}", kind.note()) }
}

pub fn stopped_last_time(logs: &Path) -> bool {
    std::fs::read(logs.join("launcher.log")).is_ok_and(|bytes| badly_ended(&String::from_utf8_lossy(&bytes)))
}

fn badly_ended(journal: &str) -> bool {
    let Some(line) = journal.lines().rev().find(|l| l.contains("game ended")) else { return false };
    match line.split_once("game ended, code ") {
        Some((_, code)) => code.split(',').next().is_some_and(|code| code.starts_with("0x") && code.trim_start_matches("0x").trim_matches('0') != ""),
        None => line.contains(", reason: "),
    }
}

pub fn now() -> u64 {
    seconds(SystemTime::now())
}

fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn name(log: &Path) -> String {
    log.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

pub struct Open(PathBuf);

impl Open {
    pub fn new(pid: u32, exe: &Path, log: &Path, logs: &Path, around: &Around) -> Open {
        Self::at(&Config::folder(), pid, exe, log, logs, around)
    }

    fn at(folder: &Path, pid: u32, exe: &Path, log: &Path, logs: &Path, around: &Around) -> Open {
        let file = folder.join(FILE);
        let born = Process::open(pid).ok().and_then(|p| p.born()).unwrap_or(0);
        let mark = Mark { pid, born, began: seconds(SystemTime::now()), log: log.into(), logs: logs.into(), exe: exe.into(), around: around.clone() };
        if let Ok(text) = serde_json::to_vec(&mark) {
            let _ = std::fs::write(&file, text);
        }
        Open(file)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn tail(log: &Path) -> String {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(log)?;
        let from = file.metadata()?.len().saturating_sub(TAIL);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(TAIL).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

fn hint_in(text: &str) -> Option<Hint> {
    let last: Vec<&str> = text.lines().rev().take(60).collect();
    let any = |words: &[&str]| last.iter().any(|l| words.iter().any(|w| l.contains(w)));
    if any(&["device removed", "DXGI_ERROR_DEVICE"]) {
        Some(Hint::Card)
    } else if last.iter().any(|l| l.starts_with("memory allocation of ") && l.trim_end().ends_with(" bytes failed")) || any(&["(os error 1455)"]) {
        Some(Hint::Memory)
    } else if last.iter().take(12).any(|l| l.contains("panicked at ")) {
        Some(Hint::Engine)
    } else {
        None
    }
}

fn card_in(text: &str) -> Option<(u32, u32)> {
    let line = text.lines().rev().find(|l| l.contains("the card's own in use "))?;
    let number = |after: &str| line.split_once(after)?.1.split_whitespace().next()?.parse().ok();
    Some((number("the card's own in use ")?, number(" of a budget of ")?))
}

pub fn last_words(log: &Path) -> (String, Option<Hint>) {
    let text = tail(log);
    let hint = hint_in(&text);
    let card = card_in(&text).map(|(used, budget)| format!(", card memory {used} of {budget} MB")).unwrap_or_default();
    (format!("{card}{}", hint.map(|h| format!(", its log says: {}", h.text())).unwrap_or_default()), hint)
}

pub struct Watch {
    log: PathBuf,
    size: u64,
    grew: Instant,
    looked: Instant,
    told: bool,
}

impl Watch {
    pub fn new(log: &Path) -> Watch {
        let now = Instant::now();
        Watch { log: log.into(), size: 0, grew: now, looked: now, told: false }
    }

    pub fn look(&mut self) -> Option<String> {
        let now = Instant::now();
        if now.duration_since(self.looked) < LOOK_EVERY {
            return None;
        }
        self.looked = now;
        let size = std::fs::File::open(&self.log).and_then(|f| f.metadata()).map_or(0, |m| m.len());
        self.seen(size, now)
    }

    fn seen(&mut self, size: u64, now: Instant) -> Option<String> {
        let quiet = now.duration_since(self.grew);
        if size != self.size {
            self.size = size;
            self.grew = now;
            return std::mem::take(&mut self.told).then(|| format!("the game writes to its log again, it was silent for {} s", quiet.as_secs()));
        }
        (!self.told && quiet >= QUIET_AFTER).then(|| {
            self.told = true;
            format!("the game is still open, but its log has been silent for {} s", quiet.as_secs())
        })
    }
}

fn unnoted(mark: &Mark, last: Option<u64>, started: u64, words: &str) -> String {
    let when = last.map_or("no log".into(), |at| format!("last sign of life {}, {} s after the start", journal::time(at), at.saturating_sub(mark.began)));
    let restart = if last.is_some_and(|at| started > at + 5) { ", Windows was started again since" } else { "" };
    format!("game ended without a note, {when}{words}{restart}, log {}", name(&mark.log))
}

fn windows_started() -> u64 {
    let up = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } / 1000;
    seconds(SystemTime::now()).saturating_sub(up)
}

pub fn settle(rest: impl FnOnce(&Path) -> Option<i32>) -> Option<Kind> {
    settle_in(&Config::folder(), rest)
}

fn settle_in(folder: &Path, rest: impl FnOnce(&Path) -> Option<i32>) -> Option<Kind> {
    let file = folder.join(FILE);
    let text = std::fs::read(&file).ok()?;
    let Ok(mark) = serde_json::from_slice::<Mark>(&text) else {
        let _ = std::fs::remove_file(file);
        return None;
    };
    let running = Process::open(mark.pid).ok().filter(|p| mark.born != 0 && p.born() == Some(mark.born) && !p.ended());
    let own = running.as_ref().and_then(|p| p.wait());
    let code = rest(&mark.exe).or(own);
    let changed = |file: &Path| std::fs::metadata(file).and_then(|m| m.modified()).ok().map(seconds);
    let ended = changed(&mark.log);
    let last = code.map(|_| now()).or(ended.max(changed(&reason::file(&mark.around.data)))).unwrap_or(mark.began);
    let kind = if code == Some(0) { Kind::Unknown } else { mark.around.why(code, mark.pid, &mark.log, mark.began, last) };
    let words = last_words(&mark.log).0 + &because(&kind);
    match code {
        Some(code) => {
            let ran = seconds(SystemTime::now()).saturating_sub(mark.began);
            journal::note(&mark.logs, &format!("game ended, code 0x{:08X}, after {ran} s, the launcher was closed in between{words}, log {}", code as u32, name(&mark.log)));
        }
        None => journal::note(&mark.logs, &unnoted(&mark, ended, windows_started(), &words)),
    }
    if std::fs::read(&file).is_ok_and(|now| now == text) {
        let _ = std::fs::remove_file(file);
    }
    (code != Some(0) && (code.is_some() || kind != Kind::Unknown)).then_some(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: &str = "2026-12-27T03:17:50Z  INFO leila_gpu::host:   card memory, the system's count: the card's own in use 7643 MB of a budget of 7238 MB, the PC's shared with the card in use 1298 MB of 7437 MB";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leila-last-run-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn journal(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("launcher.log")).unwrap_or_default()
    }

    #[test]
    fn the_last_words_of_a_log_are_understood() {
        assert_eq!(card_in(&format!("{CARD}\nmore")), Some((7643, 7238)));
        assert_eq!(card_in("nothing"), None);
        assert_eq!(hint_in("a\nmemory allocation of 1310720 bytes failed\nnote: run with"), Some(Hint::Memory));
        assert_eq!(hint_in("refused error=\"(os error 1455)\"\nlast"), Some(Hint::Memory));
        assert_eq!(hint_in("ERROR host GPU device removed after a submission of 3 lists"), Some(Hint::Card));
        assert_eq!(hint_in("thread 'main' panicked at src/x.rs:1"), Some(Hint::Engine));
        assert_eq!(hint_in(&format!("thread 'x' panicked at src/x.rs:1\n{}", "a line\n".repeat(20))), None);
        assert_eq!(hint_in(CARD), None);
        assert_eq!(hint_in(&format!("device removed\n{}", "a line\n".repeat(80))), None);
    }

    #[test]
    fn a_game_that_ended_while_the_launcher_was_closed_gets_its_line() {
        let dir = folder("closed");
        let log = dir.join("game-1.log");
        std::fs::write(&log, format!("{CARD}\nleila_gpu::pager: stre")).unwrap();
        let open = Open::at(&dir, 4_000_001, Path::new("leila.exe"), &log, &dir, &Around::default());
        std::mem::forget(open);
        assert_eq!(settle_in(&dir, |_| None), None);
        let text = journal(&dir);
        assert!(text.contains("game ended without a note, last sign of life 20") && text.contains("card memory 7643 of 7238 MB") && text.trim_end().ends_with("log game-1.log"), "{text}");
        assert!(!dir.join(FILE).exists());
        assert_eq!(settle_in(&dir, |_| panic!("asked twice")), None);
        assert_eq!(journal(&dir), text);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_game_that_still_runs_is_waited_for() {
        let dir = folder("runs");
        let log = dir.join("game-2.log");
        std::fs::write(&log, "memory allocation of 5 bytes failed\n").unwrap();
        let mut child = std::process::Command::new(crate::shell::system32("cmd.exe")).args(["/c", "ping -n 2 127.0.0.1 >nul & exit 5"]).spawn().unwrap();
        std::mem::forget(Open::at(&dir, child.id(), Path::new("leila.exe"), &log, &dir, &Around::default()));
        assert_eq!(settle_in(&dir, |_| None), Some(Kind::Memory));
        child.wait().unwrap();
        let text = journal(&dir);
        assert!(text.contains("game ended, code 0x00000005, after ") && text.contains("the launcher was closed in between, its log says: the PC ran out of memory"), "{text}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_reason_of_the_last_end_comes_from_its_own_record() {
        let dir = folder("reason");
        let around = Around { data: dir.join("data"), game: None, mods: vec!["Trainer.asi".into()] };
        std::fs::create_dir_all(dir.join("data/7952987A")).unwrap();
        let record = |at: u64, module: &str| format!("unix time {at}, process 4000002\nleila: unhandled exception 0xc0000005 at {module}+0x10\n\n");
        let log = dir.join("game-3.log");
        std::fs::write(&log, "a line\n").unwrap();
        std::fs::write(reason::file(&around.data), record(now() - 5000, "trainer.asi")).unwrap();
        std::mem::forget(Open::at(&dir, 4_000_002, Path::new("leila.exe"), &log, &dir, &around));
        assert_eq!(settle_in(&dir, |_| None), None, "an old record says nothing");
        std::mem::forget(Open::at(&dir, 4_000_002, Path::new("leila.exe"), &log, &dir, &around));
        std::fs::write(reason::file(&around.data), record(now() - 5000, "nvwgf2umx.dll") + &record(now(), "trainer.asi")).unwrap();
        assert_eq!(settle_in(&dir, |_| None), Some(Kind::Mod("Trainer.asi".into())));
        assert!(journal(&dir).trim_end().ends_with(", reason: it happened inside a mod, log game-3.log"));
        std::fs::write(dir.join(FILE), r#"{"pid":4000002,"born":1,"began":0,"log":"none.log","logs":"","exe":"leila.exe"}"#).unwrap();
        assert!(serde_json::from_slice::<Mark>(&std::fs::read(dir.join(FILE)).unwrap()).is_ok(), "a mark of an older version is read");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_last_end_counts_as_bad() {
        assert!(!badly_ended("") && !badly_ended("a  game ended, code 0xC0000005, after 9 s\nb  game ended, code 0x00000000, after 9 s\n"));
        assert!(badly_ended("a  game ended, code 0x00000000, after 9 s\nb  game ended, code 0xC0000005, after 9 s, log x\nb  start\n"));
        assert!(!badly_ended("a  game ended without a note, last sign of life x, log y") && badly_ended("a  game ended without a note, x, reason: y, log z"));
    }

    #[test]
    fn a_noted_end_leaves_no_mark() {
        let dir = folder("noted");
        drop(Open::at(&dir, std::process::id(), Path::new("leila.exe"), &dir.join("x.log"), &dir, &Around::default()));
        assert_eq!(settle_in(&dir, |_| panic!("no mark")), None);
        std::fs::write(dir.join(FILE), "broken").unwrap();
        assert_eq!(settle_in(&dir, |_| panic!("no mark")), None);
        assert!(!dir.join(FILE).exists() && journal(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn another_program_with_the_same_number_is_not_the_game() {
        let dir = folder("number");
        let mark = Mark { pid: std::process::id(), born: 1, began: 0, log: dir.join("none.log"), logs: dir.clone(), exe: "leila.exe".into(), around: Around::default() };
        std::fs::write(dir.join(FILE), serde_json::to_vec(&mark).unwrap()).unwrap();
        assert_eq!(settle_in(&dir, |_| None), None);
        assert!(journal(&dir).contains("game ended without a note, no log, log none.log"));
        assert!(unnoted(&mark, Some(100), 200, "").contains("100 s after the start, Windows was started again since"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn silence_is_told_once_and_its_end_too() {
        let mut watch = Watch::new(Path::new("none.log"));
        let began = watch.grew;
        let after = |s| began + Duration::from_secs(s);
        assert_eq!(watch.seen(10, after(5)), None);
        assert_eq!(watch.seen(10, after(60)), None);
        assert!(watch.seen(10, after(65)).unwrap().contains("silent for 60 s"));
        assert_eq!(watch.seen(10, after(90)), None);
        assert!(watch.seen(11, after(100)).unwrap().contains("silent for 95 s"));
        assert_eq!(watch.seen(11, after(110)), None);
    }
}
