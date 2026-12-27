use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const GET_COLOR: i32 = 9;
const SET_COLOR: i32 = 10;
const GET_COLOR_24H2: i32 = 15;
const SET_HDR_24H2: i32 = 16;
const MODE_HDR: i32 = 2;
const SWITCH_TIME: Duration = Duration::from_secs(3);
const LOOK_EVERY: Duration = Duration::from_millis(500);
const LOOKS_BEFORE: u32 = 4;
const TRY_AGAIN: Duration = Duration::from_secs(2);

struct Screen {
    adapter: LUID,
    id: u32,
    name: String,
    desktop: String,
    main: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct State {
    can: Option<bool>,
    on: bool,
}

#[repr(C)]
#[derive(Default)]
struct Color {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
    encoding: i32,
    bits: u32,
    mode: i32,
}

#[repr(C)]
struct Switch {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
}

fn header(kind: i32, size: usize, screen: (LUID, u32)) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(kind), size: size as u32, adapterId: screen.0, id: screen.1 }
}

fn name(target: (LUID, u32)) -> Option<String> {
    let size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>();
    let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME { header: header(DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME.0, size, target), ..Default::default() };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } != 0 {
        return None;
    }
    text(&info.monitorDevicePath)
}

fn text(wide: &[u16]) -> Option<String> {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    (end > 0).then(|| String::from_utf16_lossy(&wide[..end]))
}

fn desktop(source: (LUID, u32)) -> Option<String> {
    let size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>();
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME { header: header(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME.0, size, source), ..Default::default() };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } != 0 {
        return None;
    }
    text(&info.viewGdiDeviceName)
}

fn screens() -> Vec<Screen> {
    let (mut paths, mut modes) = (Vec::new(), Vec::new());
    for _ in 0..3 {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) } != ERROR_SUCCESS {
            return Vec::new();
        }
        paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let asked = unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut path_count, paths.as_mut_ptr(), &mut mode_count, modes.as_mut_ptr(), None)
        };
        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        if asked == ERROR_SUCCESS {
            break;
        }
        paths.clear();
        if asked != ERROR_INSUFFICIENT_BUFFER {
            break;
        }
    }
    paths
        .iter()
        .filter_map(|path| {
            let target = (path.targetInfo.adapterId, path.targetInfo.id);
            let mode = modes.get(unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize);
            let main = mode.is_some_and(|m| {
                let at = unsafe { m.Anonymous.sourceMode.position };
                (at.x, at.y) == (0, 0)
            });
            let desktop = desktop((path.sourceInfo.adapterId, path.sourceInfo.id)).unwrap_or_default();
            Some(Screen { adapter: target.0, id: target.1, name: name(target)?, desktop, main })
        })
        .collect()
}

fn read_24h2(value: u32, mode: i32) -> State {
    State { can: Some(value & 1 << 4 != 0), on: mode == MODE_HDR }
}

fn read_older(value: u32) -> State {
    let wide_color_only = value & 1 << 2 != 0;
    State { can: if wide_color_only { None } else { Some(value & 1 != 0) }, on: value & 1 << 1 != 0 && !wide_color_only }
}

fn color(screen: &Screen, kind: i32, size: usize) -> Option<Color> {
    let mut info = Color { header: header(kind, size, (screen.adapter, screen.id)), ..Default::default() };
    (unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0).then_some(info)
}

fn state(screen: &Screen) -> Option<(State, bool)> {
    let size = std::mem::size_of::<Color>();
    if let Some(info) = color(screen, GET_COLOR_24H2, size) {
        return Some((read_24h2(info.value, info.mode), true));
    }
    let info = color(screen, GET_COLOR, size - std::mem::size_of::<i32>())?;
    Some((read_older(info.value), false))
}

fn switch(screen: &Screen, newer: bool, on: bool) -> bool {
    let kind = if newer { SET_HDR_24H2 } else { SET_COLOR };
    let ask = Switch { header: header(kind, std::mem::size_of::<Switch>(), (screen.adapter, screen.id)), value: on.into() };
    unsafe { DisplayConfigSetDeviceInfo(&ask.header) == 0 }
}

fn any(can: &[Option<bool>]) -> Option<bool> {
    if can.contains(&Some(true)) {
        return Some(true);
    }
    if can.is_empty() || can.contains(&None) { None } else { Some(false) }
}

pub fn supported() -> Option<bool> {
    any(&screens().iter().map(|s| state(s)?.0.can).collect::<Vec<_>>())
}

fn pick(all: &[(bool, State)]) -> Option<usize> {
    let main = all.iter().position(|(main, s)| *main && (s.on || s.can != Some(false)));
    if main.is_some() || all.iter().any(|(_, s)| s.on) {
        return main.filter(|i| !all[*i].1.on);
    }
    all.iter().position(|(_, s)| s.can == Some(true))
}

fn one() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn marker(folder: &Path) -> PathBuf {
    folder.join("hdr.on")
}

fn kept(folder: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(marker(folder)).unwrap_or_default();
    text.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()
}

fn keep(folder: &Path, names: &[String]) -> bool {
    if names.is_empty() {
        return std::fs::remove_file(marker(folder)).is_ok();
    }
    std::fs::write(marker(folder), names.iter().map(|n| format!("{n}\n")).collect::<String>()).is_ok()
}

fn within(time: Duration, done: impl Fn() -> bool) -> bool {
    let began = Instant::now();
    loop {
        if done() {
            return true;
        }
        if began.elapsed() >= time {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn switch_on(folder: &Path, screen: &Screen, newer: bool) {
    let mut names = kept(folder);
    let new = !names.contains(&screen.name);
    if new {
        names.push(screen.name.clone());
        if !keep(folder, &names) {
            return;
        }
    }
    if switch(screen, newer, true) {
        within(SWITCH_TIME, || state(screen).is_some_and(|(s, _)| s.on));
    } else if new {
        names.pop();
        keep(folder, &names);
    }
}

fn switch_off(screen: &Screen) -> bool {
    state(screen).is_some_and(|(_, newer)| switch(screen, newer, false))
        && within(Duration::from_secs(1), || state(screen).is_some_and(|(s, _)| !s.on))
}

fn put_back(folder: &Path, time: Duration) {
    if !pending(folder) {
        return;
    }
    within(time, || {
        let now = screens();
        let mut names = kept(folder);
        let before = names.len();
        names.retain(|name| !now.iter().find(|s| s.name == *name).is_some_and(switch_off));
        if names.len() < before {
            keep(folder, &names);
        }
        names.is_empty()
    });
}

pub fn pending(folder: &Path) -> bool {
    !kept(folder).is_empty()
}

pub fn watch(folder: PathBuf, playing: impl Fn() -> bool + Send + 'static) {
    std::thread::spawn(move || loop {
        if pending(&folder) {
            let _turn = one();
            if !playing() {
                put_back(&folder, Duration::ZERO);
            }
        }
        std::thread::sleep(TRY_AGAIN);
    });
}

pub struct Restore {
    folder: PathBuf,
    over: Arc<AtomicBool>,
    follower: Option<JoinHandle<()>>,
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.over.store(true, Ordering::SeqCst);
        if let Some(follower) = self.follower.take() {
            let _ = follower.join();
        }
        let _turn = one();
        put_back(&self.folder, SWITCH_TIME);
    }
}

pub fn turn_on(folder: &Path, game: &Path) -> Restore {
    {
        let _turn = one();
        let all: Vec<(Screen, (State, bool))> = screens().into_iter().filter_map(|s| state(&s).map(|now| (s, now))).collect();
        if let Some(i) = pick(&all.iter().map(|(s, (now, _))| (s.main, *now)).collect::<Vec<_>>()) {
            switch_on(folder, &all[i].0, all[i].1 .1);
        }
    }
    let over = Arc::new(AtomicBool::new(false));
    let (place, exe, stop) = (folder.to_owned(), game.to_owned(), over.clone());
    let follower = std::thread::spawn(move || follow(&place, &exe, &stop));
    Restore { folder: folder.to_owned(), over, follower: Some(follower) }
}

struct Follow {
    seen: isize,
    looks: u32,
    done: isize,
}

impl Follow {
    fn look(&mut self, monitor: isize) -> bool {
        self.looks = if monitor == self.seen { self.looks + 1 } else { 1 };
        self.seen = monitor;
        let settled = self.looks >= LOOKS_BEFORE && monitor != self.done;
        if settled {
            self.done = monitor;
        }
        settled
    }
}

fn follow(folder: &Path, game: &Path, over: &AtomicBool) {
    let (mut follow, mut known) = (Follow { seen: 0, looks: 0, done: 0 }, (0, false));
    while !over.load(Ordering::SeqCst) {
        std::thread::sleep(LOOK_EVERY);
        let Some((monitor, desktop)) = game_screen(game, &mut known) else { continue };
        if !follow.look(monitor) {
            continue;
        }
        let _turn = one();
        let Some(screen) = screens().into_iter().find(|s| s.desktop == desktop) else { continue };
        if let Some((State { can: Some(true), on: false }, newer)) = state(&screen) {
            switch_on(folder, &screen, newer);
        }
    }
}

fn game_screen(game: &Path, known: &mut (u32, bool)) -> Option<(isize, String)> {
    let mut pid = 0;
    let window = unsafe { GetForegroundWindow() };
    if window.is_invalid() || unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) } == 0 {
        return None;
    }
    if known.0 != pid {
        *known = (pid, crate::launch::runs(pid, game));
    }
    if !known.1 {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let read = unsafe { GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool();
    Some((monitor.0 as isize, text(&info.szDevice)?)).filter(|_| read)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answers_have_the_sizes_windows_expects() {
        assert_eq!((std::mem::size_of::<Color>(), std::mem::size_of::<Switch>()), (36, 24));
    }

    #[test]
    fn hdr_is_told_apart_from_wide_color() {
        assert_eq!(read_24h2(0b01_0001, 0), State { can: Some(true), on: false });
        assert_eq!(read_24h2(0b11_0011, 2), State { can: Some(true), on: true });
        assert_eq!(read_24h2(0b1100_0011, 1), State { can: Some(false), on: false });
        assert_eq!(read_older(0b01), State { can: Some(true), on: false });
        assert_eq!(read_older(0b11), State { can: Some(true), on: true });
        assert_eq!(read_older(0b111), State { can: None, on: false });
        assert_eq!(read_older(0), State { can: Some(false), on: false });
    }

    #[test]
    fn a_marker_for_a_screen_that_is_gone_waits_for_it() {
        let dir = std::env::temp_dir().join(format!("leila-hdr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        put_back(&dir, Duration::ZERO);
        assert!(!pending(&dir) && !marker(&dir).exists());
        let names = ["no such screen".to_string(), "nor this one".to_string()];
        assert!(keep(&dir, &names));
        put_back(&dir, Duration::ZERO);
        assert_eq!(kept(&dir), names);
        std::fs::write(marker(&dir), "an older entry").unwrap();
        assert_eq!(kept(&dir), ["an older entry"]);
        assert!(keep(&dir, &[]) && !marker(&dir).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hdr_left_on_is_looked_after_until_it_is_off() {
        let dir = std::env::temp_dir().join(format!("leila-hdr-later-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tell, asked) = std::sync::mpsc::channel();
        let mut games = [true, false].into_iter();
        let games = Mutex::new(move || games.next().unwrap_or(false));
        watch(dir.clone(), move || {
            let _ = tell.send(());
            games.lock().unwrap()()
        });
        assert!(asked.recv_timeout(Duration::from_millis(200)).is_err());
        keep(&dir, &["no such screen".into()]);
        for _ in 0..3 {
            asked.recv_timeout(Duration::from_secs(20)).unwrap();
        }
        assert!(pending(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_main_screen_goes_first_and_another_one_only_without_it() {
        let s = |can, on| State { can, on };
        let (yes, no, on, unknown) = (s(Some(true), false), s(Some(false), false), s(Some(true), true), s(None, false));
        assert_eq!(pick(&[(false, yes), (true, yes)]), Some(1));
        assert_eq!(pick(&[(false, on), (true, yes)]), Some(1));
        assert_eq!(pick(&[(false, yes), (true, on)]), None);
        assert_eq!(pick(&[(true, no), (false, no), (false, yes)]), Some(2));
        assert_eq!(pick(&[(true, no), (false, on), (false, yes)]), None);
        assert_eq!(pick(&[(true, unknown), (false, yes)]), Some(0));
        assert_eq!(pick(&[(true, no), (false, unknown)]), None);
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn one_screen_with_hdr_is_enough_for_the_switch() {
        assert_eq!(any(&[Some(false), Some(true), None]), Some(true));
        assert_eq!(any(&[Some(false), Some(false)]), Some(false));
        assert_eq!(any(&[Some(false), None]), None);
        assert_eq!(any(&[]), None);
    }

    #[test]
    fn a_screen_counts_once_the_window_has_stayed_on_it() {
        let mut f = Follow { seen: 0, looks: 0, done: 0 };
        let mut looks = |monitor, times| (0..times).filter(|_| f.look(monitor)).count();
        assert_eq!(looks(1, 3), 0);
        assert_eq!(looks(1, 10), 1);
        assert_eq!(looks(2, 2), 0);
        assert_eq!(looks(1, 10), 0);
        assert_eq!(looks(2, 10), 1);
    }

    #[test]
    fn reading_the_screens_changes_nothing() {
        let first: Vec<_> = screens().iter().map(|s| (s.name.clone(), s.main, state(s).map(|s| s.0))).collect();
        let second: Vec<_> = screens().iter().map(|s| (s.name.clone(), s.main, state(s).map(|s| s.0))).collect();
        assert_eq!(first, second);
        assert!(first.iter().filter(|s| s.1).count() <= 1 || first.len() > 1);
    }
}
