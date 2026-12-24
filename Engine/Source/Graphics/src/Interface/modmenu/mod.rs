use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_BACK, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F4, VK_LEFT, VK_NEXT, VK_OEM_MINUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

mod aurora;
mod browse;
mod lists;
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
#[repr(usize)]
pub enum Keep {
    Invincible,
    CarIndestructible,
    Stats,
    Stamina,
    Focus,
    Ammo,
    Fuel,
    Tyres,
    Nitro,
    Breath,
    NoRagdoll,
    Invisible,
    PeopleFlee,
}

const KEEPS: [Keep; 13] = [
    Keep::Invincible,
    Keep::CarIndestructible,
    Keep::Stats,
    Keep::Stamina,
    Keep::Focus,
    Keep::Ammo,
    Keep::Fuel,
    Keep::Tyres,
    Keep::Nitro,
    Keep::Breath,
    Keep::NoRagdoll,
    Keep::Invisible,
    Keep::PeopleFlee,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    Heal,
    CleanPlayer,
    SetWanted(i32),
    ClearRed,
    ClearAll,
    NeverWanted(bool),
    Keep(Keep, bool),
    FastRun(u32),
    CarBoost(u32),
    SetTime(i32, i32),
    ClockPaused(bool),
    Weather(usize),
    WeatherFreeze,
    WeatherFree,
    GameSpeed(i32),
    Gravity(u32),
    Traffic(i32),
    People(i32),
    ClearArea(i32),
    PutOutFires(i32),
    Teleport([f32; 3]),
    TeleportForward(i32),
    TeleportWaypoint,
    TeleportUndo,
    Spawn { hash: u64, inside: bool, unlocked: bool },
    Preload(u64),
    RepairVehicle,
    FlipVehicle,
    Refuel,
    WashCar,
    UnlockCar,
    RemoveTracker,
    GiveWeapon(u32, u32),
    RefillAmmo,
    AddCash(i64),
    MaxStats(usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub position: Option<[f32; 3]>,
    pub clock: Option<(i32, i32)>,
    pub weather: Option<String>,
    pub wanted: Option<i32>,
    pub red: Option<i32>,
    pub cash: Option<i64>,
    pub waypoint: Option<[f32; 3]>,
}

#[derive(Clone, Copy)]
pub struct Actions {
    pub ask: fn(Ask),
    pub last: fn() -> (u64, String),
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
    WeatherKept,
    SpawnInside,
    SpawnUnlocked,
    On(Keep),
    Fps,
    Detailed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
enum Pick {
    Run,
    Boost,
    Speed,
    Gravity,
    Cars,
    People,
}

const TIMES: &[(&str, i32)] = &[("Off", 0), ("x2", 2), ("x3", 3), ("x5", 5)];
const AMOUNT: &[(&str, i32)] = &[("None", 0), ("Fewer", 50), ("Normal", -1), ("More", 200)];
const USUAL: [usize; 6] = [0, 0, 1, 0, 2, 2];
const PICKS: [Pick; 6] = [Pick::Run, Pick::Boost, Pick::Speed, Pick::Gravity, Pick::Cars, Pick::People];

impl Pick {
    fn choices(self) -> &'static [(&'static str, i32)] {
        match self {
            Pick::Run | Pick::Boost => TIMES,
            Pick::Speed => &[("0.5x", 50), ("1x", 100), ("1.3x", 130), ("1.5x", 150), ("2x", 200)],
            Pick::Gravity => &[("Normal", 0), ("Low", 1), ("Very low", 2), ("None", 3)],
            Pick::Cars | Pick::People => AMOUNT,
        }
    }

    fn ask(self, at: usize) -> Ask {
        let value = self.choices()[at].1;
        match self {
            Pick::Run => Ask::FastRun(value as u32),
            Pick::Boost => Ask::CarBoost(value as u32),
            Pick::Speed => Ask::GameSpeed(value),
            Pick::Gravity => Ask::Gravity(value as u32),
            Pick::Cars => Ask::Traffic(value),
            Pick::People => Ask::People(value),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slider {
    Wanted,
    Hour,
    Weather,
    Of(Pick),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Readout {
    Position,
    Clock,
    Weather,
    Wanted,
    Red,
    Cash,
    Fps,
}

#[derive(Clone, Copy)]
enum Act {
    Page(usize),
    List(browse::What),
    Do(Ask),
    SaveSpot(bool),
    AllOff,
    Toggle(Flag),
    Slider(Slider),
    Show(Readout),
}

#[derive(Clone, Copy)]
struct Line {
    icon: char,
    label: &'static str,
    help: &'static str,
    act: Act,
}

const fn line(icon: char, label: &'static str, help: &'static str, act: Act) -> Line {
    Line { icon, label, help, act }
}

const PLAYER: usize = 1;
const WORLD: usize = 2;
const INFO: usize = 3;
const FPS: usize = 4;
const MUSIC: usize = 5;
const TELEPORT: usize = 6;
const VEHICLES: usize = 7;
const WEAPONS: usize = 8;
const MONEY: usize = 9;
const ROWS: usize = 8;
const SHIFTED: u16 = 0x100;
const PAD_EVENT: u16 = 0x200;
const HEAL: char = '\0';
const STARS: char = '\u{5}';

const PAGES: &[(&str, &[Line])] = &[
    (
        "Leila",
        &[
            line('\u{e77b}', "Player", "", Act::Page(PLAYER)),
            line('\u{e707}', "Teleport", "", Act::Page(TELEPORT)),
            line('\u{e804}', "Vehicles", "", Act::Page(VEHICLES)),
            line('\u{e81d}', "Weapons", "", Act::Page(WEAPONS)),
            line('\u{e774}', "World", "", Act::Page(WORLD)),
            line('\u{e946}', "Info", "", Act::Page(INFO)),
            line('\u{e8d6}', "Music", "", Act::Page(MUSIC)),
            line('\u{e9d9}', "FPS counter", "", Act::Page(FPS)),
        ],
    ),
    (
        "Player",
        &[
            line(HEAL, "Heal and armour", "Restore health and armour together.", Act::Do(Ask::Heal)),
            line('\u{e735}', "Wanted level", "Use ← → to change your wanted level.", Act::Slider(Slider::Wanted)),
            line('\u{e75c}', "Clear all stars", "Remove both the white and the red stars.", Act::Do(Ask::ClearAll)),
            line('\u{ea18}', "Never wanted", "No new stars until switched off.", Act::Toggle(Flag::NeverWanted)),
            line('\u{eb51}', "Invincible", "Health and armour refill constantly.", Act::Toggle(Flag::On(Keep::Invincible))),
            line('\u{e8c7}', "Money and stats", "Add cash, max out your stats.", Act::Page(MONEY)),
            line('\u{e945}', "Unlimited stamina", "Stamina is refilled all the time.", Act::Toggle(Flag::On(Keep::Stamina))),
            line('\u{e7b3}', "No Focus drain", "Using Focus doesn't empty it.", Act::Toggle(Flag::On(Keep::Focus))),
            line('\u{e9ca}', "Infinite breath", "Stay underwater as long as you like.", Act::Toggle(Flag::On(Keep::Breath))),
            line('\u{e805}', "Fast run", "Use ← → to choose how fast you run.", Act::Slider(Slider::Of(Pick::Run))),
            line('\u{e7ad}', "No ragdoll", "You don't fall over when hit or bumped.", Act::Toggle(Flag::On(Keep::NoRagdoll))),
            line('\u{ed1a}', "Invisible", "Your character can't be seen.", Act::Toggle(Flag::On(Keep::Invisible))),
            line('\u{e75c}', "Clear red stars", "Remove only the red stars.", Act::Do(Ask::ClearRed)),
            line('\u{ea99}', "Clean up", "Remove blood, dirt and water from you.", Act::Do(Ask::CleanPlayer)),
        ],
    ),
    (
        "World",
        &[
            line('\u{e823}', "Hour", "Use ← → to adjust the hour.", Act::Slider(Slider::Hour)),
            line('\u{e823}', "Sunrise", "Set the time to 06:00.", Act::Do(Ask::SetTime(6, 0))),
            line('\u{e823}', "Noon", "Set the time to 12:00.", Act::Do(Ask::SetTime(12, 0))),
            line('\u{e823}', "Sunset", "Set the time to 19:00.", Act::Do(Ask::SetTime(19, 0))),
            line('\u{e823}', "Midnight", "Set the time to 00:00.", Act::Do(Ask::SetTime(0, 0))),
            line('\u{e769}', "Freeze time", "Hold the clock at the current time.", Act::Toggle(Flag::ClockPaused)),
            line('\u{e9ca}', "Weather", "Use ← → to change the weather.", Act::Slider(Slider::Weather)),
            line('\u{e769}', "Freeze weather", "Keep the current weather until switched off.", Act::Toggle(Flag::WeatherKept)),
            line('\u{ec4a}', "Game speed", "Use ← → : 0.5x is slow motion, 2x is double speed.", Act::Slider(Slider::Of(Pick::Speed))),
            line('\u{e74b}', "Gravity", "Use ← → to change the gravity.", Act::Slider(Slider::Of(Pick::Gravity))),
            line('\u{e804}', "Traffic", "Use ← → to choose how many cars there are.", Act::Slider(Slider::Of(Pick::Cars))),
            line('\u{e716}', "People", "Use ← → to choose how many people there are.", Act::Slider(Slider::Of(Pick::People))),
            line('\u{e805}', "People run away", "Everyone around you runs from you.", Act::Toggle(Flag::On(Keep::PeopleFlee))),
            line('\u{ea99}', "Clear the area", "Remove cars, people and mess within 100 m.", Act::Do(Ask::ClearArea(100))),
            line('\u{ecad}', "Put out fires", "Put out every fire within 100 m.", Act::Do(Ask::PutOutFires(100))),
        ],
    ),
    (
        "Info",
        &[
            line('\u{e707}', "Position", "", Act::Show(Readout::Position)),
            line('\u{e823}', "Time", "", Act::Show(Readout::Clock)),
            line('\u{e9ca}', "Weather", "", Act::Show(Readout::Weather)),
            line('\u{e735}', "Wanted level", "", Act::Show(Readout::Wanted)),
            line('\u{e735}', "Red stars", "", Act::Show(Readout::Red)),
            line('\u{e8c7}', "Money", "", Act::Show(Readout::Cash)),
            line('\u{e9d9}', "Frame rate", "", Act::Show(Readout::Fps)),
            line('\u{e7e8}', "Turn everything off", "Switch off everything this menu has turned on.", Act::AllOff),
        ],
    ),
    (
        "FPS counter",
        &[
            line('\u{e9d9}', "FPS counter", "Enable the counter to choose a layout.", Act::Toggle(Flag::Fps)),
            line('\u{e9d9}', "Layout", "Use ← → to switch between Normal and Detailed.", Act::Toggle(Flag::Detailed)),
        ],
    ),
    ("Music", &[]),
    (
        "Teleport",
        &[
            line('\u{e707}', "Go to the waypoint", "Set a waypoint on the map first.", Act::Do(Ask::TeleportWaypoint)),
            line('\u{e72a}', "10 m ahead", "Jump ahead, on foot or in a vehicle.", Act::Do(Ask::TeleportForward(10))),
            line('\u{e72a}', "50 m ahead", "Jump ahead, on foot or in a vehicle.", Act::Do(Ask::TeleportForward(50))),
            line('\u{e72a}', "200 m ahead", "Jump ahead, on foot or in a vehicle.", Act::Do(Ask::TeleportForward(200))),
            line('\u{e7a7}', "Undo last teleport", "Go back to where you were.", Act::Do(Ask::TeleportUndo)),
            line('\u{e728}', "Saved spots", "Go to a place you saved.", Act::List(browse::What::Spots)),
            line('\u{e74e}', "Save where I am", "Keep this place in Saved spots.", Act::SaveSpot(false)),
            line('\u{e74e}', "Save the waypoint", "Keep the map waypoint in Saved spots.", Act::SaveSpot(true)),
        ],
    ),
    (
        "Vehicles",
        &[
            line('\u{e804}', "Spawn a vehicle", "Every vehicle in the game, by kind or by name.", Act::List(browse::What::Kinds)),
            line('\u{e77b}', "Get in when it spawns", "Puts you in the driver's seat.", Act::Toggle(Flag::SpawnInside)),
            line('\u{e785}', "Spawn it unlocked", "No locked doors and no hotwiring.", Act::Toggle(Flag::SpawnUnlocked)),
            line('\u{e90f}', "Repair", "Repair the vehicle you are in.", Act::Do(Ask::RepairVehicle)),
            line('\u{e7ad}', "Flip upright", "Put your vehicle back on its wheels.", Act::Do(Ask::FlipVehicle)),
            line('\u{eb51}', "Indestructible", "Repairs the vehicle you are in, constantly.", Act::Toggle(Flag::On(Keep::CarIndestructible))),
            line('\u{ec4a}', "Speed boost", "Use ← → to choose how much faster it goes.", Act::Slider(Slider::Of(Pick::Boost))),
            line('\u{e945}', "Nitro", "Fits a nitro kit and keeps it full.", Act::Toggle(Flag::On(Keep::Nitro))),
            line('\u{ea18}', "Bulletproof tyres", "The tyres can't burst.", Act::Toggle(Flag::On(Keep::Tyres))),
            line('\u{e9ca}', "Infinite fuel", "The tank stays full.", Act::Toggle(Flag::On(Keep::Fuel))),
            line('\u{e9ca}', "Fill the tank", "Fill the tank once.", Act::Do(Ask::Refuel)),
            line('\u{ea99}', "Wash", "Clean the vehicle you are in.", Act::Do(Ask::WashCar)),
            line('\u{e785}', "Unlock", "Unlock the vehicle you are in.", Act::Do(Ask::UnlockCar)),
            line('\u{e81d}', "Remove tracker", "Take the tracker out of your vehicle.", Act::Do(Ask::RemoveTracker)),
        ],
    ),
    (
        "Weapons",
        &[
            line('\u{e81d}', "Get a weapon", "Every weapon in the game, with full ammo.", Act::List(browse::What::Weapons)),
            line('\u{e72c}', "Refill ammo", "Fill up all your weapons.", Act::Do(Ask::RefillAmmo)),
            line('\u{e945}', "Infinite ammo", "Your ammo never runs out.", Act::Toggle(Flag::On(Keep::Ammo))),
        ],
    ),
    (
        "Money and stats",
        &[
            line('\u{e8c7}', "Money", "", Act::Show(Readout::Cash)),
            line('\u{e710}', "Add $1,000", "Added as a reward; it can take a moment.", Act::Do(Ask::AddCash(1_000))),
            line('\u{e710}', "Add $10,000", "Added as a reward; it can take a moment.", Act::Do(Ask::AddCash(10_000))),
            line('\u{e710}', "Add $100,000", "Added as a reward; it can take a moment.", Act::Do(Ask::AddCash(100_000))),
            line('\u{e710}', "Add $1,000,000", "Added as a reward; it can take a moment.", Act::Do(Ask::AddCash(1_000_000))),
            line('\u{e74a}', "Max Lucia's stats", "Saved with your game.", Act::Do(Ask::MaxStats(0))),
            line('\u{e74a}', "Max Jason's stats", "Saved with your game.", Act::Do(Ask::MaxStats(1))),
            line('\u{e72c}', "Auto training", "Keeps both characters' stats at the top.", Act::Toggle(Flag::On(Keep::Stats))),
        ],
    ),
];

fn window(at: usize, len: usize, rows: usize) -> std::ops::Range<usize> {
    let top = at.saturating_sub(rows / 2).min(len.saturating_sub(rows));
    top..(top + rows).min(len)
}

fn grouped(n: i64) -> String {
    let digits = n.to_string();
    let mut out = String::from("$");
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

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
        assert_eq!((menu.page, menu.at), (TELEPORT, 2));
        menu.press(0x51, true);
        assert_eq!((menu.page, menu.at), (PLAYER, 1));
        menu.press(VK_TAB | SHIFTED, true);
        assert_eq!(menu.page, FPS);
        menu.press(0x45, true);
        assert_eq!(menu.page, PLAYER);
        assert!(matches!(menu.press(VK_ESCAPE, true), Shown::Closed));
    }

    #[test]
    fn long_pages_scroll_and_inner_pages_go_back() {
        let mut menu = Leila::new();
        menu.press(VK_F4, false);
        assert_eq!(menu.view().lines.len(), ROWS);
        menu.press(VK_UP, true);
        assert_eq!(menu.at, PAGES[PLAYER].1.len() - 1);
        let view = menu.view();
        assert!(matches!(&view.lines[ROWS - 1], aurora::Line::Item { picked: true, text, .. } if text == "Clean up"));
        menu.at = 5;
        menu.press(VK_RETURN, true);
        assert_eq!((menu.page, menu.at), (MONEY, 1), "the balance itself is not a choice");
        menu.press(VK_UP, true);
        assert_eq!(menu.at, 7);
        assert!(matches!(menu.press(VK_ESCAPE, true), Shown::Same));
        assert_eq!((menu.page, menu.at), (PLAYER, 5));
        menu.press(VK_TAB, true);
        assert_eq!(menu.page, TELEPORT);
    }

    #[test]
    fn everything_turned_on_is_turned_off_again() {
        let mut menu = Leila::new();
        menu.enter(PLAYER);
        for page in [PLAYER, WORLD, VEHICLES, WEAPONS, MONEY] {
            menu.enter(page);
            for at in 0..PAGES[page].1.len() {
                menu.at = at;
                if matches!(PAGES[page].1[at].act, Act::Toggle(_) | Act::Slider(_)) {
                    menu.press(VK_RIGHT, true);
                }
            }
        }
        assert!(!menu.weather_kept, "picking a weather keeps it, the switch lets it go");
        menu.flip(Flag::WeatherKept);
        assert_eq!(menu.count_on(), KEEPS.len() + 3 + PICKS.len());
        menu.enter(INFO);
        assert_eq!(menu.at, 7);
        menu.press(VK_RETURN, true);
        assert_eq!(menu.count_on(), 0);
        assert_eq!(menu.picks, USUAL);
    }

    #[test]
    fn money_reads_in_thousands() {
        assert_eq!([0, 999, 1000, 1_234_567].map(grouped), ["$0", "$999", "$1,000", "$1,234,567"]);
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
    focus: [usize; PAGES.len()],
    never_wanted: bool,
    clock_paused: bool,
    weather_kept: bool,
    spawn_inside: bool,
    spawn_unlocked: bool,
    on: [bool; KEEPS.len()],
    picks: [usize; PICKS.len()],
    browse: Option<browse::Browse>,
    preloaded: bool,
    told: Option<(String, Instant)>,
    wanted: i32,
    hour: i32,
    weather: usize,
    said: (u64, String, Option<Instant>),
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
            focus: [0; PAGES.len()],
            never_wanted: false,
            clock_paused: false,
            weather_kept: false,
            spawn_inside: true,
            spawn_unlocked: true,
            on: [false; KEEPS.len()],
            picks: USUAL,
            browse: None,
            preloaded: false,
            told: None,
            wanted: 0,
            hour: 12,
            weather: 0,
            said: (0, String::new(), None),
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
            Flag::WeatherKept => self.weather_kept,
            Flag::SpawnInside => self.spawn_inside,
            Flag::SpawnUnlocked => self.spawn_unlocked,
            Flag::On(keep) => self.on[keep as usize],
            Flag::Detailed => crate::overlay::perf::size() == crate::overlay::perf::Size::Medium,
            Flag::Fps => crate::overlay::perf::size() != crate::overlay::perf::Size::Off,
        }
    }

    fn slider(&self, slider: Slider) -> String {
        match slider {
            Slider::Wanted => format!("{}", self.wanted),
            Slider::Hour => format!("{:02}:00", self.hour),
            Slider::Weather => WEATHERS[self.weather].to_owned(),
            Slider::Of(pick) => pick.choices()[self.picks[pick as usize]].0.to_owned(),
        }
    }

    fn readout(status: &Status, what: Readout) -> String {
        let dash = || "-".to_owned();
        match what {
            Readout::Position => status.position.map_or_else(dash, |p| format!("{:.0}, {:.0}, {:.0}", p[0], p[1], p[2])),
            Readout::Clock => status.clock.map_or_else(dash, |(h, m)| format!("{h:02}:{m:02}")),
            Readout::Weather => status.weather.clone().unwrap_or_else(dash),
            Readout::Wanted => status.wanted.map_or_else(dash, |w| w.to_string()),
            Readout::Red => status.red.map_or_else(dash, |w| w.to_string()),
            Readout::Cash => status.cash.map_or_else(dash, grouped),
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
            Flag::WeatherKept => {
                self.weather_kept = !self.weather_kept;
                Self::ask(if self.weather_kept { Ask::WeatherFreeze } else { Ask::WeatherFree });
            }
            Flag::SpawnInside => self.spawn_inside = !self.spawn_inside,
            Flag::SpawnUnlocked => self.spawn_unlocked = !self.spawn_unlocked,
            Flag::On(keep) => {
                let on = &mut self.on[keep as usize];
                *on = !*on;
                Self::ask(Ask::Keep(keep, *on));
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

    fn count_on(&self) -> usize {
        let single = [self.never_wanted, self.clock_paused, self.weather_kept];
        let picked = self.picks.iter().zip(USUAL).filter(|(now, usual)| **now != *usual).count();
        single.iter().chain(&self.on).filter(|on| **on).count() + picked
    }

    fn all_off(&mut self) {
        for flag in [Flag::NeverWanted, Flag::ClockPaused, Flag::WeatherKept].into_iter().chain(KEEPS.map(Flag::On)) {
            if self.flag(flag) {
                self.flip(flag);
            }
        }
        for pick in PICKS {
            let usual = USUAL[pick as usize];
            if self.picks[pick as usize] != usual {
                self.picks[pick as usize] = usual;
                Self::ask(pick.ask(usual));
            }
        }
    }

    fn said(&mut self) -> Option<String> {
        if let Some((text, when)) = &self.told {
            if when.elapsed() < SAID_FOR {
                return Some(text.clone());
            }
            self.told = None;
        }
        if let Some(a) = ACTIONS.get() {
            let (number, text) = (a.last)();
            if number != self.said.0 {
                self.said = (number, text, Some(Instant::now()));
            }
        }
        match self.said {
            (_, ref text, Some(when)) if !text.is_empty() && when.elapsed() < SAID_FOR => Some(text.clone()),
            _ => None,
        }
    }

    fn visible_lines(&mut self) -> &'static [Line] {
        let lines = PAGES[self.page].1;
        let lines = if self.page == FPS && !self.flag(Flag::Fps) { &lines[..1] } else { lines };
        self.at = self.at.min(lines.len().saturating_sub(1));
        lines
    }

    fn step(&mut self, by: usize) {
        let lines = self.visible_lines();
        for _ in 0..lines.len() {
            self.at = (self.at + by) % lines.len();
            if !matches!(lines[self.at].act, Act::Show(_)) {
                break;
            }
        }
    }

    fn view(&mut self) -> View {
        if self.page == MUSIC {
            return self.music_view();
        }
        if self.browse.is_some() {
            return self.browse_view();
        }
        let lines = self.visible_lines();
        let status = if lines.iter().any(|l| matches!(l.act, Act::Show(..))) { Self::status() } else { Status::default() };
        let shown = window(self.at, lines.len(), ROWS);
        let scroll = (lines.len() > ROWS).then_some((shown.start, lines.len()));
        let items = shown
            .map(|n| {
                let Line { icon, label, act, .. } = lines[n];
                let picked = n == self.at;
                let (detail, state) = match act {
                    Act::Page(_) | Act::List(_) => ("\u{4}".to_owned(), None),
                    Act::Do(_) | Act::SaveSpot(_) => (String::new(), None),
                    Act::AllOff => (format!("{} on", self.count_on()), None),
                    Act::Toggle(Flag::Detailed) => {
                        let size = ["Off", "Normal", "Detailed"][crate::overlay::perf::size() as usize];
                        (if picked { format!("\u{3} {size} \u{4}") } else { size.to_owned() }, None)
                    }
                    Act::Toggle(f) => (String::new(), Some(self.flag(f))),
                    Act::Slider(Slider::Wanted) => (format!("{STARS}{}", self.wanted), None),
                    Act::Slider(s) => (if picked { format!("\u{3} {} \u{4}", self.slider(s)) } else { self.slider(s) }, None),
                    Act::Show(r) => (plain(&Self::readout(&status, r)), None),
                };
                aurora::Line::Item { text: label.to_owned(), detail, state, picked, icon }
            })
            .collect();
        let action = match lines[self.at].act {
            Act::Slider(_) | Act::Toggle(Flag::Detailed) => ("← →", "Adjust"),
            Act::Toggle(_) => ("Enter", "Toggle"),
            Act::Page(_) | Act::List(_) => ("Enter", "Open"),
            _ => ("Enter", "Apply"),
        };
        View {
            page: self.page,
            name: "Leila".to_owned(),
            cap: "F4".to_owned(),
            subtitle: lines[self.at].help.to_owned(),
            lines: items,
            note: self.said().map(|s| plain(&s)).unwrap_or_default(),
            keys: [("↑ ↓", "Move"), action, ("Esc", if self.inner() { "Back" } else { "Close" })]
                .map(|(key, name)| (key.to_owned(), name.to_owned()))
                .into(),
            scroll,
            ..View::default()
        }
    }

    fn inner(&self) -> bool {
        self.browse.is_some() || self.page == MONEY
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
            Slider::Of(pick) => {
                let (at, last) = (&mut self.picks[pick as usize], pick.choices().len() - 1);
                let to = at.saturating_add_signed(by as isize).min(last);
                if to != *at {
                    *at = to;
                    Self::ask(pick.ask(to));
                }
            }
            Slider::Weather => {
                self.weather = (self.weather as i32 + by).rem_euclid(WEATHERS.len() as i32) as usize;
                self.weather_kept = true;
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
        self.naming = None;
        self.close_list();
        self.focus[self.page] = self.at;
        if page == MONEY {
            self.back.push((self.page, self.at));
            (self.page, self.at) = (page, self.focus[page]);
            return self.settle();
        }
        self.back.clear();
        let index = PAGES[0].1.iter().position(|l| matches!(l.act, Act::Page(p) if p == page)).unwrap_or(0);
        self.back.push((0, index));
        (self.page, self.at) = (page, self.focus[page]);
        self.settle();
    }

    fn settle(&mut self) {
        if self.visible_lines().get(self.at).is_some_and(|l| matches!(l.act, Act::Show(_))) {
            self.step(1);
        }
    }

    fn click(&mut self) -> Shown {
        let hit = plum::hit(self.page);
        if self.browse.is_some() {
            return self.browse_click(hit);
        }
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
            Some(plum::Hit::Row(i, x)) => {
                let lines = self.visible_lines();
                let i = window(self.at, lines.len(), ROWS).start + i;
                let Some(line) = lines.get(i).filter(|l| !matches!(l.act, Act::Show(_))) else { return Shown::Same };
                self.at = i;
                if matches!(line.act, Act::Slider(Slider::Wanted)) && (395.0..570.0).contains(&x) {
                    self.wanted = 1 + ((x - 395.0) / 35.0) as i32;
                    Self::ask(Ask::SetWanted(self.wanted));
                } else if matches!(line.act, Act::Slider(..)) {
                    return self.press(if x < 490.0 { VK_LEFT } else { VK_RIGHT }, true);
                } else {
                    return self.press(VK_RETURN, true);
                }
            }
            _ => {}
        }
        Shown::Same
    }

    fn press(&mut self, vk: u16, open: bool) -> Shown {
        if vk == VK_F4 {
            if !open && self.page == 0 {
                if let Act::Page(page) = PAGES[0].1[self.at].act {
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
        let editing = self.naming.is_some() || self.search_mode || !self.search.is_empty();
        if !editing && matches!(vk, 0x51 | 0x45) {
            return self.press(if vk == 0x51 { VK_TAB | SHIFTED } else { VK_TAB }, true);
        }
        if self.page == MUSIC && vk == 0xBF && self.naming.is_none() {
            self.search_mode = true;
            return Shown::Same;
        }
        if vk == VK_ESCAPE && !editing && !self.inner() && !(self.page == MUSIC && self.open_group.is_some()) {
            return Shown::Closed;
        }
        if self.naming.is_none() && (vk & !SHIFTED == VK_TAB || self.page == INFO && matches!(vk, VK_LEFT | VK_RIGHT)) {
            let pages = PAGES[0].1;
            let index = self.back.first().map_or(self.at, |&(_, at)| at);
            let step = if vk == VK_LEFT || vk & SHIFTED != 0 { pages.len() - 1 } else { 1 };
            if let Act::Page(to) = pages[(index + step) % pages.len()].act {
                self.enter(to);
            }
            return Shown::Same;
        }
        if self.browse.is_some() {
            return self.browse_press(vk);
        }
        if self.page == MUSIC {
            return self.music_press(vk);
        }
        let lines = self.visible_lines();
        let act = lines[self.at].act;
        match vk {
            VK_LEFT | VK_RIGHT if self.page == 0 => self.step(if vk == VK_LEFT { lines.len() - 1 } else { 1 }),
            VK_UP => self.step(lines.len() - 1),
            VK_DOWN => self.step(1),
            VK_LEFT | VK_RIGHT => match act {
                Act::Slider(s) => self.slide(s, if vk == VK_LEFT { -1 } else { 1 }),
                Act::Toggle(f) => self.flip(f),
                _ => {}
            },
            VK_ESCAPE | VK_BACK => match self.back.pop() {
                Some((page, at)) => {
                    self.focus[self.page] = self.at;
                    (self.page, self.at) = (page, at);
                }
                None => return Shown::Closed,
            },
            VK_RETURN => match act {
                Act::Page(to) => self.enter(to),
                Act::List(what) => self.open_list(what),
                Act::Do(ask) => {
                    if let Ask::SetTime(hour, _) = ask {
                        self.hour = hour;
                    }
                    if ask == Ask::ClearAll {
                        self.wanted = 0;
                    }
                    Self::ask(ask);
                }
                Act::SaveSpot(waypoint) => self.save_spot(waypoint),
                Act::AllOff => self.all_off(),
                Act::Slider(s) => self.slide(s, 1),
                Act::Toggle(f) => self.flip(f),
                Act::Show(..) => {}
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
        let item = |text: String, detail: String, picked: bool| {
            let icon = if text.starts_with("/ ") || text.starts_with("Search") { '\u{e721}' } else { '\u{e8d6}' };
            aurora::Line::Item { text, detail, state: None, picked, icon }
        };
        let rows = ROWS - 1;
        let window = |at: usize, len: usize| window(at, len, rows);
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
            scroll: None,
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
        if SETTINGS_OPEN.load(Ordering::Relaxed) && OPEN.swap(false, Ordering::Relaxed) {
            self.hidden();
        }
        for vk in pressed {
            self.pad_active = vk & PAD_EVENT != 0;
            match self.press(vk & !PAD_EVENT, Self::open()) {
                Shown::Same => {}
                Shown::Open => {
                    SETTINGS_OPEN.store(false, Ordering::Relaxed);
                    OPEN.store(true, Ordering::Relaxed);
                }
                Shown::Closed => {
                    OPEN.store(false, Ordering::Relaxed);
                    pad(0);
                    self.hidden();
                }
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
