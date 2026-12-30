use crate::last_run::{self, Hint};
use regex::Regex;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const TAIL: u64 = 512 << 10;
const NEAR: u64 = 120;
const SOON: u64 = 15;
const IMAGE: &str = "leila-image-b99f876b74d4a77f";
const WAITED: &[u64] = &[0x23c_f683, 0x221_5c35];
const READS: &[u64] = &[0x3e4_2541, 0x223_7178, 0x223_7320];
const FRAMES: &[&str] = &["sl.dlss_g.dll", "nvngx_dlssg.dll", "libxess_fg.dll", "amd_fidelityfx_framegeneration_dx12.dll"];
const DRIVERS: &[&str] = &["nvgpucomp64.dll", "nvwgf2umx.dll", "amdxc64.dll", "amdxx64.dll", "igd12umd64.dll", "igc64.dll"];

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Card,
    Memory,
    Game(Vec<&'static str>),
    Load,
    Waited,
    Mod(String),
    Frames,
    Driver,
    Ours,
    Unknown,
}

pub struct Run<'a> {
    pub data: &'a Path,
    pub game: Option<&'a Path>,
    pub mods: &'a [String],
    pub log: &'a Path,
    pub pid: u32,
    pub began: u64,
    pub ended: u64,
}

impl Kind {
    pub fn code(&self) -> &'static str {
        match self {
            Kind::Card | Kind::Driver => "driver",
            Kind::Memory => "memory",
            Kind::Game(_) => "game-files",
            Kind::Load => "files",
            Kind::Waited => "waited",
            Kind::Mod(_) => "mod",
            Kind::Frames => "frames",
            Kind::Ours => "ours",
            Kind::Unknown => "closed",
        }
    }

    pub fn note(&self) -> &'static str {
        match self {
            Kind::Card => "the graphics card stopped answering",
            Kind::Memory => "the PC ran out of memory",
            Kind::Game(_) => "game files are missing",
            Kind::Load => "a file could not be loaded",
            Kind::Waited => "the game waited too long and closed itself",
            Kind::Mod(_) => "it happened inside a mod",
            Kind::Frames => "it happened inside the frame generation",
            Kind::Driver => "it happened inside the graphics driver",
            Kind::Ours => "an error of the engine",
            Kind::Unknown => "not known",
        }
    }

    pub fn stopped(&self, starting: bool) -> String {
        let when = if starting { "while starting" } else { "while you were playing" };
        match self {
            Kind::Card => format!("The graphics driver stopped, so the game closed {when}. Update the graphics driver. If it happens again, pick a lighter preset."),
            Kind::Memory => format!("The PC ran out of memory, so the game closed {when}. Close other programs, then press Check this PC and look at the page file."),
            Kind::Game(missing) => format!("The game could not read all of its files, so it closed {when}. {}", crate::folders::missing_text(missing)),
            Kind::Load => format!("Windows could not load a file the game needs, so it closed {when}. Press Check this PC and fix what it finds."),
            Kind::Waited => format!("The game waited too long for something to load, so it closed itself {when}. Try again. Settings has a switch that lets it wait longer."),
            Kind::Mod(name) => format!("The game stopped inside a mod {when}. The mod is {name}. Turn it off in the Workshop, then try again."),
            Kind::Frames => format!("The game stopped inside the frame generation {when}. Pick another kind of frame generation, or turn it off."),
            Kind::Driver => format!("The game stopped inside the graphics driver {when}. Update the graphics driver, then try again."),
            Kind::Ours => format!("The game stopped because of an error in Leila {when}. Try again. If it happens again, press Report a problem and send us the file."),
            Kind::Unknown => format!("The game stopped {when}. Try again. If it happens again, press Report a problem and send us the file."),
        }
    }

    pub fn last_time(&self) -> (&'static str, String) {
        match self {
            Kind::Card => ("The graphics card stopped the last game", "Restart the PC. If it happens again, install the newest graphics driver and pick lighter settings.".into()),
            Kind::Memory => ("The last game ran out of memory", "Close other programs before you play. Check this PC shows whether Windows has enough room for its page file.".into()),
            Kind::Game(missing) => ("The last game could not read all of its files", crate::folders::missing_text(missing)),
            Kind::Load => ("Windows could not load a file the last game needed", "Press Check this PC and fix what it finds.".into()),
            Kind::Waited => ("The last game waited too long and closed itself", "Something took too long to load. Settings has a switch that lets it wait longer.".into()),
            Kind::Mod(name) => ("The last game stopped inside a mod", format!("The mod is {name}. Turn it off in the Workshop, then try again.")),
            Kind::Frames => ("The last game stopped inside the frame generation", "Pick another kind of frame generation, or turn it off.".into()),
            Kind::Driver => ("The last game stopped inside the graphics driver", "Update the graphics driver, then try again.".into()),
            Kind::Ours => ("The last game closed because of an error", "Start it again. If it happens again, press Report a problem and send us the file.".into()),
            Kind::Unknown => ("The last game stopped", "Start it again. If it happens again, press Report a problem and send us the file.".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub at: u64,
    pub pid: u32,
    pub text: String,
}

pub fn file(data: &Path) -> PathBuf {
    crate::share::title_dir(data).unwrap_or_else(|_| data.join("7952987A")).join("crashes.log")
}

pub fn records(file: &Path) -> Vec<Record> {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(file)?;
        let from = f.metadata()?.len().saturating_sub(TAIL);
        f.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        f.take(TAIL).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().map(|b| parse(&String::from_utf8_lossy(&b))).unwrap_or_default()
}

fn head(line: &str) -> Option<(u64, u32)> {
    let (at, pid) = line.trim_end().strip_prefix("unix time ")?.split_once(", process ")?;
    Some((at.parse().ok()?, pid.parse().ok()?))
}

fn parse(text: &str) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    for line in text.lines() {
        if let Some((at, pid)) = head(line) {
            out.push(Record { at, pid, text: String::new() });
        } else if let Some(last) = out.last_mut() {
            last.text.push_str(line);
            last.text.push('\n');
        }
    }
    out
}

pub fn of_run<'a>(records: &'a [Record], pid: u32, began: u64, ended: u64) -> Vec<&'a Record> {
    records.iter().filter(|r| r.at >= began && r.at <= ended + SOON && (r.pid == pid || r.at + NEAR >= ended)).collect()
}

fn place(text: &str) -> Option<(String, u64)> {
    static FORM: OnceLock<Regex> = OnceLock::new();
    let form = FORM.get_or_init(|| Regex::new(r"^leila: unhandled exception 0x[0-9a-f]+ at (.+?)\+0x([0-9a-f]+)").unwrap());
    let found = form.captures(text)?;
    Some((found[1].to_ascii_lowercase(), u64::from_str_radix(&found[2], 16).ok()?))
}

fn by_exit(exit: Option<i32>) -> Option<Kind> {
    match exit? as u32 {
        0x887A_0005 | 0x887A_0006 | 0x887A_0007 | 0x887A_0020 => Some(Kind::Card),
        0xC000_0017 | 0xC000_009A | 0xC000_012D | 0x8007_000E => Some(Kind::Memory),
        0xC000_0135 | 0xC000_0139 | 0xC000_007B | 0xC000_0142 => Some(Kind::Load),
        _ => None,
    }
}

pub fn find(exit: Option<i32>, run: &Run) -> Kind {
    let all = records(&file(run.data));
    let missing = || run.game.map(crate::folders::missing_files).unwrap_or_default();
    judge(exit, &of_run(&all, run.pid, run.began, run.ended), run.ended, last_run::last_words(run.log).1, run.mods, missing)
}

fn judge(exit: Option<i32>, records: &[&Record], ended: u64, hint: Option<Hint>, mods: &[String], missing: impl Fn() -> Vec<&'static str>) -> Kind {
    let code = by_exit(exit);
    let late = |r: &&&Record| r.at + SOON >= ended;
    if code == Some(Kind::Card) || hint == Some(Hint::Card) || records.iter().any(|r| r.text.contains("host GPU device removed")) {
        return Kind::Card;
    }
    if code == Some(Kind::Memory) || hint == Some(Hint::Memory) || records.iter().filter(late).any(|r| r.text.starts_with("leila: Windows commit limit reached")) {
        return Kind::Memory;
    }
    if let Some(code) = code {
        return code;
    }
    if let Some((module, at)) = records.iter().rev().find_map(|r| place(&r.text)) {
        if module.starts_with(IMAGE) {
            if READS.contains(&at) {
                let missing = missing();
                if !missing.is_empty() {
                    return Kind::Game(missing);
                }
            }
            return if WAITED.contains(&at) { Kind::Waited } else { Kind::Unknown };
        }
        return match module.as_str() {
            m if mods.iter().any(|n| n.eq_ignore_ascii_case(m)) => Kind::Mod(mods.iter().find(|n| n.eq_ignore_ascii_case(m)).unwrap().clone()),
            m if FRAMES.contains(&m) => Kind::Frames,
            m if DRIVERS.contains(&m) => Kind::Driver,
            "leila.exe" => Kind::Ours,
            _ => Kind::Unknown,
        };
    }
    if hint == Some(Hint::Engine) || records.iter().filter(late).any(|r| r.text.starts_with("leila: panic on thread")) {
        return Kind::Ours;
    }
    Kind::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDED: u64 = 10_000;

    fn crash(at: &str) -> String {
        format!("leila: unhandled exception 0xc0000005 at {at}\n  rax 0x0\n")
    }

    fn at(when: u64, text: &str) -> Vec<Record> {
        vec![Record { at: when, pid: 7, text: text.into() }]
    }

    fn say(exit: i32, records: &[Record], hint: Option<Hint>, missing: &[&'static str]) -> Kind {
        judge(Some(exit), &of_run(records, 7, 9_000, ENDED), ENDED, hint, &["Trainer.asi".to_string()], || missing.to_vec())
    }

    fn image(place: &str) -> Vec<Record> {
        at(ENDED - 3, &crash(&format!("{IMAGE}.dll+{place}")))
    }

    #[test]
    fn each_reason_comes_from_a_place_that_is_known() {
        let bad = 0xC000_0005_u32 as i32;
        assert_eq!(say(bad, &image("0x23cf683"), None, &[]), Kind::Waited);
        assert_eq!(say(bad, &image("0x2215c35"), None, &[]), Kind::Waited);
        assert_eq!(say(bad, &image("0x3e42541"), None, &["appdata0.rpf"]), Kind::Game(vec!["appdata0.rpf"]));
        assert_eq!(say(bad, &image("0x3e42541"), None, &[]), Kind::Unknown, "the files are there, so they are not blamed");
        assert_eq!(say(bad, &image("0x1ce6e13"), None, &["appdata0.rpf"]), Kind::Unknown);
        for (module, kind) in [
            ("trainer.asi+0x10", Kind::Mod("Trainer.asi".into())),
            ("other.asi+0x10", Kind::Unknown),
            ("nvngx_dlssg.dll+0x10", Kind::Frames),
            ("nvwgf2umx.dll+0x10", Kind::Driver),
            ("leila.exe+0x10", Kind::Ours),
            ("ntdll.dll+0x10", Kind::Unknown),
            ("leila-image-0000000000000000.dll+0x23cf683", Kind::Unknown),
        ] {
            assert_eq!(say(bad, &at(ENDED - 1, &crash(module)), None, &[]), kind, "{module}");
        }
        assert_eq!(say(3, &at(ENDED - 1, "leila: panic on thread main: x\n"), None, &[]), Kind::Ours);
        assert_eq!(say(3, &at(ENDED - 200, "leila: panic on thread main: x\n"), None, &[]), Kind::Unknown);
        assert_eq!(say(bad, &[], None, &[]), Kind::Unknown);
    }

    #[test]
    fn the_card_and_the_memory_come_first() {
        let place = crash("trainer.asi+0x10");
        let both = |text: &str| vec![at(ENDED - 5, text).remove(0), at(ENDED - 1, &place).remove(0)];
        assert_eq!(say(3, &both("leila: host GPU failure: host GPU device removed (0x887A0006)\n"), None, &[]), Kind::Card);
        assert_eq!(say(3, &both("leila: Windows commit limit reached while committing 65536 bytes\n"), None, &[]), Kind::Memory);
        assert_eq!(say(3, &at(ENDED - 400, "leila: Windows commit limit reached while committing 65536 bytes\n"), None, &[]), Kind::Unknown);
        assert_eq!(say(0x887A_0005_u32 as i32, &at(ENDED - 1, &place), None, &[]), Kind::Card);
        assert_eq!(say(1, &at(ENDED - 1, &place), Some(Hint::Memory), &[]), Kind::Memory);
        assert_eq!(say(0xC000_0135_u32 as i32, &[], None, &[]), Kind::Load);
    }

    #[test]
    fn records_of_other_starts_are_ignored() {
        let text = format!(
            "cut off\nunix time 8000, process 7\n{}\nunix time 9500, process 99\n{}\nunix time 9995, process 7\n{}\n",
            crash("nvngx_dlssg.dll+0x1"), crash("nvwgf2umx.dll+0x1"), crash("kernelbase.dll+0x1")
        );
        let all = parse(&text);
        assert_eq!(all.len(), 3);
        assert_eq!(of_run(&all, 7, 9_000, ENDED).iter().map(|r| r.at).collect::<Vec<_>>(), [9995]);
        assert_eq!(say(1, &all, None, &[]), Kind::Unknown);
        assert_eq!(say(1, &all[..1], None, &[]), Kind::Unknown);

        let dir = std::env::temp_dir().join(format!("leila-reason-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("7952987A")).unwrap();
        std::fs::write(file(&dir), &text).unwrap();
        let log = dir.join("game.log");
        let run = Run { data: &dir, game: None, mods: &[], log: &log, pid: 7, began: 7_000, ended: 8_001 };
        assert_eq!(find(Some(1), &run), Kind::Frames);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_reason_has_plain_words() {
        for kind in [Kind::Card, Kind::Memory, Kind::Game(vec!["appdata0.rpf"]), Kind::Load, Kind::Waited, Kind::Mod("a.asi".into()), Kind::Frames, Kind::Driver, Kind::Ours, Kind::Unknown] {
            let (title, text) = kind.last_time();
            assert!(!title.is_empty() && text.ends_with('.') && !kind.note().is_empty() && !kind.code().is_empty());
            assert!(kind.stopped(true).contains("while starting") && kind.stopped(false).contains("while you were playing"));
        }
    }
}
