use std::ffi::c_void;
use std::path::Path;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(16);

pub(crate) const RUNNING: &str = "The game is already running.";

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(file: isize, attributes: *const c_void, protect: u32, high: u32, low: u32, name: *const u16) -> isize;
    fn MapViewOfFile(mapping: isize, access: u32, high: u32, low: u32, bytes: usize) -> *mut u32;
    fn UnmapViewOfFile(at: *const u32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(each: extern "system" fn(isize, isize) -> i32, with: isize) -> i32;
    fn GetWindowThreadProcessId(window: isize, process: *mut u32) -> u32;
    fn IsWindowVisible(window: isize) -> i32;
    fn IsIconic(window: isize) -> i32;
    fn ShowWindow(window: isize, how: i32) -> i32;
    fn SetForegroundWindow(window: isize) -> i32;
}

fn name(saves: &Path) -> String {
    let full = std::fs::canonicalize(saves).or_else(|_| std::path::absolute(saves)).unwrap_or_else(|_| saves.to_owned());
    let text = full.to_string_lossy().replace('/', "\\").to_lowercase();
    let text = text.trim_start_matches("\\\\?\\").trim_end_matches('\\');
    format!("Local\\Leila.saves.{}", &blake3::hash(text.as_bytes()).to_hex()[..32])
}

enum Held {
    Ours(isize),
    Other(u32),
    Refused(u32),
}

fn hold(name: &str) -> Held {
    const READ_WRITE: u32 = 4;
    const MAP_READ_WRITE: u32 = 6;
    const EXISTS: u32 = 183;
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe {
        SetLastError(0);
        let memory = CreateFileMappingW(-1, std::ptr::null(), READ_WRITE, 0, 4, wide.as_ptr());
        let error = GetLastError();
        if memory == 0 {
            return Held::Refused(error);
        }
        let view = MapViewOfFile(memory, MAP_READ_WRITE, 0, 0, 4);
        if error == EXISTS {
            let process = if view.is_null() { 0 } else { view.read_volatile() };
            UnmapViewOfFile(view);
            CloseHandle(memory);
            return Held::Other(process);
        }
        if !view.is_null() {
            view.write_volatile(std::process::id());
            UnmapViewOfFile(view);
        }
        Held::Ours(memory)
    }
}

fn window_of(process: u32) -> Option<isize> {
    extern "system" fn each(window: isize, with: isize) -> i32 {
        let (process, found) = unsafe { &mut *(with as *mut (u32, Option<isize>)) };
        let mut of = 0;
        unsafe { GetWindowThreadProcessId(window, &mut of) };
        if of != *process || unsafe { IsWindowVisible(window) } == 0 {
            return 1;
        }
        *found = Some(window);
        0
    }
    let mut look = (process, None);
    if process != 0 {
        unsafe { EnumWindows(each, &raw mut look as isize) };
    }
    look.1
}

fn to_the_front(window: isize) {
    const RESTORE: i32 = 9;
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindow(window, RESTORE);
        }
        SetForegroundWindow(window);
    }
}

#[derive(Debug, PartialEq)]
enum Start {
    Play,
    Leave,
}

fn start(patience: Duration, mut hold: impl FnMut() -> Held, window: impl Fn(u32) -> Option<isize>, front: impl Fn(isize)) -> Start {
    let from = Instant::now();
    loop {
        match hold() {
            Held::Ours(_) => return Start::Play,
            Held::Refused(error) => {
                tracing::warn!(error, "one game: could not see whether the game runs already; going on");
                return Start::Play;
            }
            Held::Other(process) => {
                if let Some(window) = window(process) {
                    front(window);
                    return Start::Leave;
                }
                if from.elapsed() >= patience {
                    return Start::Leave;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100).min(patience));
    }
}

pub(crate) fn only(saves: &Path) -> Result<(), &'static str> {
    let name = name(saves);
    match start(PATIENCE, || hold(&name), window_of, to_the_front) {
        Start::Play => Ok(()),
        Start::Leave => {
            tracing::warn!("one game: another one has this folder of saves");
            Err(RUNNING)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const SHORT: Duration = Duration::from_millis(5);

    #[test]
    fn a_folder_has_one_name() {
        let folder = std::env::temp_dir().join(format!("one-game-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("Saves")).unwrap();
        let one = name(&folder.join("Saves"));
        assert_eq!(name(&folder.join("SAVES")), one);
        assert_eq!(name(&folder.join("Saves").join("..").join("saves")), one);
        assert_eq!(name(Path::new(&format!("{}/Saves/", folder.display()))), one);
        assert_ne!(name(&folder), one);
        assert!(one.len() < 100 && one.matches('\\').count() == 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_second_start_leaves_or_waits() {
        let (fronted, asks) = (Cell::new(0), Cell::new(0));
        let front = |window| fronted.set(window);
        assert_eq!(start(SHORT, || Held::Ours(1), |_| panic!(), front), Start::Play);
        assert_eq!(start(SHORT, || Held::Refused(5), |_| panic!(), front), Start::Play);
        assert_eq!(start(SHORT, || Held::Other(7), |p| (p == 7).then_some(99), front), Start::Leave);
        assert_eq!(fronted.replace(0), 99);
        assert_eq!(start(SHORT, || Held::Other(7), |_| None, front), Start::Leave);
        assert_eq!(fronted.get(), 0);
        let ends = || {
            asks.set(asks.get() + 1);
            if asks.get() < 3 { Held::Other(7) } else { Held::Ours(1) }
        };
        assert_eq!(start(PATIENCE, ends, |_| None, front), Start::Play);
    }

    const CHILD: &str = "LEILA_TEST_ONE_GAME";

    #[test]
    fn holder() {
        let Ok(name) = std::env::var(CHILD) else { return };
        assert!(matches!(hold(&name), Held::Ours(_)));
        println!("held");
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn a_first_start_ended_by_force_leaves_nothing_behind() {
        use std::io::BufRead;
        let name = format!("Local\\Leila.saves.test-{}", std::process::id());
        let mut first = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "one_game::tests::holder", "--nocapture"])
            .env(CHILD, &name)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(first.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().contains("held")));
        assert!(matches!(hold(&name), Held::Other(process) if process == first.id()));
        first.kill().unwrap();
        first.wait().unwrap();
        let Held::Ours(ours) = hold(&name) else { panic!("still held") };
        assert!(matches!(hold(&name), Held::Other(process) if process == std::process::id()));
        unsafe { CloseHandle(ours) };
    }
}
