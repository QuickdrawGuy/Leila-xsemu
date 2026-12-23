#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
fn near_stub(at: usize) -> Option<usize> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
    let at = at & !0xffff;
    (0x10_0000..0x7000_0000).step_by(0x10_0000).flat_map(|d| [at.checked_sub(d), at.checked_add(d)]).flatten().find_map(|place| {
        let got = unsafe { VirtualAlloc(place as *const _, 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        (got != 0).then_some(got)
    })
}

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;

pub fn wanted() -> bool {
    std::env::var_os("LEILA_MOD_MENU").is_none_or(|v| v != "0")
}

struct Pattern(Vec<Option<u8>>);

impl Pattern {
    fn parse(text: &str) -> Option<Pattern> {
        let bytes: Option<Vec<Option<u8>>> = text
            .split_ascii_whitespace()
            .map(|t| if t == "??" { Some(None) } else { u8::from_str_radix(t, 16).ok().map(Some) })
            .collect();
        bytes.filter(|b| !b.is_empty()).map(Pattern)
    }

    fn find(&self, bytes: &[u8], most: usize) -> Vec<usize> {
        let p = &self.0;
        let mut out = Vec::new();
        if p.is_empty() || bytes.len() < p.len() {
            return out;
        }
        let prefix_len = p.iter().take_while(|b| b.is_some()).count();
        if prefix_len > 0 {
            let prefix: Vec<u8> = p[..prefix_len].iter().map(|b| b.unwrap_or(0)).collect();
            let finder = memchr::memmem::Finder::new(&prefix);
            let hay_end = bytes.len() - (p.len() - prefix_len);
            let mut start = 0;
            while start < hay_end {
                let Some(k) = finder.find(&bytes[start..hay_end]) else { break };
                let at = start + k;
                if p.iter().enumerate().all(|(j, b)| b.is_none_or(|b| bytes[at + j] == b)) {
                    out.push(at);
                    if out.len() >= most {
                        break;
                    }
                }
                start = at + 1;
            }
            return out;
        }
        let Some(first) = p.iter().position(Option::is_some) else { return Vec::new() };
        let lead = p[first].unwrap_or(0);
        let mut i = first;
        while i + p.len() - first <= bytes.len() {
            match memchr::memchr(lead, &bytes[i..bytes.len() - (p.len() - first) + 1]) {
                Some(k) => i += k,
                None => break,
            }
            let at = i - first;
            if p.iter().enumerate().all(|(j, b)| b.is_none_or(|b| bytes[at + j] == b)) {
                out.push(at);
                if out.len() >= most {
                    break;
                }
            }
            i += 1;
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Site {
    HookCall,
    CheatsUpdate,
    Defer,
    CheatDispatch,
    CheatTable,
    PlayerPed,
    WantedSet,
    WantedGet,
    WantedLevelAt,
    ClockSet,
    ClockTime,
    ClockPaused,
    WeatherForce,
    WeatherClear,
    Weather,
    WeatherPrev,
    WeatherNext,
    WeatherForced,
    WeatherTypes,
    PlayerVehicle,
}

pub const SITES: usize = Site::PlayerVehicle as usize + 1;

pub const CHEAT_QUEUE: u32 = 4;
pub const CHEATS: u32 = 16;
pub const ENTITY_ID_AT: usize = 0x9c;
pub const ENTITY_POSITION_AT: usize = 0x70;
pub const ENTITY_FORWARD_AT: usize = 0x50;
pub const WEATHER_TYPE_STRIDE: usize = 0x38;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Take {
    At(usize),
    Back(usize),
    Rel { at: usize, next: usize },
    Number(usize),
}

struct Place {
    what: &'static str,
    pattern: &'static str,
    takes: &'static [(Site, Take)],
}

const PLACES: &[Place] = &[
    Place {
        what: "the update step that reads the cheat buttons",
        pattern: "48 83 EC 28 E8 07 00 00 00 B0 01 48 83 C4 28 C3 56 57 53 48 83 EC 30 8B 35",
        takes: &[(Site::HookCall, Take::At(4)), (Site::CheatsUpdate, Take::At(16))],
    },
    Place {
        what: "the deferred call of a typed cheat",
        pattern: "B9 04 00 00 00 4C 8D 0D ?? ?? ?? ?? C6 05 ?? ?? ?? ?? 01 48 89 02 4C 89 42 08 4C 8D 05 ?? ?? ?? ?? \
                  4C 89 4A 10 C7 00 00 00 00 00 4C 89 42 18 E8 ?? ?? ?? ??",
        takes: &[(Site::Defer, Take::Rel { at: 48, next: 52 })],
    },
    Place {
        what: "the cheat dispatcher",
        pattern: "8B 01 48 8D 48 F0 48 83 F9 03 73 0C 48 8D 0D ?? ?? ?? ?? 80 34 08 01 C3 48 8D 0D ?? ?? ?? ?? 48 FF 24 C1",
        takes: &[(Site::CheatDispatch, Take::At(0)), (Site::CheatTable, Take::Rel { at: 27, next: 31 })],
    },
    Place {
        what: "the function that gives the player's position",
        pattern: "48 83 EC 38 48 8B 05 ?? ?? ?? ?? 48 89 CA 48 85 C0 74 1B C5 F8 28 40 70",
        takes: &[(Site::PlayerPed, Take::Rel { at: 7, next: 11 })],
    },
    Place {
        what: "the function that sets a ped's wanted level",
        pattern: "8B 9E 9C 00 00 00 40 8A AC 24 ?? ?? ?? ?? 89 D7 45 89 C7 45 89 CD 89 D9 E8 ?? ?? ?? ?? 48 85 C0 \
                  0F 84 ?? ?? ?? ?? 44 8B A0 ?? ?? 00 00",
        takes: &[
            (Site::WantedSet, Take::Back(39)),
            (Site::WantedGet, Take::Rel { at: 25, next: 29 }),
            (Site::WantedLevelAt, Take::Number(41)),
        ],
    },
    Place {
        what: "the function that sets the time of day",
        pattern: "56 57 53 48 83 EC 50 C5 FC 10 05 ?? ?? ?? ?? 45 89 C1 41 89 D0 89 CA 48 8D 74 24 30 48 8D 0D ?? ?? ?? ?? 48 8D 3D",
        takes: &[(Site::ClockSet, Take::At(0)), (Site::ClockTime, Take::Rel { at: 31, next: 35 })],
    },
    Place {
        what: "the function that gives the length of a game minute",
        pattern: "80 3D ?? ?? ?? ?? 00 8B 05 ?? ?? ?? ?? 75 ?? C5 FA 10 05 ?? ?? ?? ?? C5 F0 57 C9 31 C9 C5 FA 59",
        takes: &[(Site::ClockPaused, Take::Rel { at: 2, next: 7 })],
    },
    Place {
        what: "the function that forces a weather type",
        pattern: "56 57 48 83 EC 28 39 0D ?? ?? ?? ?? 76 ?? 89 D6 89 CF E8 ?? ?? ?? ?? 89 F2 89 F9 C7 05 ?? ?? ?? ?? \
                  00 00 00 00 83 E2 02 D1 EA E8 ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? ?? \
                  89 3D ?? ?? ?? ?? 89 3D ?? ?? ?? ?? 89 3D ?? ?? ?? ??",
        takes: &[
            (Site::WeatherForce, Take::At(0)),
            (Site::Weather, Take::Rel { at: 8, next: 12 }),
            (Site::WeatherPrev, Take::Rel { at: 61, next: 65 }),
            (Site::WeatherNext, Take::Rel { at: 67, next: 71 }),
            (Site::WeatherForced, Take::Rel { at: 73, next: 77 }),
        ],
    },
    Place {
        what: "the function that lets the weather run again",
        pattern: "48 83 EC 28 C5 F0 57 C9 B9 FF FF FF FF 41 B0 01 C7 05 ?? ?? ?? ?? FF FF FF FF E8",
        takes: &[(Site::WeatherClear, Take::At(0))],
    },
    Place {
        what: "a read of the current weather type's name",
        pattern: "48 8B 0D ?? ?? ?? ?? 48 8D 54 24 ?? 66 41 B8 00 80 C5 F8 2E 05 ?? ?? ?? ?? 0F 97 C0 48 81 C6 ?? ?? ?? ?? \
                  8B 84 87 ?? ?? 00 00 48 6B C0 38 8B 04 01",
        takes: &[(Site::WeatherTypes, Take::Rel { at: 3, next: 7 })],
    },
    Place {
        what: "the function that records the vehicle the player is in",
        pattern: "56 57 48 83 EC 38 48 89 CE 48 8D 0D ?? ?? ?? ?? 48 89 F2 E8 ?? ?? ?? ?? 48 85 F6 0F 84 ?? ?? ?? ?? \
                  48 89 F1 E8 ?? ?? ?? ?? 84 C0 0F 85",
        takes: &[(Site::PlayerVehicle, Take::Rel { at: 12, next: 16 })],
    },
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sites {
    found: [Option<usize>; SITES],
    pub missing: Vec<String>,
}

impl Sites {
    pub fn get(&self, site: Site) -> Option<usize> {
        self.found[site as usize]
    }

    pub fn count(&self) -> usize {
        self.found.iter().flatten().count()
    }

    pub fn has(&self, sites: &[Site]) -> bool {
        sites.iter().all(|s| self.get(*s).is_some())
    }
}

fn once(pattern: &Pattern, code: &[(usize, &[u8])]) -> Result<(usize, usize), &'static str> {
    let mut found = None;
    for (section, &(start, bytes)) in code.iter().enumerate() {
        for offset in pattern.find(bytes, 2) {
            if found.is_some() {
                return Err("is there more than once");
            }
            found = Some((section, start + offset));
        }
    }
    found.ok_or("is not there")
}

pub fn resolve(code: &[(usize, &[u8])], image_size: usize) -> Sites {
    resolve_some(code, image_size, None)
}

pub fn resolve_some(code: &[(usize, &[u8])], image_size: usize, wanted: Option<&[Site]>) -> Sites {
    let mut sites = Sites::default();
    for place in PLACES {
        if wanted.is_some_and(|wanted| !place.takes.iter().any(|(site, _)| wanted.contains(site))) {
            continue;
        }
        let Some(pattern) = Pattern::parse(place.pattern) else {
            sites.missing.push(format!("{}: its pattern does not read", place.what));
            continue;
        };
        let (section, at) = match once(&pattern, code) {
            Ok(found) => found,
            Err(why) => {
                sites.missing.push(format!("{}: its code {why} in this executable", place.what));
                continue;
            }
        };
        let (start, bytes) = code[section];
        let here = &bytes[at - start..];
        let u32_at = |offset: usize| -> Option<u32> {
            Some(u32::from_le_bytes(here.get(offset..offset + 4)?.try_into().ok()?))
        };
        let taken: Option<Vec<(Site, usize)>> = place
            .takes
            .iter()
            .map(|&(site, take)| {
                let value = match take {
                    Take::At(offset) => at + offset,
                    Take::Back(offset) => at.checked_sub(offset).filter(|start| start.is_multiple_of(16))?,
                    Take::Rel { at: disp, next } => {
                        let target = (at + next) as i64 + i64::from(u32_at(disp)? as i32);
                        usize::try_from(target).ok().filter(|t| *t > 0 && *t < image_size)?
                    }
                    Take::Number(offset) => u32_at(offset)? as usize,
                };
                Some((site, value))
            })
            .collect();
        match taken {
            Some(taken) => taken.into_iter().for_each(|(site, value)| sites.found[site as usize] = Some(value)),
            None => sites.missing.push(format!("{}: it does not lead where it should", place.what)),
        }
    }
    sites
}

pub unsafe fn find(base: usize, info: &leila_pe::ImageInfo, wanted: Option<&[Site]>) -> Sites {
    let code: Vec<(usize, &[u8])> = info
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
        .filter(|s| u64::from(s.rva) + u64::from(s.virtual_size) <= u64::from(info.size_of_image))
        .map(|s| {
            let (start, len) = (s.rva as usize, s.virtual_size as usize);
            (start, unsafe { std::slice::from_raw_parts((base + start) as *const u8, len) })
        })
        .collect();
    resolve_some(&code, info.size_of_image as usize, wanted)
}

fn far_jump(to: usize) -> [u8; 14] {
    let mut code = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    code[6..].copy_from_slice(&(to as u64).to_le_bytes());
    code
}

fn call_distance(call: usize, to: usize) -> Option<[u8; 4]> {
    i32::try_from(to as i64 - (call as i64 + 5)).ok().map(i32::to_le_bytes)
}

#[cfg(windows)]
pub unsafe fn install(base: usize, info: &leila_pe::ImageInfo, hook: usize) -> (Sites, Result<(), String>) {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let sites = unsafe { find(base, info, None) };
    let (Some(call), Some(_), Some(_)) =
        (sites.get(Site::HookCall), sites.get(Site::CheatsUpdate), sites.get(Site::Defer))
    else {
        return (sites, Err("the title's cheat update or its deferred call was not found".into()));
    };
    let Some(stub) = near_stub(base + call) else {
        return (sites, Err("no free memory near the title's code for the hook".into()));
    };
    let Some(distance) = call_distance(base + call, stub) else {
        return (sites, Err("the hook's code is out of reach of the call".into()));
    };
    unsafe { std::ptr::copy_nonoverlapping(far_jump(hook).as_ptr(), stub as *mut u8, 14) };
    let at = base + call + 1;
    let there = unsafe { std::slice::from_raw_parts(at as *const u8, 4) };
    if there != [0x07, 0, 0, 0] {
        return (sites, Err("the cheat update's call is not the one expected".into()));
    }
    let mut old = 0;
    unsafe {
        if VirtualProtect(at as *const _, 4, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return (sites, Err("the call could not be made writable".into()));
        }
        std::ptr::copy_nonoverlapping(distance.as_ptr(), at as *mut u8, 4);
        VirtualProtect(at as *const _, 4, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, 4);
    }
    (sites, Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Heal,
    WantedUp,
    WantedDown,
    ClearWanted,
    NeverWanted(bool),
    Vehicle(u32),
    HourForward,
    HourBack,
    ClockPaused(bool),
    WeatherNext,
    WeatherFree,
    SetWanted(i32),
    SetTime(i32, i32),
    Weather(usize),
    WeatherFreeze,
    SavePosition,
    TeleportSaved,
    TeleportForward(i32),
}

pub const WEATHER_NAMES: [&str; 9] = ["EXTRASUNNY", "CLEAR", "CLOUDS", "OVERCAST", "FOGGY", "RAIN", "THUNDER", "SMOG", "WINDY"];

pub fn joaat(name: &str) -> u32 {
    let mut h = 0u32;
    for c in name.to_ascii_lowercase().bytes() {
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub position: Option<[f32; 3]>,
    pub clock: Option<(i32, i32)>,
    pub weather: Option<String>,
    pub wanted: Option<i32>,
}

#[repr(C)]
struct Closure {
    data: *mut u32,
    call: unsafe extern "win64" fn(*mut u32),
    copy: unsafe extern "win64" fn(*mut u32, *const u32),
    drop: unsafe extern "win64" fn(*mut u32),
}

struct Game {
    base: usize,
    size: usize,
    sites: Sites,
    cheats_update: unsafe extern "win64" fn(),
    defer: unsafe extern "win64" fn(u32, *const Closure),
}

static GAME: std::sync::OnceLock<Game> = std::sync::OnceLock::new();
static QUEUE: std::sync::Mutex<std::collections::VecDeque<Action>> = std::sync::Mutex::new(std::collections::VecDeque::new());
static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static NEVER_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ONLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
static TICKET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static INFO: std::sync::Mutex<Option<Info>> = std::sync::Mutex::new(None);
static SAVED: std::sync::Mutex<Option<[f32; 3]>> = std::sync::Mutex::new(None);
static WARP: std::sync::Mutex<Option<([f32; 3], u32)>> = std::sync::Mutex::new(None);
const WARP_FRAMES: u32 = 20;

const CHEAT_HEALTH: u32 = 2;
const CHEAT_VEHICLES: u32 = 7;

const VEHICLE_MODELS: [u64; 9] = [
    0x1d27_91ce_e56c_976b,
    0x3b9b_283a_5603_d341,
    0x4e86_41a5_68ee_2d15,
    0x71c4_65a1_4056_5342,
    0xc39f_87f8_ecbd_a3fb,
    0x1d27_91ce_e56c_976b,
    0x76e8_a9ba_e0c0_7d92,
    0x53b4_cee6_bf57_a0ac,
    0x10d3_23d5_55ac_74db,
];

const MODEL_LOOKUP: (usize, [u8; 7]) = (0x00b_f810, [0x56, 0x57, 0x55, 0x53, 0x48, 0x85, 0xc9]);
const MODEL_REQUEST: (usize, [u8; 9]) = (0x3b2_5440, [0x56, 0x48, 0x83, 0xec, 0x60, 0x89, 0x54, 0x24, 0x48]);
const MODEL_LOADED: (usize, [u8; 8]) = (0x51e_7ff0, [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce]);
const MODEL_RELEASE: (usize, [u8; 8]) = (0x52d_56f0, [0x56, 0x48, 0x83, 0xec, 0x20, 0x0f, 0xb7, 0x01]);
const VEHICLE_WAIT: u32 = 300;

static LOADING: std::sync::Mutex<Option<(u32, [u8; 16], u32)>> = std::sync::Mutex::new(None);

#[cfg(windows)]
fn read(address: usize, out: &mut [u8]) -> bool {
    let mut got = 0usize;
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            address as *const _,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut got,
        )
    } != 0;
    ok && got == out.len()
}

#[cfg(windows)]
fn read_u32(address: usize) -> Option<u32> {
    let mut b = [0u8; 4];
    read(address, &mut b).then(|| u32::from_le_bytes(b))
}

#[cfg(windows)]
fn read_u64(address: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    read(address, &mut b).then(|| u64::from_le_bytes(b))
}

#[cfg(windows)]
impl Game {
    fn at(&self, site: Site) -> Option<usize> {
        self.sites.get(site).map(|rva| self.base + rva)
    }

    fn ped(&self) -> Option<usize> {
        let ped = read_u64(self.at(Site::PlayerPed)?)? as usize;
        (ped > 0x10000).then_some(ped)
    }

    fn clock(&self) -> Option<(i32, i32, i32)> {
        let at = self.at(Site::ClockTime)?;
        let n = |i: usize| read_u32(at + i * 4).map(|v| v as i32);
        let (h, m, s) = (n(0)?, n(1)?, n(2)?);
        ((0..24).contains(&h) && (0..60).contains(&m) && (0..60).contains(&s)).then_some((h, m, s))
    }

    fn vector(address: usize) -> Option<[f32; 3]> {
        let v = [0, 1, 2].map(|i| read_u32(address + i * 4).map(f32::from_bits));
        let v = [v[0]?, v[1]?, v[2]?];
        v.iter().all(|c| c.is_finite() && c.abs() < 1.0e6).then_some(v)
    }

    fn position(&self) -> Option<[f32; 3]> {
        Self::vector(self.ped()? + ENTITY_POSITION_AT)
    }

    fn forward(&self) -> Option<[f32; 3]> {
        Self::vector(self.ped()? + ENTITY_FORWARD_AT)
    }

    fn weather_hashes(&self) -> Option<Vec<u32>> {
        let count = read_u32(self.at(Site::Weather)?)? as usize;
        let types = read_u64(self.at(Site::WeatherTypes)?)? as usize;
        if count == 0 || count > 256 || types < 0x10000 {
            return None;
        }
        (0..count).map(|i| read_u32(types + i * WEATHER_TYPE_STRIDE)).collect()
    }

    unsafe fn force_weather(&self, index: u32) -> Result<String, String> {
        let force = self.at(Site::WeatherForce).ok_or("not found in this game build")?;
        let force: unsafe extern "win64" fn(u32, u32) = unsafe { std::mem::transmute(force) };
        unsafe { force(index, 0) };
        Ok("weather set".into())
    }

    unsafe fn info(&self) -> Info {
        let weather = (|| {
            let hashes = self.weather_hashes()?;
            let next = read_u32(self.at(Site::WeatherNext)?)? as usize;
            let h = *hashes.get(next)?;
            Some(WEATHER_NAMES.iter().find(|n| joaat(n) == h).map_or_else(|| format!("type {}", next + 1), |n| (*n).to_owned()))
        })();
        Info {
            position: self.position(),
            clock: self.clock().map(|(h, m, _)| (h, m)),
            weather,
            wanted: self.ped().and_then(|ped| unsafe { self.wanted_level(ped) }),
        }
    }

    fn weather(&self) -> Option<(u32, u32)> {
        let count = read_u32(self.at(Site::Weather)?)?;
        let next = read_u32(self.at(Site::WeatherNext)?)?;
        (1..=256).contains(&count).then_some((count, next))
    }

    unsafe fn wanted_level(&self, ped: usize) -> Option<i32> {
        let get: unsafe extern "win64" fn(u32) -> usize = unsafe { std::mem::transmute(self.at(Site::WantedGet)?) };
        let id = read_u32(ped + ENTITY_ID_AT)?;
        let state = unsafe { get(id) };
        if state < 0x10000 {
            return None;
        }
        read_u32(state + self.sites.get(Site::WantedLevelAt)?).map(|l| l as i32)
    }

    fn function<const N: usize>(&self, (rva, bytes): (usize, [u8; N])) -> Option<usize> {
        let mut there = [0u8; N];
        (rva + N <= self.size && read(self.base + rva, &mut there) && there == bytes).then_some(self.base + rva)
    }

    unsafe fn vehicle(&self, n: u32) -> Result<String, String> {
        let model = *VEHICLE_MODELS.get(n as usize).ok_or("no such vehicle")?;
        self.ped().ok_or("no player yet")?;
        let (Some(lookup), Some(request)) = (self.function(MODEL_LOOKUP), self.function(MODEL_REQUEST)) else {
            return unsafe { self.cheat(CHEAT_VEHICLES + n) };
        };
        let mut loading = LOADING.lock().unwrap_or_else(|e| e.into_inner());
        if loading.is_some() {
            return Err("a vehicle is still loading".into());
        }
        let mut index: u32 = 0x3f_ffff;
        let lookup: unsafe extern "win64" fn(u64, *mut u32, u32) = unsafe { std::mem::transmute(lookup) };
        unsafe { lookup(model, &mut index, 0) };
        if !index & 0x3f_ffff == 0 {
            return Err("this game build has no such vehicle".into());
        }
        let mut handle = [0u8; 16];
        let request: unsafe extern "win64" fn(*mut u8, u32) -> *mut u8 = unsafe { std::mem::transmute(request) };
        unsafe { request(handle.as_mut_ptr(), index) };
        *loading = Some((CHEAT_VEHICLES + n, handle, VEHICLE_WAIT));
        Ok("vehicle loading".into())
    }

    unsafe fn vehicle_wait(&self) {
        let mut loading = LOADING.lock().unwrap_or_else(|e| e.into_inner());
        let Some((cheat, mut handle, left)) = *loading else { return };
        let (Some(loaded), Some(release)) = (self.function(MODEL_LOADED), self.function(MODEL_RELEASE)) else {
            *loading = None;
            return;
        };
        let loaded: unsafe extern "win64" fn(*mut u8) -> bool = unsafe { std::mem::transmute(loaded) };
        let release: unsafe extern "win64" fn(*mut u8) = unsafe { std::mem::transmute(release) };
        let said = if unsafe { loaded(handle.as_mut_ptr()) } {
            Some(match unsafe { self.cheat(cheat) } {
                Ok(_) => "vehicle spawned".to_owned(),
                Err(why) => format!("not done: {why}"),
            })
        } else if left <= 1 {
            Some("not done: the vehicle did not load in time".to_owned())
        } else {
            None
        };
        match said {
            Some(said) => {
                unsafe { release(handle.as_mut_ptr()) };
                *loading = None;
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = said;
            }
            None => *loading = Some((cheat, handle, left - 1)),
        }
    }

    unsafe fn cheat(&self, number: u32) -> Result<String, String> {
        let (Some(dispatch), Some(table)) = (self.at(Site::CheatDispatch), self.at(Site::CheatTable)) else {
            return Err("not found in this game build".into());
        };
        self.ped().ok_or("no player yet")?;
        let handler = read_u64(table + number as usize * 8).unwrap_or(0) as usize;
        if number >= CHEATS || !(self.base..self.base + self.size).contains(&handler) {
            return Err("not found in this game build".into());
        }
        let dispatch: unsafe extern "win64" fn(*const u32) = unsafe { std::mem::transmute(dispatch) };
        unsafe { dispatch(&number) };
        Ok("done".into())
    }

    unsafe fn set_wanted(&self, level: i32) -> Result<String, String> {
        let level = level.clamp(0, 5);
        let ped = self.ped().ok_or("no player yet")?;
        let set = self.at(Site::WantedSet).ok_or("not found in this game build")?;
        let now = unsafe { self.wanted_level(ped) }.ok_or("no wanted state yet")?;
        if now != level {
            let set: unsafe extern "win64" fn(usize, i32, u32, u32, u32) = unsafe { std::mem::transmute(set) };
            unsafe { set(ped, level, u32::from(level < now), 1, 1) };
        }
        Ok(format!("wanted level {level}"))
    }

    unsafe fn hours(&self, by: i32) -> Result<String, String> {
        let set = self.at(Site::ClockSet).ok_or("not found in this game build")?;
        let (h, m, s) = self.clock().ok_or("the clock does not read yet")?;
        let hour = (h + by).rem_euclid(24);
        let set: unsafe extern "win64" fn(i32, i32, i32) = unsafe { std::mem::transmute(set) };
        unsafe { set(hour, m, s) };
        Ok(format!("time {hour:02}:{m:02}"))
    }

    unsafe fn perform(&self, action: Action) -> Result<String, String> {
        use std::sync::atomic::Ordering::Relaxed;
        match action {
            Action::Heal => unsafe { self.cheat(CHEAT_HEALTH) },
            Action::Vehicle(n) if n < CHEATS - CHEAT_VEHICLES => unsafe { self.vehicle(n) },
            Action::Vehicle(_) => Err("no such vehicle".into()),
            Action::ClearWanted => unsafe { self.set_wanted(0) },
            Action::WantedUp | Action::WantedDown => {
                let ped = self.ped().ok_or("no player yet")?;
                let now = unsafe { self.wanted_level(ped) }.ok_or("no wanted state yet")?;
                let by = if action == Action::WantedUp { 1 } else { -1 };
                unsafe { self.set_wanted(now + by) }
            }
            Action::NeverWanted(on) => {
                NEVER_WANTED.store(on, Relaxed);
                Ok(if on { "never wanted: on" } else { "never wanted: off" }.into())
            }
            Action::HourForward => unsafe { self.hours(1) },
            Action::HourBack => unsafe { self.hours(-1) },
            Action::ClockPaused(paused) => {
                let at = self.at(Site::ClockPaused).ok_or("not found in this game build")?;
                unsafe { *(at as *mut u8) = u8::from(paused) };
                Ok(if paused { "clock stopped" } else { "clock running" }.into())
            }
            Action::WeatherNext => {
                let force = self.at(Site::WeatherForce).ok_or("not found in this game build")?;
                let (count, next) = self.weather().ok_or("the weather does not read yet")?;
                let to = (next + 1) % count;
                let force: unsafe extern "win64" fn(u32, u32) = unsafe { std::mem::transmute(force) };
                unsafe { force(to, 0) };
                Ok(format!("weather {} of {count}", to + 1))
            }
            Action::SetWanted(level) => unsafe { self.set_wanted(level) },
            Action::SetTime(hour, minute) => {
                let set = self.at(Site::ClockSet).ok_or("not found in this game build")?;
                let (hour, minute) = (hour.rem_euclid(24), minute.clamp(0, 59));
                let set: unsafe extern "win64" fn(i32, i32, i32) = unsafe { std::mem::transmute(set) };
                unsafe { set(hour, minute, 0) };
                Ok(format!("time {hour:02}:{minute:02}"))
            }
            Action::Weather(name) => {
                let wanted = joaat(WEATHER_NAMES.get(name).ok_or("no such weather")?);
                let hashes = self.weather_hashes().ok_or("the weather does not read yet")?;
                let index = hashes.iter().position(|h| *h == wanted).ok_or("this game has no such weather")?;
                unsafe { self.force_weather(index as u32) }.map(|_| format!("weather {}", WEATHER_NAMES[name].to_ascii_lowercase()))
            }
            Action::WeatherFreeze => {
                let (_, next) = self.weather().ok_or("the weather does not read yet")?;
                unsafe { self.force_weather(next) }.map(|_| "weather kept as it is".into())
            }
            Action::SavePosition => {
                let at = self.position().ok_or("no player yet")?;
                *SAVED.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
                Ok(format!("position saved ({:.0}, {:.0}, {:.0})", at[0], at[1], at[2]))
            }
            Action::TeleportSaved => {
                let to = SAVED.lock().unwrap_or_else(|e| e.into_inner()).ok_or("no position saved yet")?;
                *WARP.lock().unwrap_or_else(|e| e.into_inner()) = Some((to, WARP_FRAMES));
                Ok("teleported to the saved position".into())
            }
            Action::TeleportForward(metres) => {
                let (here, fwd) = (self.position().ok_or("no player yet")?, self.forward().ok_or("no player yet")?);
                let len = (fwd[0] * fwd[0] + fwd[1] * fwd[1]).sqrt().max(1.0e-3);
                let d = metres as f32;
                let to = [here[0] + fwd[0] / len * d, here[1] + fwd[1] / len * d, here[2] + 0.5];
                *WARP.lock().unwrap_or_else(|e| e.into_inner()) = Some((to, WARP_FRAMES));
                Ok(format!("teleported {metres} m ahead"))
            }
            Action::WeatherFree => {
                let clear = self.at(Site::WeatherClear).ok_or("not found in this game build")?;
                let clear: unsafe extern "win64" fn() = unsafe { std::mem::transmute(clear) };
                unsafe { clear() };
                Ok("weather runs again".into())
            }
        }
    }

    unsafe fn work(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let asked: Vec<Action> = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        if refused(&asked) {
            return;
        }
        for action in asked {
            let said = match unsafe { self.perform(action) } {
                Ok(line) => line,
                Err(why) => format!("not done: {why}"),
            };
            tracing::info!(?action, said, "Leila menu");
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = said;
        }
        unsafe { self.vehicle_wait() };
        if FRAMES.load(Relaxed).is_multiple_of(15) {
            let info = unsafe { self.info() };
            *INFO.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
        }
        let mut warp = WARP.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((to, left)) = *warp {
            let written = self.ped().is_some_and(|ped| {
                let at = ped + ENTITY_POSITION_AT;
                unsafe { std::ptr::copy_nonoverlapping(to.as_ptr().cast::<u8>(), at as *mut u8, 12) };
                true
            });
            *warp = if left > 1 && written { Some((to, left - 1)) } else { None };
        }
        drop(warp);
        if NEVER_WANTED.load(Relaxed)
            && let Some(ped) = self.ped()
            && unsafe { self.wanted_level(ped) }.is_some_and(|l| l > 0)
        {
            let _ = unsafe { self.set_wanted(0) };
        }
    }
}

fn refused(asked: &[Action]) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if !ONLINE.load(Relaxed) {
        return false;
    }
    NEVER_WANTED.store(false, Relaxed);
    *WARP.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !asked.is_empty() {
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = "not done: the game may be online (single player only)".into();
    }
    true
}

pub fn set_online(online: bool) {
    ONLINE.store(online, std::sync::atomic::Ordering::Relaxed);
}

fn work_waits(frame: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    QUEUE.try_lock().is_ok_and(|q| !q.is_empty())
        || frame.is_multiple_of(15)
        || WARP.try_lock().is_ok_and(|w| w.is_some())
        || LOADING.try_lock().is_ok_and(|l| l.is_some())
        || (frame.is_multiple_of(30) && NEVER_WANTED.load(Relaxed))
}

#[cfg(windows)]
extern "win64" fn frame_hook() {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(game) = GAME.get() else { return };
    unsafe { (game.cheats_update)() };
    let frame = FRAMES.fetch_add(1, Relaxed) + 1;
    if BROKEN.load(Relaxed) || !work_waits(frame) {
        return;
    }
    let closure = Closure { data: TICKET.as_ptr().cast(), call: deferred, copy: copy_ticket, drop: drop_ticket };
    unsafe { (game.defer)(CHEAT_QUEUE, &closure) };
}

#[cfg(windows)]
unsafe extern "win64" fn deferred(_ticket: *mut u32) {
    let Some(game) = GAME.get() else { return };
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { game.work() })).is_err() {
        BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
        tracing::warn!("Leila menu: its work in the game failed once; nothing more is done there");
    }
}

unsafe extern "win64" fn copy_ticket(to: *mut u32, from: *const u32) {
    if !to.is_null() && !from.is_null() {
        unsafe { to.write_unaligned(from.read_unaligned()) };
    }
}

unsafe extern "win64" fn drop_ticket(_ticket: *mut u32) {}

#[cfg(windows)]
pub unsafe fn start(base: usize, info: &leila_pe::ImageInfo) -> Result<String, String> {
    let (sites, hooked) = unsafe { install(base, info, frame_hook as extern "win64" fn() as usize) };
    for line in &sites.missing {
        tracing::warn!("Leila menu: not found: {line}");
    }
    hooked?;
    let (Some(update), Some(defer)) = (sites.get(Site::CheatsUpdate), sites.get(Site::Defer)) else {
        return Err("the title's cheat update was not found".into());
    };
    let found = sites.count();
    let game = Game {
        base,
        size: info.size_of_image as usize,
        cheats_update: unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn()>(base + update) },
        defer: unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn(u32, *const Closure)>(base + defer) },
        sites,
    };
    let _ = GAME.set(game);
    Ok(format!("on: {found} of {SITES} of the game's places found"))
}

pub fn ask(action: Action) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push_back(action);
}

pub fn on() -> bool {
    GAME.get().is_some()
}

pub fn info() -> Info {
    INFO.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

pub fn last() -> String {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_hash_as_the_game_hashes_them() {
        assert_eq!(joaat("a"), 0xca2e9442);
        assert_eq!(joaat("RAIN"), 0x54a69840);
        assert_eq!(joaat("SNOW"), 0xefb6eff6);
    }

    #[test]
    fn nothing_is_done_while_online() {
        use std::sync::atomic::Ordering::Relaxed;
        assert!(!refused(&[Action::Heal]), "offline: done");
        set_online(true);
        NEVER_WANTED.store(true, Relaxed);
        assert!(refused(&[Action::Heal]));
        assert!(!NEVER_WANTED.load(Relaxed), "what the menu keeps up stops");
        assert!(last().contains("single player"));
        set_online(false);
        assert!(!refused(&[]));
    }

    #[test]
    fn patterns_read_and_find() {
        for place in PLACES {
            assert!(Pattern::parse(place.pattern).is_some(), "{}", place.what);
        }
        let p = Pattern::parse("AA ?? CC").unwrap();
        assert_eq!(p.find(&[1, 0xAA, 2, 0xCC, 0xAA, 9, 0xCC], 4), vec![1, 4]);
        assert!(p.find(&[0xAA, 0xCC], 4).is_empty());
    }

    fn naive_find(p: &[Option<u8>], bytes: &[u8], most: usize) -> Vec<usize> {
        let Some(first) = p.iter().position(Option::is_some) else { return Vec::new() };
        let lead = p[first].unwrap();
        let mut out = Vec::new();
        if bytes.len() < p.len() {
            return out;
        }
        let mut i = first;
        while i + p.len() - first <= bytes.len() {
            match bytes[i..bytes.len() - (p.len() - first) + 1].iter().position(|&b| b == lead) {
                Some(k) => i += k,
                None => break,
            }
            let at = i - first;
            if p.iter().enumerate().all(|(j, b)| b.is_none_or(|b| bytes[at + j] == b)) {
                out.push(at);
                if out.len() >= most {
                    break;
                }
            }
            i += 1;
        }
        out
    }

    #[test]
    fn vector_search_matches_the_byte_scan() {
        let mut state = 0x1234_5678u32;
        let bytes: Vec<u8> = (0..4096)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        for text in ["AA ?? CC", "AA BB", "?? BB", "AA BB CC DD EE", "CC ?? ?? 11", "41 42 43 44 45 46"] {
            let p = Pattern::parse(text).unwrap();
            for most in [1, 2, 10] {
                assert_eq!(p.find(&bytes, most), naive_find(&p.0, &bytes, most), "{text} most={most}");
            }
        }
        let mut big = vec![0x90u8; 1 << 20];
        let p = Pattern::parse(PLACES[0].pattern).unwrap();
        let concrete: Vec<u8> = p.0.iter().map(|b| b.unwrap_or(0x11)).collect();
        big[10_000..10_000 + concrete.len()].copy_from_slice(&concrete);
        big[500_000..500_000 + concrete.len()].copy_from_slice(&concrete);
        assert_eq!(p.find(&big, 4), vec![10_000, 500_000]);
        assert_eq!(p.find(&big, 1), vec![10_000]);
    }
}
