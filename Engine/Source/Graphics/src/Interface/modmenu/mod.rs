
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_BACK, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F4, VK_LEFT, VK_NEXT, VK_OEM_MINUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

mod aurora;
mod plum;
pub mod music;

use aurora::View;
use music::Catalog;

pub use aurora::install_font;

pub static OPEN: AtomicBool = AtomicBool::new(false);
pub static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static FPS_TENTHS: AtomicU32 = AtomicU32::new(0);


pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Heal,
    ClearWanted,
    SetWanted(i32),
    NeverWanted(bool),
    Vehicle(u32),
    SetTime(i32, i32),
    ClockPaused(bool),
    Weather(usize),
    WeatherFreeze,
    WeatherFree,
    SavePosition,
    TeleportSaved,
    TeleportForward(i32),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub position: Option<[f32; 3]>,
    pub clock: Option<(i32, i32)>,
    pub weather: Option<String>,
    pub wanted: Option<i32>,
}

#[derive(Clone, Copy)]
pub struct Actions {
    pub ask: fn(Ask),
    pub last: fn() -> String,
    pub status: fn() -> Status,
}

pub const WEATHERS: [&str; 9] = ["Extra sunny", "Clear", "Clouds", "Overcast", "Foggy", "Rain", "Thunder", "Smog", "Windy"];

static ACTIONS: OnceLock<Actions> = OnceLock::new();

pub fn provide(actions: Actions) {
    let _ = ACTIONS.set(actions);
}

pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_MOD_MENU").is_none_or(|v| v != "0"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flag {
    NeverWanted,
    ClockPaused,
    Fps,
    Detailed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Wanted,
    Hour,
    Weather,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Readout {
    Position,
    Clock,
    Weather,
    Wanted,
    Fps,
}

#[derive(Clone, Copy)]
enum Line {
    Page(&'static str, usize),
    Do(&'static str, Ask),
    Toggle(&'static str, Flag),
    Slider(&'static str, Slider),
    Show(&'static str, Readout),
}

impl Line {
    #[cfg(test)]
    fn label(&self) -> &'static str {
        match *self {
            Line::Page(l, _) | Line::Do(l, _) | Line::Toggle(l, _) | Line::Slider(l, _) | Line::Show(l, _) => l,
        }
    }
}

const PLAYER: usize = 1;
const WORLD: usize = 2;
const MUSIC: usize = 5;
const ROWS: usize = 8;
const SHIFTED: u16 = 0x100;
const PAD_EVENT: u16 = 0x200;

const PAGES: &[(&str, &[Line])] = &[
    (
        "Leila",
        &[
            Line::Page("Player", PLAYER),
            Line::Page("World", WORLD),
            Line::Page("Info", 3),
            Line::Page("Music", MUSIC),
            Line::Page("FPS counter", 4),
        ],
    ),
    (
        "Player",
        &[
            Line::Do("Heal and armour", Ask::Heal),
            Line::Slider("Wanted level", Slider::Wanted),
            Line::Do("Clear wanted level", Ask::ClearWanted),
            Line::Toggle("Never wanted", Flag::NeverWanted),
        ],
    ),
    (
        "World",
        &[
            Line::Slider("Hour", Slider::Hour),
            Line::Do("Sunrise", Ask::SetTime(6, 0)),
            Line::Do("Noon", Ask::SetTime(12, 0)),
            Line::Do("Sunset", Ask::SetTime(19, 0)),
            Line::Do("Midnight", Ask::SetTime(0, 0)),
            Line::Toggle("Freeze time", Flag::ClockPaused),
            Line::Slider("Weather", Slider::Weather),
            Line::Do("Freeze weather", Ask::WeatherFreeze),
            Line::Do("Normal weather", Ask::WeatherFree),
        ],
    ),
    (
        "Info",
        &[
            Line::Show("Position", Readout::Position),
            Line::Show("Time", Readout::Clock),
            Line::Show("Weather", Readout::Weather),
            Line::Show("Wanted level", Readout::Wanted),
            Line::Show("Frame rate", Readout::Fps),
        ],
    ),
    ("FPS counter", &[Line::Toggle("FPS counter", Flag::Fps), Line::Toggle("Layout", Flag::Detailed)]),
    ("Music", &[]),
];

fn watched_keys() -> Vec<u16> {
    let mut watched = vec![VK_F4, 0x01, 0x02, 0xBF, VK_TAB, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_BACK, VK_DELETE, VK_PRIOR, VK_NEXT, VK_SPACE, VK_OEM_MINUS];
    watched.extend((u16::from(b'A')..=u16::from(b'Z')).chain(u16::from(b'0')..=u16::from(b'9')));
    watched
}

struct KeyScan {
    was: Vec<bool>,
    full: bool,
}

impl KeyScan {
    fn new(len: usize) -> KeyScan {
        KeyScan { was: vec![false; len], full: false }
    }

    fn scan(
        &mut self,
        watched: &[u16],
        open: bool,
        ours: bool,
        mut down: impl FnMut(u16) -> bool,
        mut pressed: impl FnMut(u16),
    ) {
        let Some(f4) = watched.iter().position(|&vk| vk == VK_F4) else { return };
        if !open {
            self.full = false;
            let now = ours && down(VK_F4);
            if now && !self.was[f4] {
                pressed(VK_F4);
            }
            self.was[f4] = now;
            return;
        }
        if !self.full {
            for (i, &vk) in watched.iter().enumerate() {
                self.was[i] = ours && down(vk);
            }
            self.full = true;
            return;
        }
        for (i, &vk) in watched.iter().enumerate() {
            let now = ours && down(vk);
            if now && !self.was[i] {
                pressed(vk);
            }
            self.was[i] = now;
        }
    }
}

fn keys() -> &'static Mutex<Vec<u16>> {
    static KEYS: OnceLock<Mutex<Vec<u16>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let _ = std::thread::Builder::new().name("leila menu keys".into()).spawn(|| {
            let watched = watched_keys();
            let mut scan = KeyScan::new(watched.len());
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let mut process = 0;
                unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
                let ours = process == std::process::id();
                let open = OPEN.load(Ordering::Relaxed);
                scan.scan(
                    &watched,
                    open,
                    ours,
                    |vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0,
                    |vk| {
                        let shift = (letter(vk) || vk == VK_TAB) && unsafe { GetAsyncKeyState(i32::from(VK_SHIFT)) } < 0;
                        keys().lock().unwrap_or_else(|e| e.into_inner()).push(if shift { vk | SHIFTED } else { vk });
                    },
                );
            }
        });
        Mutex::new(Vec::new())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_navigation_matches_screen_order() {
        let mut menu = Leila::new();
        menu.press(VK_F4, false);
        assert_eq!(menu.page, PLAYER);
        menu.press(VK_DOWN, true);
        menu.press(VK_TAB, true);
        menu.press(VK_DOWN, true);
        menu.press(VK_DOWN, true);
        assert_eq!((menu.page, menu.at), (WORLD, 2));
        menu.press(0x51, true);
        assert_eq!((menu.page, menu.at), (PLAYER, 1));
        menu.press(VK_TAB | SHIFTED, true);
        assert_eq!(menu.page, 4);
        menu.press(0x45, true);
        assert_eq!(menu.page, PLAYER);
        assert!(matches!(menu.press(VK_ESCAPE, true), Shown::Closed));
    }

    #[test]
    fn key_scan_polls_only_f4_while_closed_and_primes_on_open() {
        let watched = watched_keys();
        let mut scan = KeyScan::new(watched.len());
        let mut asked = Vec::new();
        let mut pressed = Vec::new();
        scan.scan(&watched, false, true, |vk| (asked.push(vk), true).1, |vk| pressed.push(vk));
        assert_eq!(asked, [VK_F4]);
        assert_eq!(pressed, [VK_F4]);

        asked.clear();
        scan.scan(&watched, false, true, |vk| (asked.push(vk), true).1, |vk| pressed.push(vk));
        assert_eq!(asked, [VK_F4]);
        assert!(pressed.iter().all(|&vk| vk == VK_F4) && pressed.len() == 1);

        asked.clear();
        scan.scan(
            &watched,
            true,
            true,
            |vk| (asked.push(vk), vk == VK_F4).1,
            |vk| pressed.push(vk),
        );
        assert_eq!(asked.len(), watched.len());
        assert_eq!(pressed, [VK_F4]);

        asked.clear();
        let letter_a = u16::from(b'A');
        scan.scan(
            &watched,
            true,
            true,
            |vk| (asked.push(vk), vk == letter_a).1,
            |vk| pressed.push(vk),
        );
        assert_eq!(pressed, [VK_F4, letter_a]);
        assert_eq!(asked.len(), watched.len());

        scan.scan(&watched, true, false, |_| true, |vk| pressed.push(vk));
        assert_eq!(pressed, [VK_F4, letter_a]);

        asked.clear();
        scan.scan(&watched, false, true, |vk| (asked.push(vk), false).1, |vk| pressed.push(vk));
        assert_eq!(asked, [VK_F4]);
        assert_eq!(pressed, [VK_F4, letter_a]);
    }
}

fn plain(text: &str) -> String {
    let mut s: String = text.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '-' }).collect();
    s.get_mut(..1).map(str::make_ascii_uppercase);
    s
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Same,
    Open,
    Closed,
}

pub(crate) struct Leila {
    page: usize,
    at: usize,
    back: Vec<(usize, usize)>,
    focus: [usize; 6],
    never_wanted: bool,
    clock_paused: bool,
    wanted: i32,
    hour: i32,
    weather: usize,
    said: (String, Option<Instant>),
    group: usize,
    open_group: Option<usize>,
    song: usize,
    naming: Option<String>,
    naming_at: Option<(usize, usize)>,
    pad_active: bool,
    search_mode: bool,
    search: String,
    found: Vec<(usize, usize)>,
    found_for: Option<(String, usize, Option<usize>, usize)>,
    hit: usize,
    titles_asked: bool,
}

fn letter(vk: u16) -> bool {
    (u16::from(b'A')..=u16::from(b'Z')).contains(&vk)
}

fn typed_char(vk: u16) -> Option<char> {
    let k = vk & !SHIFTED;
    match k {
        VK_SPACE => Some(' '),
        VK_OEM_MINUS => Some('-'),
        k if letter(k) => Some(if vk & SHIFTED != 0 { k as u8 as char } else { (k as u8).to_ascii_lowercase() as char }),
        k if (u16::from(b'0')..=u16::from(b'9')).contains(&k) => Some(k as u8 as char),
        _ => None,
    }
}

fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

const SAID_FOR: Duration = Duration::from_secs(4);

impl Leila {
    pub(crate) fn new() -> Leila {
        if wanted() {
            let _ = keys();
        }
        Leila {
            page: 0,
            at: 0,
            back: Vec::new(),
            focus: [0; 6],
            never_wanted: false,
            clock_paused: false,
            wanted: 0,
            hour: 12,
            weather: 0,
            said: (String::new(), None),
            group: 0,
            open_group: None,
            song: 0,
            naming: None,
            naming_at: None,
            pad_active: false,
            search_mode: false,
            search: String::new(),
            found: Vec::new(),
            found_for: None,
            hit: 0,
            titles_asked: false,
        }
    }

    fn open() -> bool {
        OPEN.load(Ordering::Relaxed)
    }

    fn status() -> Status {
        ACTIONS.get().map(|a| (a.status)()).unwrap_or_default()
    }

    fn ask(ask: Ask) {
        if let Some(a) = ACTIONS.get() {
            (a.ask)(ask);
        }
    }

    fn flag(&self, flag: Flag) -> bool {
        match flag {
            Flag::NeverWanted => self.never_wanted,
            Flag::ClockPaused => self.clock_paused,
            Flag::Detailed => crate::overlay::perf::size() == crate::overlay::perf::Size::Medium,
            Flag::Fps => crate::overlay::perf::size() != crate::overlay::perf::Size::Off,
        }
    }

    fn slider(&self, slider: Slider) -> String {
        match slider {
            Slider::Wanted => format!("{}", self.wanted),
            Slider::Hour => format!("{:02}:00", self.hour),
            Slider::Weather => WEATHERS[self.weather].to_owned(),
        }
    }

    fn readout(status: &Status, what: Readout) -> String {
        let dash = || "-".to_owned();
        match what {
            Readout::Position => status.position.map_or_else(dash, |p| format!("{:.0}, {:.0}, {:.0}", p[0], p[1], p[2])),
            Readout::Clock => status.clock.map_or_else(dash, |(h, m)| format!("{h:02}:{m:02}")),
            Readout::Weather => status.weather.clone().unwrap_or_else(dash),
            Readout::Wanted => status.wanted.map_or_else(dash, |w| w.to_string()),
            Readout::Fps => {
                let fps = f64::from(FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
                if fps > 0.0 { format!("{fps:.1}") } else { dash() }
            }
        }
    }

    fn flip(&mut self, flag: Flag) {
        match flag {
            Flag::NeverWanted => {
                self.never_wanted = !self.never_wanted;
                Self::ask(Ask::NeverWanted(self.never_wanted));
            }
            Flag::ClockPaused => {
                self.clock_paused = !self.clock_paused;
                Self::ask(Ask::ClockPaused(self.clock_paused));
            }
            Flag::Fps => {
                use crate::overlay::perf;
                let enable = !self.flag(flag);
                perf::set_size(if enable { perf::Size::Small } else { perf::Size::Off });
                self.at = usize::from(enable);
            }
            Flag::Detailed => {
                use crate::overlay::perf;
                if self.flag(Flag::Fps) {
                    perf::set_size(if self.flag(flag) { perf::Size::Small } else { perf::Size::Medium });
                }
            }
        }
    }

    fn said(&mut self) -> Option<String> {
        if let Some(a) = ACTIONS.get() {
            let last = (a.last)();
            if last != self.said.0 {
                self.said = (last, Some(Instant::now()));
            }
        }
        match self.said {
            (ref text, Some(when)) if !text.is_empty() && when.elapsed() < SAID_FOR => Some(text.clone()),
            _ => None,
        }
    }

    fn visible_lines(&mut self) -> &'static [Line] {
        let lines = PAGES[self.page].1;
        if self.page == 4 && !self.flag(Flag::Fps) {
            self.at = 0;
            return &lines[..1];
        }
        lines
    }

    fn view(&mut self) -> View {
        if self.page == MUSIC {
            return self.music_view();
        }
        let page = PAGES[self.page].0;
        let lines = self.visible_lines();
        let main = self.page == 0;
        let status = if lines.iter().any(|l| matches!(l, Line::Show(..))) { Self::status() } else { Status::default() };
        let items = lines
            .iter()
            .enumerate()
            .map(|(n, line)| {
                let picked = n == self.at && self.page != 3;
                let (text, detail, state) = match *line {
                    Line::Page(label, _) => (label, "\u{4}".to_owned(), None),
                    Line::Do(label, _) => (label, String::new(), None),
                    Line::Toggle(label, Flag::Detailed) => {
                        let size = ["Off", "Normal", "Detailed"][crate::overlay::perf::size() as usize];
                        (label, if picked { format!("\u{3} {size} \u{4}") } else { size.to_owned() }, None)
                    }
                    Line::Toggle(label, f) => (label, String::new(), Some(self.flag(f))),
                    Line::Slider(label, s) => (label, if picked { format!("\u{3} {} \u{4}", self.slider(s)) } else { self.slider(s) }, None),
                    Line::Show(label, r) => (label, plain(&Self::readout(&status, r)), None),
                };
                aurora::Line::Item { text: text.to_owned(), detail, state, picked }
            })
            .collect();
        let contextual;
        let keys: &[(&str, &str)] = match (self.page, self.at) {
            (0, _) => &[("← →", "Page"), ("Enter", "Open"), ("F4", "Close")],
            (4, _) if lines.len() == 1 => &[("Enter", "Enable"), ("Esc", "Back"), ("F4", "Close")],
            (4, 1) => &[("← →", "Layout"), ("↑", "Switch"), ("Esc", "Back"), ("F4", "Close")],
            (3, _) => &[("← →", "Page"), ("Esc", "Back"), ("F4", "Close")],
            (_, _) => {
                let action = match lines[self.at] {
                    Line::Slider(_, Slider::Hour) => ("← →", "Hour"),
                    Line::Slider(_, Slider::Weather) => ("← →", "Weather"),
                    Line::Slider(..) | Line::Toggle(_, Flag::Detailed) => ("← →", "Adjust"),
                    Line::Toggle(..) => ("Enter", "Toggle"),
                    _ => ("Enter", "Apply"),
                };
                contextual = [("↑ ↓", "Move"), action, ("Esc", "Back"), ("F4", "Close")];
                &contextual
            }
        };
        View {
            page: self.page,
            playback: None,
            name: "Leila".to_owned(),
            title: String::new(),
            cap: "F4".to_owned(),
            subtitle: if main { "Pick a page".to_owned() } else { format!("Leila / {page}") },
            lines: items,
            note: self.said().map(|s| plain(&s)).unwrap_or_default(),
            keys: keys.iter().map(|&(key, name)| (key.to_owned(), name.to_owned())).collect(),
        }
    }
    fn slide(&mut self, slider: Slider, by: i32) {
        match slider {
            Slider::Wanted => {
                self.wanted = (self.wanted + by).clamp(0, 5);
                Self::ask(Ask::SetWanted(self.wanted));
            }
            Slider::Hour => {
                self.hour = (self.hour + by).rem_euclid(24);
                Self::ask(Ask::SetTime(self.hour, 0));
            }
            Slider::Weather => {
                self.weather = (self.weather as i32 + by).rem_euclid(WEATHERS.len() as i32) as usize;
                Self::ask(Ask::Weather(self.weather));
            }
        }
    }

    fn enter(&mut self, page: usize) {
        let status = Self::status();
        match page {
            PLAYER => self.wanted = status.wanted.unwrap_or(self.wanted).clamp(0, 5),
            WORLD => {
                self.hour = status.clock.map_or(self.hour, |(h, _)| h);
                if let Some(i) = WEATHERS.iter().position(|name| status.weather.as_ref().is_some_and(|w| name.eq_ignore_ascii_case(w))) {
                    self.weather = i;
                }
            }
            MUSIC => {
                self.titles_asked = false;
                self.search_mode = false;
                self.search.clear();
            }
            _ => {}
        }
        self.focus[self.page] = self.at;
        self.back.clear();
        let index = PAGES[0].1.iter().position(|l| matches!(l, Line::Page(_, p) if *p == page)).unwrap_or(0);
        self.back.push((0, index));
        (self.page, self.at) = (page, self.focus[page]);
    }

    fn click(&mut self) -> Shown {
        let hit = plum::hit(self.page);
        if self.naming.is_some() {
            return match hit {
                Some(plum::Hit::Key(VK_ESCAPE)) => self.music_press(VK_ESCAPE),
                Some(plum::Hit::Key(VK_RETURN)) => self.music_press(VK_BACK),
                Some(plum::Hit::Key(_)) => self.music_press(VK_RETURN),
                _ => Shown::Same,
            };
        }
        match hit {
            Some(plum::Hit::Page(page)) => {
                if self.page != page { self.enter(page); }
            }
            Some(plum::Hit::Key(key)) => return self.press(key,true),
            Some(plum::Hit::Row(i,x)) if self.page == MUSIC => {
                if i == 0 {
                    self.search_mode = true;
                    return Shown::Same;
                }
                let view = self.music_view();
                if i >= view.lines.len() { return Shown::Same; }
                if let Some(index) = view.lines.iter().position(|l| matches!(l,aurora::Line::Item{picked:true,..})) {
                    let at = if !self.search.is_empty() { &mut self.hit } else if self.open_group.is_some() { &mut self.song } else { &mut self.group };
                    *at = (*at + i).saturating_sub(index);
                    return self.music_press(if x > 555.0 { VK_RIGHT } else { VK_RETURN });
                }
            }
            Some(plum::Hit::Row(i,x)) if self.page != 3 => {
                let Some(&line) = self.visible_lines().get(i) else { return Shown::Same };
                self.at = i;
                if matches!(line, Line::Slider(_,Slider::Wanted)) && (395.0..570.0).contains(&x) {
                    self.wanted = 1 + ((x-395.0)/35.0) as i32;
                    Self::ask(Ask::SetWanted(self.wanted));
                } else if matches!(line, Line::Slider(..)) {
                    return self.press(if x < 490.0 { VK_LEFT } else { VK_RIGHT },true);
                } else {
                    return self.press(VK_RETURN,true);
                }
            }
            _ => {}
        }
        Shown::Same
    }

    fn press(&mut self, vk: u16, open: bool) -> Shown {
        if vk == VK_F4 {
            if !open && self.page == 0 {
                if let Line::Page(_, page) = PAGES[0].1[self.at] {
                    self.enter(page);
                }
            }
            return if open { Shown::Closed } else { Shown::Open };
        }
        if !open {
            return Shown::Same;
        }
        if vk == 1 {
            return self.click();
        }
        let vk = if vk == 2 { VK_ESCAPE } else { vk };
        let editing = self.naming.is_some() || self.page == MUSIC && (self.search_mode || !self.search.is_empty());
        if !editing && matches!(vk, 0x51 | 0x45) {
            return self.press(if vk == 0x51 { VK_TAB | SHIFTED } else { VK_TAB }, true);
        }
        if self.page == MUSIC && vk == 0xBF && self.naming.is_none() {
            self.search_mode = true;
            return Shown::Same;
        }
        if vk == VK_ESCAPE && !editing && !(self.page == MUSIC && self.open_group.is_some()) {
            return Shown::Closed;
        }
        if self.naming.is_none() && (vk & !SHIFTED == VK_TAB || self.page == 3 && matches!(vk, VK_LEFT | VK_RIGHT)) {
            let pages = PAGES[0].1;
            let index = self.back.last().map_or(self.at, |&(_, at)| at);
            let step = if vk == VK_LEFT || vk & SHIFTED != 0 { pages.len() - 1 } else { 1 };
            if let Line::Page(_, to) = pages[(index + step) % pages.len()] {
                self.enter(to);
            }
            return Shown::Same;
        }
        if self.page == MUSIC {
            return self.music_press(vk);
        }
        let lines = self.visible_lines();
        let line = lines[self.at];
        match vk {
            VK_LEFT | VK_RIGHT if self.page == 0 => {
                let step = if vk == VK_LEFT { lines.len() - 1 } else { 1 };
                self.at = (self.at + step) % lines.len();
            }
            VK_UP => self.at = (self.at + lines.len() - 1) % lines.len(),
            VK_DOWN => self.at = (self.at + 1) % lines.len(),
            VK_LEFT | VK_RIGHT => match line {
                Line::Slider(_, s) => self.slide(s, if vk == VK_LEFT { -1 } else { 1 }),
                Line::Toggle(_, f) => self.flip(f),
                _ => {}
            },
            VK_ESCAPE | VK_BACK => match self.back.pop() {
                Some((page, at)) => {
                    self.focus[self.page] = self.at;
                    (self.page, self.at) = (page, at);
                }
                None => return Shown::Closed,
            },
            VK_RETURN => match line {
                Line::Page(_, to) => self.enter(to),
                Line::Do(_, ask) => {
                    if let Ask::SetTime(hour, _) = ask {
                        self.hour = hour;
                    }
                    Self::ask(ask);
                }
                Line::Slider(_, s) => self.slide(s, 1),
                Line::Toggle(_, f) => self.flip(f),
                Line::Show(..) => {}
            },
            _ => {}
        }
        Shown::Same
    }

    fn find(&mut self, groups: &std::sync::Arc<Vec<music::Group>>) {
        let key = (self.search.clone(), std::sync::Arc::as_ptr(groups) as usize, self.open_group, music::titles_known());
        if self.found_for.as_ref() == Some(&key) {
            return;
        }
        let words: Vec<String> = self.search.to_lowercase().split_whitespace().map(str::to_owned).collect();
        self.found.clear();
        if !self.search.is_empty() {
            for (g, group) in groups.iter().enumerate() {
                if self.open_group.is_some_and(|o| o != g) {
                    continue;
                }
                for (i, s) in group.songs.iter().enumerate() {
                    let name = music::name(group, s, i).to_lowercase();
                    let title = music::title(s).unwrap_or_default().to_lowercase();
                    if words.iter().all(|w| name.contains(w.as_str()) || title.contains(w.as_str())) {
                        self.found.push((g, i));
                    }
                }
            }
        }
        self.found_for = Some(key);
        self.hit = self.hit.min(self.found.len().saturating_sub(1));
    }

    fn music_view(&mut self) -> View {
        let now = music::now();
        let item = |text: String, detail: String, picked: bool| aurora::Line::Item { text, detail, state: None, picked };
        let rows = ROWS - 1;
        let window = |at: usize, len: usize| {
            let top = at.saturating_sub(rows / 2).min(len.saturating_sub(rows));
            top..(top + rows).min(len)
        };
        let song_line = |group: &music::Group, s: &music::Song, i: usize, picked: bool, naming: &Option<String>| {
            let text = match naming {
                Some(typed) if picked => format!("{typed}_"),
                _ => plain(&music::name(group, s, i)),
            };
            let detail = match &now {
                Some((p, at)) if p == s => format!("\u{4} {} / {}", clock(*at), clock(s.seconds())),
                _ => clock(s.seconds()),
            };
            item(text, detail, picked)
        };
        let searching = !self.search.is_empty();
        let (lines, subtitle) = match music::catalog() {
            Catalog::Ready(groups) if !groups.is_empty() => {
                if !self.titles_asked {
                    self.titles_asked = true;
                    music::want_titles(&groups);
                }
                if self.open_group.is_some_and(|g| g >= groups.len()) {
                    self.open_group = None;
                }
                self.find(&groups);
                let bar = if searching {
                    item(format!("Search: {}_", self.search), format!("{} found", self.found.len()), false)
                } else {
                    item(if self.search_mode { "Search: _" } else { "/   Search music" }.into(), String::new(), false)
                };
                let mut lines = vec![bar];
                let subtitle = if searching {
                    lines.extend(window(self.hit, self.found.len()).map(|n| {
                        let (g, i) = self.found[n];
                        song_line(&groups[g], &groups[g].songs[i], i, n == self.hit, &self.naming)
                    }));
                    let within = self.open_group.map(|g| format!(" in {}", groups[g].title())).unwrap_or_default();
                    match self.found.get(self.hit) {
                        Some(&(g, _)) => format!("Music / Search{within}  {} of {}  ({})", self.hit + 1, self.found.len(), groups[g].title()),
                        None => {
                            lines.push(item("Nothing found".into(), String::new(), false));
                            format!("Music / Search{within}")
                        }
                    }
                } else {
                    match self.open_group.map(|g| &groups[g]) {
                        Some(group) => {
                            let songs = &group.songs;
                            self.song = self.song.min(songs.len().saturating_sub(1));
                            lines.extend(window(self.song, songs.len()).map(|i| song_line(group, &songs[i], i, i == self.song, &self.naming)));
                            format!("Music / {}  {} of {}", group.title(), self.song + 1, songs.len())
                        }
                        None => {
                            self.group = self.group.min(groups.len() - 1);
                            lines.extend(window(self.group, groups.len()).map(|i| {
                                let g = &groups[i];
                                let playing = now.as_ref().is_some_and(|(p, _)| g.songs.contains(p));
                                let what = if g.kind == music::GroupKind::Sounds { "sounds" } else { "songs" };
                                let detail = format!("{}{} {what} \u{4}", if playing { "\u{4} " } else { "" }, g.songs.len());
                                item(g.title(), detail, i == self.group)
                            }));
                            format!("Leila / Music  {} groups", groups.len())
                        }
                    }
                };
                (lines, subtitle)
            }
            Catalog::Ready(_) => (vec![item("No songs found in audio.rpf".into(), String::new(), true)], "Leila / Music".into()),
            Catalog::Failed(why) => (vec![item(plain(&why), String::new(), true)], "Leila / Music".into()),
            Catalog::Idle | Catalog::Looking(..) => {
                let detail = match music::catalog() {
                    Catalog::Looking(done, all) if all > 1 => format!("{} of {} GB", done >> 30, all >> 30),
                    _ => String::new(),
                };
                (vec![item("Looking for songs".into(), detail, true)], "Leila / Music  (once, then kept)".into())
            }
        };
        let note = if self.naming.is_some() {
            "Type its name: Enter keeps it, Esc does not".to_owned()
        } else if let Some((s, at)) = &now {
            let groups = match music::catalog() {
                Catalog::Ready(groups) => groups,
                _ => Default::default(),
            };
            let named = groups.iter().find_map(|g| g.songs.iter().position(|x| x == s).map(|i| music::name(g, s, i)));
            plain(&format!("Playing {} ({})", named.unwrap_or_default(), clock(*at)))
        } else {
            String::new()
        };
        let keys: &[(&str, &str)] = if self.naming.is_some() {
            &[("Enter", "Keep"), ("Esc", "Cancel"), ("Bksp", "Erase")]
        } else if searching {
            &[("\u{1}\u{2}", "Pick"), ("Enter", "Play / stop"), ("\u{4}", "Name"), ("Bksp", "Erase"), ("Esc", "Clear")]
        } else if self.open_group.is_some() {
            &[("\u{1}\u{2}", "Pick"), ("Enter", "Play / stop"), ("\u{4}", "Name"), ("\u{3}", "Stop"), ("Esc", "Back")]
        } else {
            &[("\u{1}\u{2}", "Pick"), ("Enter", "Open"), ("\u{3}", "Stop"), ("Esc", "Close")]
        };
        View {
            page: self.page,
            playback: now.as_ref().map(|(song, at)| (*at, song.seconds())),
            name: "Leila".to_owned(),
            title: String::new(),
            cap: "F4".to_owned(),
            subtitle,
            lines,
            note,
            keys: keys.iter().map(|&(k, w)| (k.to_owned(), w.to_owned())).collect(),
        }
    }
    fn music_press(&mut self, vk: u16) -> Shown {
        let groups = match music::catalog() {
            Catalog::Ready(groups) => groups,
            _ => Default::default(),
        };
        if self.open_group.is_some_and(|g| g >= groups.len()) {
            self.open_group = None;
        }
        self.find(&groups);
        let song_at = |(g, i): (usize, usize)| groups.get(g).and_then(|group| group.songs.get(i).map(|s| (group, s)));
        if let Some(typed) = &mut self.naming {
            match vk & !SHIFTED {
                VK_RETURN => {
                    if let Some((g, s)) = self.naming_at.and_then(song_at) {
                        music::set_name(g, s, typed);
                    }
                    self.naming = None;
                    self.found_for = None;
                }
                VK_ESCAPE => self.naming = None,
                VK_BACK => {
                    typed.pop();
                }
                _ if typed.len() >= 40 => {}
                _ => typed.extend(typed_char(vk)),
            }
            return Shown::Same;
        }
        let searching = !self.search.is_empty();
        if vk == VK_ESCAPE && self.search_mode && !searching {
            self.search_mode = false;
            return Shown::Same;
        }
        if !groups.is_empty() {
            if let Some(c) = typed_char(vk) {
                if self.search.len() < 40 {
                    self.search.push(c);
                    self.hit = 0;
                }
                return Shown::Same;
            }
            match vk {
                VK_BACK if searching => {
                    self.search.pop();
                    self.hit = 0;
                    return Shown::Same;
                }
                VK_ESCAPE | VK_DELETE if searching => {
                    self.search.clear();
                    self.search_mode = false;
                    return Shown::Same;
                }
                _ => {}
            }
        }
        let target = if searching { self.found.get(self.hit).copied() } else { self.open_group.map(|g| (g, self.song)) };
        let picked = target.and_then(song_at);
        let (at, len) = match (searching, self.open_group.and_then(|g| groups.get(g))) {
            (true, _) => (&mut self.hit, self.found.len().max(1)),
            (false, Some(g)) => (&mut self.song, g.songs.len().max(1)),
            (false, None) => (&mut self.group, groups.len().max(1)),
        };
        match vk {
            VK_UP => *at = (*at + len - 1) % len,
            VK_DOWN => *at = (*at + 1) % len,
            VK_PRIOR => *at = at.saturating_sub(ROWS - 1),
            VK_NEXT => *at = (*at + ROWS - 1).min(len - 1),
            VK_LEFT => music::stop(),
            VK_RETURN | VK_RIGHT if !searching && self.open_group.is_none() => {
                if self.group < groups.len() {
                    self.open_group = Some(self.group);
                    self.song = 0;
                }
            }
            VK_RETURN => {
                if let Some((_, s)) = picked {
                    if music::now().is_some_and(|(p, _)| &p == s) {
                        music::stop();
                    } else {
                        music::play(s);
                    }
                }
            }
            VK_RIGHT => {
                if let (Some((g, s)), Some((_, i))) = (picked, target) {
                    self.naming = Some(music::name(g, s, i));
                    self.naming_at = target;
                }
            }
            VK_ESCAPE | VK_BACK if self.open_group.is_some() => self.open_group = None,
            VK_ESCAPE | VK_BACK => match self.back.pop() {
                Some((page, at)) => (self.page, self.at) = (page, at),
                None => return Shown::Closed,
            },
            _ => {}
        }
        Shown::Same
    }
    pub(crate) fn frame(&mut self) {
        if !wanted() {
            return;
        }
        let pressed = std::mem::take(&mut *keys().lock().unwrap_or_else(|e| e.into_inner()));
        if SETTINGS_OPEN.load(Ordering::Relaxed) {
            OPEN.store(false, Ordering::Relaxed);
        }
        for vk in pressed {
            self.pad_active = vk & PAD_EVENT != 0;
            match self.press(vk & !PAD_EVENT, Self::open()) {
                Shown::Same => {}
                Shown::Open => {
                    SETTINGS_OPEN.store(false, Ordering::Relaxed);
                    OPEN.store(true, Ordering::Relaxed);
                }
                Shown::Closed => { OPEN.store(false, Ordering::Relaxed); pad(0); }
            }
        }
    }
}

pub fn wheel(delta: i16) {
    if delta != 0 {
        keys().lock().unwrap_or_else(|e| e.into_inner()).push(if delta>0 {VK_UP} else {VK_DOWN});
    }
}

pub fn pad(held: u8) {
    static PREVIOUS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let pressed = held & !PREVIOUS.swap(held, Ordering::Relaxed);
    if pressed == 0 { return; }
    let mut queue = keys().lock().unwrap_or_else(|e| e.into_inner());
    for (i,key) in [VK_UP,VK_DOWN,VK_LEFT,VK_RIGHT,VK_RETURN,VK_ESCAPE,VK_TAB | SHIFTED,VK_TAB].into_iter().enumerate() {
        if pressed & (1 << i) != 0 { queue.push(key | PAD_EVENT); }
    }
}

pub fn start() {
    if !wanted() {
        return;
    }
    let _ = std::thread::Builder::new().name("leila menu".into()).spawn(|| {
        let mut menu = Leila::new();
        let mut shown: Option<View> = None;
        let (mut counted, mut since) = (PRESENTS.load(Ordering::Relaxed), Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(16));
            if since.elapsed() >= Duration::from_secs(1) {
                let now = PRESENTS.load(Ordering::Relaxed);
                let fps = (now - counted) as f64 / since.elapsed().as_secs_f64();
                FPS_TENTHS.store((fps * 10.0).round() as u32, Ordering::Relaxed);
                (counted, since) = (now, Instant::now());
            }
            menu.frame();
            if Leila::open() {
                let mut view = menu.view();
                if menu.pad_active { view.cap = "Pad".to_owned(); }
                if shown.as_ref() != Some(&view) {
                    let painted = view.clone();
                    crate::overlay::show_painted_left(Arc::new(move |w, h| plum::picture(&painted, w, h)));
                    shown = Some(view);
                }
            } else if shown.take().is_some() {
                crate::overlay::hide_left();
            }
        }
    });
}
