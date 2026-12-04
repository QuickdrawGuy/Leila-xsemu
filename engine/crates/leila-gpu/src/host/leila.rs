use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_BACK, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F4, VK_LEFT, VK_NEXT, VK_OEM_MINUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::aurora::{self, Painter, View};
use super::music::{self, Catalog};
use super::{Host, HostList};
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
const ROWS: usize = 14;
const SHIFTED: u16 = 0x100;

const PAGES: &[(&str, &[Line])] = &[
    (
        "Leila",
        &[
            Line::Page("Player", PLAYER),
            Line::Page("World", WORLD),
            Line::Page("Info", 3),
            Line::Page("Music", MUSIC),
            Line::Page("Settings", 4),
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
    ("Settings", &[Line::Toggle("Frame rate counter", Flag::Fps)]),
    ("Music", &[]),
];

fn keys() -> &'static Mutex<Vec<u16>> {
    static KEYS: OnceLock<Mutex<Vec<u16>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let _ = std::thread::Builder::new().name("leila menu keys".into()).spawn(|| {
            let mut watched = vec![VK_F4, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_BACK, VK_DELETE, VK_PRIOR, VK_NEXT, VK_SPACE, VK_OEM_MINUS];
            watched.extend((u16::from(b'A')..=u16::from(b'Z')).chain(u16::from(b'0')..=u16::from(b'9')));
            let mut was = vec![false; watched.len()];
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let mut process = 0;
                unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
                let ours = process == std::process::id();
                for (i, &vk) in watched.iter().enumerate() {
                    let down = ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                    if down && !was[i] {
                        let shift = letter(vk) && unsafe { GetAsyncKeyState(i32::from(VK_SHIFT)) } < 0;
                        keys().lock().unwrap_or_else(|e| e.into_inner()).push(if shift { vk | SHIFTED } else { vk });
                    }
                    was[i] = down;
                }
            }
        });
        Mutex::new(Vec::new())
    })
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

pub(super) struct Leila {
    page: usize,
    at: usize,
    back: Vec<(usize, usize)>,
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
    search: String,
    found: Vec<(usize, usize)>,
    found_for: Option<(String, usize, Option<usize>, usize)>,
    hit: usize,
    titles_asked: bool,
    painter: Painter,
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
    pub(super) fn new() -> Leila {
        if wanted() {
            let _ = keys();
        }
        Leila {
            page: 0,
            at: 0,
            back: Vec::new(),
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
            search: String::new(),
            found: Vec::new(),
            found_for: None,
            hit: 0,
            titles_asked: false,
            painter: Painter::new(),
        }
    }

    fn open() -> bool {
        crate::LEILA_MENU_OPEN.load(Ordering::Relaxed)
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
            Flag::Fps => super::menu::fps_line_on().load(Ordering::Relaxed),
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
                let fps = f64::from(super::METER_FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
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
                let on = super::menu::fps_line_on();
                on.store(!on.load(Ordering::Relaxed), Ordering::Relaxed);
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

    fn view(&mut self) -> View {
        if self.page == MUSIC {
            return self.music_view();
        }
        let (page, lines) = PAGES[self.page];
        let main = self.page == 0;
        let status = if lines.iter().any(|l| matches!(l, Line::Show(..))) { Self::status() } else { Status::default() };
        let items = lines
            .iter()
            .enumerate()
            .map(|(n, line)| {
                let picked = n == self.at;
                let (text, detail, state) = match *line {
                    Line::Page(label, _) => (label, "\u{4}".to_owned(), None),
                    Line::Do(label, _) => (label, String::new(), None),
                    Line::Toggle(label, f) => (label, String::new(), Some(self.flag(f))),
                    Line::Slider(label, s) => (label, if picked { format!("\u{3} {} \u{4}", self.slider(s)) } else { self.slider(s) }, None),
                    Line::Show(label, r) => (label, plain(&Self::readout(&status, r)), None),
                };
                aurora::Line::Item { text: text.to_owned(), detail, state, picked }
            })
            .collect();
        View {
            name: "Leila".to_owned(),
            title: String::new(),
            cap: "F4".to_owned(),
            subtitle: if main { "Pick a page".to_owned() } else { format!("Leila / {page}") },
            lines: items,
            note: self.said().map(|s| plain(&s)).unwrap_or_default(),
            keys: [("\u{1}\u{2}", "Pick"), ("\u{3}\u{4}", "Change"), ("Enter", "Do it"), ("Esc", if main { "Close" } else { "Back" })]
                .map(|(k, w)| (k.to_owned(), w.to_owned()))
                .to_vec(),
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
            WORLD => self.hour = status.clock.map_or(self.hour, |(h, _)| h),
            MUSIC => {
                self.titles_asked = false;
                self.search.clear();
            }
            _ => {}
        }
        self.back.push((self.page, self.at));
        (self.page, self.at) = (page, 0);
    }

    fn press(&mut self, vk: u16, open: bool) -> Shown {
        if vk == VK_F4 {
            return if open { Shown::Closed } else { Shown::Open };
        }
        if !open {
            return Shown::Same;
        }
        if self.page == MUSIC {
            return self.music_press(vk);
        }
        let lines = PAGES[self.page].1;
        let line = lines[self.at];
        match vk {
            VK_UP => self.at = (self.at + lines.len() - 1) % lines.len(),
            VK_DOWN => self.at = (self.at + 1) % lines.len(),
            VK_LEFT | VK_RIGHT => match line {
                Line::Slider(_, s) => self.slide(s, if vk == VK_LEFT { -1 } else { 1 }),
                Line::Toggle(_, f) => self.flip(f),
                _ => {}
            },
            VK_ESCAPE | VK_BACK => match self.back.pop() {
                Some((page, at)) => (self.page, self.at) = (page, at),
                None => return Shown::Closed,
            },
            VK_RETURN => match line {
                Line::Page(_, to) => self.enter(to),
                Line::Do(_, ask) => Self::ask(ask),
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
                    item("Search: type a title or artist".into(), String::new(), false)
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
            &[("\u{1}\u{2}", "Pick"), ("Enter", "Open"), ("\u{3}", "Stop"), ("Esc", "Back")]
        };
        View {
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
    pub(super) fn frame(&mut self) {
        if !wanted() {
            return;
        }
        let pressed = std::mem::take(&mut *keys().lock().unwrap_or_else(|e| e.into_inner()));
        if crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
            crate::LEILA_MENU_OPEN.store(false, Ordering::Relaxed);
        }
        for vk in pressed {
            match self.press(vk, Self::open()) {
                Shown::Same => {}
                Shown::Open => {
                    crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
                    crate::LEILA_MENU_OPEN.store(true, Ordering::Relaxed);
                }
                Shown::Closed => crate::LEILA_MENU_OPEN.store(false, Ordering::Relaxed),
            }
        }
    }

    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, size: (u32, u32), format: DXGI_FORMAT) {
        if !wanted() || !Self::open() {
            return;
        }
        let view = self.view();
        self.painter.draw(host, list, back, size, format, view);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Leila {
        Leila::new()
    }

    fn items(view: &View) -> Vec<(String, String, Option<bool>, bool)> {
        view.lines
            .iter()
            .map(|l| {
                let aurora::Line::Item { text, detail, state, picked } = l;
                (text.clone(), detail.clone(), *state, *picked)
            })
            .collect()
    }

    #[test]
    fn pages_hold_together_and_paint() {
        let mut leila = menu();
        for (page, (_, lines)) in PAGES.iter().enumerate() {
            for l in *lines {
                assert!(l.label().len() <= 26, "{}", l.label());
                if let Line::Page(_, to) = l {
                    assert!(*to < PAGES.len());
                }
            }
            leila.page = page;
            for at in 0..lines.len() {
                leila.at = at;
                let view = leila.view();
                let shown = items(&view);
                assert_eq!(shown.len(), lines.len());
                assert_eq!(shown.iter().filter(|i| i.3).count(), 1);
                assert!(shown[at].3);
                assert_eq!(view.keys.last().map(|k| k.1.as_str()), Some(if page == 0 { "Close" } else { "Back" }));
                let painted = aurora::paint_for_test(&view);
                assert!(painted.0 > 0 && painted.1 > 0);
            }
        }
    }

    #[test]
    fn the_rows_are_the_trainers() {
        let mut leila = menu();
        let view = leila.view();
        assert_eq!((view.name.as_str(), view.title.as_str(), view.cap.as_str()), ("Leila", "", "F4"));
        assert_eq!(items(&view)[0], ("Player".to_owned(), "\u{4}".to_owned(), None, true));
        assert!(view.note.is_empty());
        leila.page = WORLD;
        leila.at = 0;
        let view = leila.view();
        assert_eq!((view.title.as_str(), view.subtitle.as_str()), ("", "Leila / World"));
        let shown = items(&view);
        assert_eq!(shown[0], ("Hour".to_owned(), "\u{3} 12:00 \u{4}".to_owned(), None, true));
        assert_eq!(shown[5], ("Freeze time".to_owned(), String::new(), Some(false), false));
        assert_eq!(shown[6], ("Weather".to_owned(), "Extra sunny".to_owned(), None, false));
        leila.page = 3;
        leila.at = 1;
        let shown = items(&leila.view());
        assert_eq!(shown[1], ("Time".to_owned(), "-".to_owned(), None, true));
        assert_eq!(plain("done \u{2014} ok"), "Done - ok");
    }

    #[test]
    fn keys_move_change_and_close() {
        let mut leila = menu();
        assert_eq!(leila.press(VK_DOWN, false), Shown::Same);
        assert_eq!(leila.at, 0);
        assert_eq!(leila.press(VK_F4, false), Shown::Open);
        assert_eq!(leila.press(VK_F4, false), Shown::Open);
        assert_eq!(leila.press(VK_F4, true), Shown::Closed);
        assert_eq!(leila.press(VK_F4, true), Shown::Closed);
        let n = PAGES[0].1.len();
        assert_eq!(leila.press(VK_UP, true), Shown::Same);
        assert_eq!(leila.at, n - 1);
        assert_eq!(leila.press(VK_DOWN, true), Shown::Same);
        assert_eq!(leila.at, 0);
        leila.press(VK_RETURN, true);
        assert_eq!(leila.page, PLAYER);
        leila.press(VK_DOWN, true);
        for _ in 0..7 {
            leila.press(VK_RIGHT, true);
        }
        assert_eq!(leila.wanted, 5);
        leila.press(VK_LEFT, true);
        assert_eq!(leila.wanted, 4);
        assert_eq!(items(&leila.view())[1].1, "\u{3} 4 \u{4}");
        leila.press(VK_DOWN, true);
        leila.press(VK_RIGHT, true);
        leila.press(VK_DOWN, true);
        assert!(!leila.never_wanted);
        leila.press(VK_RETURN, true);
        assert!(leila.never_wanted);
        assert_eq!(items(&leila.view())[3].2, Some(true));
        leila.press(VK_LEFT, true);
        assert!(!leila.never_wanted);
        assert_eq!(leila.press(VK_ESCAPE, true), Shown::Same);
        assert_eq!((leila.page, leila.at), (0, 0));
        assert_eq!(leila.press(VK_ESCAPE, true), Shown::Closed);
        leila.press(VK_RETURN, true);
        assert_eq!(leila.press(VK_BACK, true), Shown::Same);
        assert_eq!(leila.press(VK_BACK, true), Shown::Closed);
    }

    #[test]
    fn songs_are_grouped_and_named() {
        let _one = music_lock();
        let mut second = music::tests::song(4, None, false);
        second.start = 48_000 * 200;
        second.end = 48_000 * 400;
        music::set_songs_for_test(vec![music::tests::song(4, Some(1838), false), second, music::tests::song(6, None, true)]);
        let mut leila = menu();
        leila.enter(MUSIC);
        let shown = items(&leila.view());
        assert_eq!(shown[0].0, "Search: type a title or artist");
        assert_eq!(shown[1], ("Radio station 1".to_owned(), "2 songs \u{4}".to_owned(), None, true));
        assert_eq!(shown[2].0, "Sounds, not sorted 1");
        leila.press(VK_RETURN, true);
        let shown = items(&leila.view());
        assert_eq!(shown[1], ("Track 1838".to_owned(), "3:20".to_owned(), None, true));
        assert_eq!(shown[2].0, "Part 2");
        leila.press(VK_DOWN, true);
        leila.press(VK_RIGHT, true);
        for _ in 0..6 {
            leila.press(VK_BACK, true);
        }
        for vk in [u16::from(b'H') | SHIFTED, u16::from(b'I'), VK_SPACE, u16::from(b'2'), u16::from(b'X')] {
            leila.press(vk, true);
        }
        leila.press(VK_BACK, true);
        assert_eq!(items(&leila.view())[2].0, "Hi 2_");
        leila.press(VK_RETURN, true);
        assert_eq!(items(&leila.view())[2].0, "Hi 2");
        leila.press(VK_RIGHT, true);
        leila.press(u16::from(b'Z'), true);
        leila.press(VK_ESCAPE, true);
        assert_eq!(items(&leila.view())[2].0, "Hi 2");
        assert_eq!(leila.press(VK_ESCAPE, true), Shown::Same);
        assert_eq!(items(&leila.view())[1].0, "Radio station 1");
        assert_eq!(leila.press(VK_ESCAPE, true), Shown::Same);
        assert_eq!(leila.page, 0);
    }

    fn music_lock() -> std::sync::MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn search_finds_songs() {
        let _one = music_lock();
        let mut second = music::tests::song(4, None, false);
        second.start = 48_000 * 500;
        second.end = 48_000 * 700;
        music::set_songs_for_test(vec![music::tests::song(4, Some(1838), false), second, music::tests::song(6, None, true)]);
        let mut leila = menu();
        leila.enter(MUSIC);
        let typing = |leila: &mut Leila, text: &str| {
            for c in text.bytes() {
                let vk = match c {
                    b' ' => VK_SPACE,
                    b'-' => VK_OEM_MINUS,
                    c if c.is_ascii_uppercase() => u16::from(c) | SHIFTED,
                    c => u16::from(c.to_ascii_uppercase()),
                };
                assert_eq!(leila.press(vk, true), Shown::Same);
            }
        };
        typing(&mut leila, "1");
        let shown = items(&leila.view());
        assert_eq!(shown[0], ("Search: 1_".to_owned(), "2 found".to_owned(), None, false));
        assert_eq!(shown[1].0, "Track 1838");
        assert!(shown[1].3);
        assert_eq!(shown[2].0, "Sound 1");
        leila.press(VK_DOWN, true);
        assert!(items(&leila.view())[2].3);
        leila.press(VK_BACK, true);
        assert_eq!(items(&leila.view())[1].0, "Radio station 1");
        typing(&mut leila, "TRACK 18");
        let shown = items(&leila.view());
        assert_eq!(shown[0], ("Search: TRACK 18_".to_owned(), "1 found".to_owned(), None, false));
        assert_eq!(shown[1].0, "Track 1838");
        typing(&mut leila, "x");
        assert_eq!(items(&leila.view())[1].0, "Nothing found");
        leila.press(VK_BACK, true);
        assert_eq!(items(&leila.view())[0].1, "1 found");
        leila.press(VK_DELETE, true);
        assert_eq!(items(&leila.view())[0].0, "Search: type a title or artist");
        typing(&mut leila, "part");
        assert_eq!(items(&leila.view())[1].0, "Part 2");
        leila.press(VK_RIGHT, true);
        for _ in 0..6 {
            leila.press(VK_BACK, true);
        }
        typing(&mut leila, "Party mix");
        leila.press(VK_RETURN, true);
        let shown = items(&leila.view());
        assert_eq!(shown[0].1, "1 found");
        assert_eq!(shown[1].0, "Party mix");
        assert_eq!(leila.press(VK_F4, true), Shown::Closed);
        assert_eq!(leila.search, "part");
        leila.press(VK_ESCAPE, true);
        assert_eq!(items(&leila.view())[1].0, "Radio station 1");
        leila.press(VK_RETURN, true);
        typing(&mut leila, "1");
        let view = leila.view();
        assert!(view.subtitle.starts_with("Music / Search in Radio station 1"), "{}", view.subtitle);
        let shown = items(&view);
        assert_eq!(shown[0].1, "1 found");
        assert_eq!(shown[1].0, "Track 1838");
        leila.press(VK_ESCAPE, true);
        assert_eq!(items(&leila.view())[2].0, "Party mix");
        leila.press(VK_ESCAPE, true);
        assert_eq!(items(&leila.view())[1].0, "Radio station 1");
        leila.press(VK_ESCAPE, true);
        assert_eq!(leila.page, 0);
    }
    #[test]
    fn sliders_go_round() {
        let mut leila = menu();
        leila.slide(Slider::Hour, 13);
        assert_eq!(leila.hour, 1);
        leila.slide(Slider::Hour, -2);
        assert_eq!(leila.hour, 23);
        leila.slide(Slider::Weather, -1);
        assert_eq!(leila.weather, WEATHERS.len() - 1);
    }
}
