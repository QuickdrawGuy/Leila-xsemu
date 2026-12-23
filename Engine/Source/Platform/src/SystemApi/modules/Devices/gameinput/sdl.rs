use std::ffi::{CStr, c_char, c_int, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use super::playstation::{self, Triggers};
use super::touchpad::{self, Touch, TouchpadMode};
use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, Packets, PadState, RIGHT,
    RIGHT_SHOULDER, RIGHT_STICK, Rumbler, Source, UP, VIEW, X, Y, host, lock,
};

const TICK: Duration = Duration::from_millis(1);
const IDLE_TICK: Duration = Duration::from_millis(50);

fn tick_wait(any_pad: bool) -> Duration {
    if any_pad { TICK } else { IDLE_TICK }
}

const START_WAIT: Duration = Duration::from_secs(10);
const RUMBLE_HOLD_MS: u32 = 2000;
const RUMBLE_RESEND: Duration = Duration::from_secs(1);
const TRIGGER_DOWN: i16 = 16384;

const SDL_INIT_GAMEPAD: u32 = 0x2000;
const SDL_GAMEPAD_TYPE_PS4: c_int = 5;
const SDL_GAMEPAD_TYPE_PS5: c_int = 6;
const RELEASE_WAIT: Duration = Duration::from_millis(250);

static RUNNING: AtomicBool = AtomicBool::new(false);
static RELEASED: Mutex<bool> = Mutex::new(false);
static RELEASED_NOW: Condvar = Condvar::new();

fn env_switch(name: &str) -> bool {
    parse_switch(std::env::var(name).ok().as_deref())
}

fn parse_switch(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|v| {
        matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    })
}
pub(super) fn release() -> bool {
    if !RUNNING.load(Ordering::Acquire) {
        return false;
    }
    let done = RELEASED.lock().unwrap_or_else(PoisonError::into_inner);
    let (done, _) = RELEASED_NOW
        .wait_timeout_while(done, RELEASE_WAIT, |done| !*done)
        .unwrap_or_else(PoisonError::into_inner);
    *done
}

const BUTTONS: [(c_int, u32); 15] = [
    (0, A),
    (1, B),
    (2, X),
    (3, Y),
    (4, VIEW),
    (6, MENU),
    (7, LEFT_STICK),
    (8, RIGHT_STICK),
    (9, LEFT_SHOULDER),
    (10, RIGHT_SHOULDER),
    (11, UP),
    (12, DOWN),
    (13, LEFT),
    (14, RIGHT),
    (20, VIEW),
];

const PADDLE_BUTTONS: [(&str, u32); 14] = [
    ("A", A), ("B", B), ("X", X), ("Y", Y), ("VIEW", VIEW), ("MENU", MENU), ("L3", LEFT_STICK),
    ("R3", RIGHT_STICK), ("LB", LEFT_SHOULDER), ("RB", RIGHT_SHOULDER), ("UP", UP), ("DOWN", DOWN),
    ("LEFT", LEFT), ("RIGHT", RIGHT),
];

fn paddles(name: &str) -> Vec<(c_int, u32)> {
    if !name.to_ascii_lowercase().contains("flydigi") {
        return Vec::new();
    }
    let Some(spec) = std::env::var("LEILA_PADDLES").ok().or_else(|| super::mouse::ini_value("paddles")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let Some((m, to)) = part.split_once('=') else { continue };
        let (m, to) = (m.trim().to_ascii_uppercase(), to.trim().to_ascii_uppercase());
        let index = match m.as_str() {
            "M1" => 11,
            "M2" => 12,
            "M3" => 13,
            "M4" => 14,
            _ => {
                tracing::warn!("host pads: LEILA_PADDLES: {m} is not M1..M4");
                continue;
            }
        };
        match PADDLE_BUTTONS.iter().find(|(n, _)| *n == to) {
            Some(&(_, bit)) => out.push((index, bit)),
            None => tracing::warn!("host pads: LEILA_PADDLES: {to} is not a button we know"),
        }
    }
    out
}

const SDL_GAMEPAD_BUTTON_BACK: c_int = 4;
const SDL_GAMEPAD_BUTTON_TOUCHPAD: c_int = 20;
const AXES: usize = 6;

const HINTS: [(&CStr, &CStr); 3] = [
    (c"SDL_TIMER_RESOLUTION", c"0"),
    (c"SDL_NO_SIGNAL_HANDLERS", c"1"),
    (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"1"),
];

use super::remap::{self, Family, Input, Routes, UsbId};

type Gamepad = *mut c_void;
type Export = unsafe extern "system" fn() -> isize;

macro_rules! api {
    ($($field:ident: $name:literal => $ty:ty,)*) => {
        struct Api {
            $($field: $ty,)*
        }

        impl Api {
            fn bind(find: impl Fn(&CStr) -> Result<Export, String>) -> Result<Api, String> {
                Ok(Api {
                    $($field: {
                        let f = find($name)?;
                        unsafe { std::mem::transmute::<Export, $ty>(f) }
                    },)*
                })
            }
        }
    };
}

api! {
    get_version: c"SDL_GetVersion" => unsafe extern "C" fn() -> c_int,
    set_main_ready: c"SDL_SetMainReady" => unsafe extern "C" fn(),
    set_hint: c"SDL_SetHint" => unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
    init: c"SDL_Init" => unsafe extern "C" fn(u32) -> bool,
    quit: c"SDL_Quit" => unsafe extern "C" fn(),
    get_error: c"SDL_GetError" => unsafe extern "C" fn() -> *const c_char,
    free: c"SDL_free" => unsafe extern "C" fn(*mut c_void),
    set_joystick_events_enabled: c"SDL_SetJoystickEventsEnabled" => unsafe extern "C" fn(bool),
    set_gamepad_events_enabled: c"SDL_SetGamepadEventsEnabled" => unsafe extern "C" fn(bool),
    update_gamepads: c"SDL_UpdateGamepads" => unsafe extern "C" fn(),
    get_gamepads: c"SDL_GetGamepads" => unsafe extern "C" fn(*mut c_int) -> *mut u32,
    open_gamepad: c"SDL_OpenGamepad" => unsafe extern "C" fn(u32) -> Gamepad,
    close_gamepad: c"SDL_CloseGamepad" => unsafe extern "C" fn(Gamepad),
    gamepad_connected: c"SDL_GamepadConnected" => unsafe extern "C" fn(Gamepad) -> bool,
    get_gamepad_name: c"SDL_GetGamepadName" => unsafe extern "C" fn(Gamepad) -> *const c_char,
    get_gamepad_button: c"SDL_GetGamepadButton" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
    get_gamepad_axis: c"SDL_GetGamepadAxis" => unsafe extern "C" fn(Gamepad, c_int) -> i16,
    rumble_gamepad: c"SDL_RumbleGamepad" => unsafe extern "C" fn(Gamepad, u16, u16, u32) -> bool,
    get_gamepad_joystick: c"SDL_GetGamepadJoystick" => unsafe extern "C" fn(Gamepad) -> *mut c_void,
    get_joystick_button: c"SDL_GetJoystickButton" => unsafe extern "C" fn(*mut c_void, c_int) -> bool,
    get_joysticks: c"SDL_GetJoysticks" => unsafe extern "C" fn(*mut c_int) -> *mut u32,
    open_joystick: c"SDL_OpenJoystick" => unsafe extern "C" fn(u32) -> *mut c_void,
    close_joystick: c"SDL_CloseJoystick" => unsafe extern "C" fn(*mut c_void),
    joystick_connected: c"SDL_JoystickConnected" => unsafe extern "C" fn(*mut c_void) -> bool,
    joystick_name: c"SDL_GetJoystickName" => unsafe extern "C" fn(*mut c_void) -> *const c_char,
    joystick_vendor: c"SDL_GetJoystickVendorForID" => unsafe extern "C" fn(u32) -> u16,
    joystick_product: c"SDL_GetJoystickProductForID" => unsafe extern "C" fn(u32) -> u16,
    joystick_buttons: c"SDL_GetNumJoystickButtons" => unsafe extern "C" fn(*mut c_void) -> c_int,
    joystick_axes: c"SDL_GetNumJoystickAxes" => unsafe extern "C" fn(*mut c_void) -> c_int,
    joystick_hats: c"SDL_GetNumJoystickHats" => unsafe extern "C" fn(*mut c_void) -> c_int,
    joystick_axis: c"SDL_GetJoystickAxis" => unsafe extern "C" fn(*mut c_void, c_int) -> i16,
    joystick_hat: c"SDL_GetJoystickHat" => unsafe extern "C" fn(*mut c_void, c_int) -> u8,
    gamepad_type: c"SDL_GetGamepadType" => unsafe extern "C" fn(Gamepad) -> c_int,
    send_gamepad_effect: c"SDL_SendGamepadEffect" => unsafe extern "C" fn(Gamepad, *const c_void, c_int) -> bool,
    get_num_gamepad_touchpad_fingers: c"SDL_GetNumGamepadTouchpadFingers" => unsafe extern "C" fn(Gamepad, c_int) -> c_int,
    get_gamepad_touchpad_finger: c"SDL_GetGamepadTouchpadFinger" => unsafe extern "C" fn(Gamepad, c_int, c_int, *mut bool, *mut f32, *mut f32, *mut f32) -> bool,
    has_button: c"SDL_GamepadHasButton" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
    has_axis: c"SDL_GamepadHasAxis" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
}

impl Api {
    fn load() -> Result<(Api, PathBuf), String> {
        let folder = match std::env::var_os("LEILA_SDL_PATH").filter(|p| !p.is_empty()) {
            Some(folder) => PathBuf::from(folder),
            None => std::env::current_exe()
                .map_err(|e| format!("no SDL3.dll: the executable's folder is not known ({e})"))?
                .parent()
                .map(PathBuf::from)
                .unwrap_or_default(),
        };
        let path = folder.join("SDL3.dll");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(format!(
                "SDL3.dll not loaded from {} ({}; LEILA_SDL_PATH names its folder)",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let api = Api::bind(|name| {
            unsafe { GetProcAddress(module, name.as_ptr().cast()) }
                .ok_or_else(|| format!("{} has no {}", path.display(), name.to_string_lossy()))
        })?;
        Ok((api, path))
    }

    fn error(&self) -> String {
        unsafe { text((self.get_error)()) }
    }

    fn gamepads(&self) -> Option<Vec<u32>> {
        self.ids(self.get_gamepads)
    }

    fn joysticks(&self) -> Option<Vec<u32>> {
        self.ids(self.get_joysticks)
    }

    fn ids(&self, get: unsafe extern "C" fn(*mut c_int) -> *mut u32) -> Option<Vec<u32>> {
        let mut count = 0;
        let list = unsafe { get(&mut count) };
        if list.is_null() {
            return None;
        }
        let ids = unsafe { std::slice::from_raw_parts(list, count.max(0) as usize) }.to_vec();
        unsafe { (self.free)(list.cast()) };
        Some(ids)
    }
}

unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

#[derive(Clone, Copy)]
struct Snapshot {
    state: PadState,
    down: u32,
    changes: u32,
}

struct Shared {
    pads: Mutex<[Option<Snapshot>; PADS]>,
    rumble: Mutex<[Option<(u16, u16)>; PADS]>,
}

pub(super) struct Sdl {
    shared: Arc<Shared>,
    packets: Packets,
}

impl Source for Sdl {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        let Some(pad) = lock(&self.shared.pads)[slot] else {
            self.packets.gone(slot);
            return None;
        };
        self.packets.read(slot, pad.changes, pad.down, &pad.state);
        Some(pad.state)
    }

    fn keys(&mut self) -> Vec<KeyState> {
        host::keys()
    }

    fn rumbler(&self) -> Rumbler {
        let shared = self.shared.clone();
        Box::new(move |slot, low, high| lock(&shared.rumble)[slot] = Some((low, high)))
    }
}

pub(super) fn start() -> Result<Box<dyn Source>, String> {
    let shared = Arc::new(Shared {
        pads: Mutex::new([None; PADS]),
        rumble: Mutex::new([None; PADS]),
    });
    let (ready, started) = std::sync::mpsc::sync_channel(0);
    let theirs = shared.clone();
    std::thread::spawn(move || {
        leila_tracy::thread_name("gameinput: sdl");
        run(ready, &theirs);
    });
    match started.recv_timeout(START_WAIT) {
        Ok(Ok(what)) => {
            tracing::info!("host pads: from {what}");
            Ok(Box::new(Sdl {
                shared,
                packets: Packets::default(),
            }))
        }
        Ok(Err(why)) => Err(why),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "SDL's gamepads did not start within {} s",
            START_WAIT.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => Err("SDL's thread ended before SDL started".into()),
    }
}

fn sdl() -> Result<(Api, String), String> {
    let (api, path) = Api::load()?;
    unsafe {
        (api.set_main_ready)();
        for (name, value) in HINTS {
            (api.set_hint)(name.as_ptr(), value.as_ptr());
        }
        if !(api.init)(SDL_INIT_GAMEPAD) {
            let why = api.error();
            (api.quit)();
            return Err(format!("SDL's gamepads did not start: {why}"));
        }
        (api.set_joystick_events_enabled)(false);
        (api.set_gamepad_events_enabled)(false);
    }
    let version = unsafe { (api.get_version)() };
    let what = format!(
        "SDL {}.{}.{} ({})",
        version / 1_000_000,
        version / 1000 % 1000,
        version % 1000,
        path.display()
    );
    Ok((api, what))
}

struct Pad {
    id: u32,
    gamepad: Gamepad,
    name: String,
    raw: Raw,
    state: PadState,
    device: Device,
    routes: Routes<'static>,
    joystick: *mut c_void,
    paddles: Vec<(c_int, u32)>,
    rumble: Option<((u16, u16), Instant)>,
    stopped: bool,
    sent_triggers: Triggers,
    sent_lightbar: Option<[u8; 3]>,
    released: bool,
    touch: Touch,
}

impl Pad {
    fn dualsense(&self) -> bool {
        self.device.mapped && self.device.kind == SDL_GAMEPAD_TYPE_PS5
    }

    fn playstation(&self) -> bool {
        self.device.mapped
            && matches!(self.device.kind, SDL_GAMEPAD_TYPE_PS4 | SDL_GAMEPAD_TYPE_PS5)
    }
}

#[derive(Clone, Copy)]
struct Device {
    family: Family,
    usb: Option<UsbId>,
    mapped: bool,
    kind: c_int,
    buttons: u16,
    axes: u16,
    hats: u16,
}

impl Device {
    fn usb(api: &Api, id: u32) -> Option<UsbId> {
        let pair = unsafe { ((api.joystick_vendor)(id), (api.joystick_product)(id)) };
        (pair.0 != 0 && pair.1 != 0).then_some(pair)
    }

    fn new(api: &Api, id: u32, gamepad: Gamepad, joystick: *mut c_void) -> Self {
        let usb = Self::usb(api, id);
        let mapped = !gamepad.is_null();
        let kind = if mapped {
            unsafe { (api.gamepad_type)(gamepad) }
        } else { 0 };
        let family = match (mapped, kind, usb) {
            (true, 4..=6, _) | (true, _, Some((0x054c, _))) => Family::PlayStation,
            (true, 2 | 3, _) => Family::Xbox,
            _ => Family::Generic,
        };
        let counts = if joystick.is_null() {
            [0; 3]
        } else {
            unsafe { [(api.joystick_buttons)(joystick), (api.joystick_axes)(joystick), (api.joystick_hats)(joystick)] }
                .map(|n| n.clamp(0, 256) as u16)
        };
        Self { family, usb, mapped, kind, buttons: counts[0], axes: counts[1], hats: counts[2] }
    }
}

impl Pad {
    fn open(api: &Api, id: u32, mapped: bool, config: Option<&'static remap::Config>) -> Option<Self> {
        let (gamepad, joystick, name) = unsafe {
            if mapped {
                let gamepad = (api.open_gamepad)(id);
                if gamepad.is_null() { return None }
                (gamepad, (api.get_gamepad_joystick)(gamepad), text((api.get_gamepad_name)(gamepad)))
            } else {
                let joystick = (api.open_joystick)(id);
                if joystick.is_null() { return None }
                (std::ptr::null_mut(), joystick, text((api.joystick_name)(joystick)))
            }
        };
        let device = Device::new(api, id, gamepad, joystick);
        let routes = config.map(|c| c.for_pad(device.family, device.usb)).unwrap_or_default();
        let mut pad = Self {
            id, gamepad, joystick, paddles: config.map_or_else(Vec::new, |_| paddles(&name)), name, raw: Raw::default(),
            state: PadState::default(), device, routes, rumble: None, stopped: false,
            sent_triggers: Triggers { left: [0xFF; 11], right: [0xFF; 11] },
            sent_lightbar: None,
            released: false,
            touch: Touch::default(),
        };
        pad.raw = pad.read(api);
        pad.state = pad.map(api, pad.raw.state());
        Some(pad)
    }

    fn connected(&self, api: &Api) -> bool {
        unsafe {
            if self.device.mapped { (api.gamepad_connected)(self.gamepad) }
            else { (api.joystick_connected)(self.joystick) }
        }
    }

    fn close(self, api: &Api) {
        unsafe {
            if self.device.mapped { (api.close_gamepad)(self.gamepad) }
            else { (api.close_joystick)(self.joystick) }
        }
    }

    fn read(&self, api: &Api) -> Raw {
        if self.device.mapped { Raw::read(api, self.gamepad, self.joystick, &self.paddles) }
        else { Raw::default() }
    }

    fn map(&self, api: &Api, state: PadState) -> PadState {
        self.routes.apply(state, |input| self.physical(api, input))
    }

    fn down(&self) -> u32 {
        if self.routes.active() { super::remapped_down(&self.state) } else { self.raw.down() }
    }

    fn physical(&self, api: &Api, input: Input) -> Option<f32> {
        let d = self.device;
        let pressed = |b: bool| f32::from(u8::from(b));
        let axis = |v: i16| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
        unsafe {
            match input {
                Input::Standard(i) if d.mapped && i < remap::BUTTONS.len() =>
                    Some(pressed((api.get_gamepad_button)(self.gamepad, remap::BUTTONS[i].3))),
                Input::Standard(i) if d.mapped => {
                    let i = i - remap::BUTTONS.len();
                    if !(api.has_axis)(self.gamepad, i as c_int) {
                        return None;
                    }
                    let v = axis((api.get_gamepad_axis)(self.gamepad, i as c_int));
                    Some(match i { 1 | 3 => -v, 4 | 5 => v.max(0.0), _ => v })
                }
                Input::SdlButton(i) if d.mapped => Some(pressed((api.get_gamepad_button)(self.gamepad, i.into()))),
                Input::RawButton(i) if u16::from(i) < d.buttons =>
                    Some(pressed((api.get_joystick_button)(self.joystick, i.into()))),
                Input::RawAxis(i) if u16::from(i) < d.axes =>
                    Some(axis((api.joystick_axis)(self.joystick, i.into()))),
                Input::RawHat(i, mask) if u16::from(i) < d.hats =>
                    Some(pressed((api.joystick_hat)(self.joystick, i.into()) & mask != 0)),
                _ => None,
            }
        }
    }
}

pub(super) struct Probe {
    api: Api,
    pads: Vec<Pad>,
}

impl Probe {
    pub(super) fn start() -> Result<Self, String> {
        sdl().map(|(api, _)| Self { api, pads: Vec::new() })
    }

    pub(super) fn samples(&mut self, capture: bool) -> Vec<super::launcher::Sample> {
        use super::launcher::{DeviceInfo, Sample};
        pump();
        unsafe { (self.api.update_gamepads)() };
        let mapped = self.api.gamepads().unwrap_or_default();
        let raw = self.api.joysticks().unwrap_or_default();
        let mut kept = Vec::new();
        for p in self.pads.drain(..) {
            if p.connected(&self.api) && (p.device.mapped == mapped.contains(&p.id)) {
                kept.push(p);
            } else {
                p.close(&self.api);
            }
        }
        self.pads = kept;
        for (id, mapped) in mapped.iter().map(|&id| (id, true))
            .chain(raw.into_iter().filter(|id| !mapped.contains(id)).map(|id| (id, false)))
        {
            if !self.pads.iter().any(|p| p.id == id) && let Some(p) = Pad::open(&self.api, id, mapped, None) {
                self.pads.push(p);
            }
        }
        self.pads.iter().map(|p| {
            let d = p.device;
            let info = DeviceInfo {
                id: format!("sdl:{}", p.id),
                family: d.family,
                name: p.name.clone(),
                usb: d.usb,
                backend: if d.mapped { "sdl_gamepad" } else { "sdl_joystick" },
                buttons: d.buttons,
                axes: d.axes,
                hats: d.hats,
            };
            let mut sample = Sample { info, values: Vec::new() };
            if capture {
                if d.mapped {
                    for i in 0..remap::COUNT {
                        let has = unsafe {
                            if i < remap::BUTTONS.len() {
                                (self.api.has_button)(p.gamepad, remap::BUTTONS[i].3)
                            } else {
                                (self.api.has_axis)(p.gamepad, (i - remap::BUTTONS.len()) as c_int)
                            }
                        };
                        if has { sample.push(Input::Standard(i), p.physical(&self.api, Input::Standard(i))); }
                    }
                    for i in [5, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25] {
                        if unsafe { (self.api.has_button)(p.gamepad, i32::from(i)) } {
                            sample.push(Input::SdlButton(i), p.physical(&self.api, Input::SdlButton(i)));
                        }
                    }
                }
                for i in 0..d.buttons {
                    sample.push(Input::RawButton(i as u8), p.physical(&self.api, Input::RawButton(i as u8)));
                }
                for i in 0..d.axes {
                    sample.push(Input::RawAxis(i as u8), p.physical(&self.api, Input::RawAxis(i as u8)));
                }
                for i in 0..d.hats {
                    for &(_, mask) in &remap::HATS {
                        let input = Input::RawHat(i as u8, mask);
                        sample.push(input, p.physical(&self.api, input));
                    }
                }
            }
            sample
        }).collect()
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        for p in self.pads.drain(..) { p.close(&self.api); }
        unsafe { (self.api.quit)() };
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Raw {
    buttons: u32,
    axes: [i16; AXES],
}

fn touch_sample(api: &Api, pad: &Pad) -> (touchpad::TouchPackets, bool, bool) {
    let fingers = unsafe {
        let count = (api.get_num_gamepad_touchpad_fingers)(pad.gamepad, 0).clamp(0, 2);
        std::array::from_fn(|finger| {
            let (mut down, mut x, mut y, mut pressure) = (false, 0.0, 0.0, 0.0);
            ((finger as c_int) < count
                && (api.get_gamepad_touchpad_finger)(
                    pad.gamepad,
                    0,
                    finger as c_int,
                    &mut down,
                    &mut x,
                    &mut y,
                    &mut pressure,
                )
                && down)
                .then_some((finger as u8, x, y))
        })
    };
    let (click_held, create_held) = unsafe {
        (
            (api.get_gamepad_button)(pad.gamepad, SDL_GAMEPAD_BUTTON_TOUCHPAD),
            (api.get_gamepad_button)(pad.gamepad, SDL_GAMEPAD_BUTTON_BACK),
        )
    };
    let dualshock4 = pad.device.kind == SDL_GAMEPAD_TYPE_PS4;
    (touchpad::sdl_packets(dualshock4, fingers), click_held, create_held)
}

fn buttons_from(mut pressed: impl FnMut(c_int) -> bool) -> u32 {
    BUTTONS
        .iter()
        .filter(|&&(button, _)| pressed(button))
        .fold(0, |all, (_, bit)| all | bit)
}

impl Raw {
    fn read(api: &Api, gamepad: Gamepad, joystick: *mut c_void, paddles: &[(c_int, u32)]) -> Raw {
        unsafe {
            Raw {
                buttons: buttons_from(|button| (api.get_gamepad_button)(gamepad, button))
                    | paddles
                        .iter()
                        .filter(|&&(button, _)| !joystick.is_null() && (api.get_joystick_button)(joystick, button))
                        .fold(0, |all, (_, bit)| all | bit),
                axes: std::array::from_fn(|axis| (api.get_gamepad_axis)(gamepad, axis as c_int)),
            }
        }
    }

    fn state(&self) -> PadState {
        let [
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
        ] = self.axes.map(f32::from);
        let stick = |v: f32| (v / 32767.0).clamp(-1.0, 1.0);
        let trigger = |v: f32| (v / 32767.0).clamp(0.0, 1.0);
        PadState {
            buttons: self.buttons,
            left_trigger: trigger(left_trigger),
            right_trigger: trigger(right_trigger),
            left_x: stick(left_x),
            left_y: stick(-left_y),
            right_x: stick(right_x),
            right_y: stick(-right_y),
        }
    }

    fn down(&self) -> u32 {
        u32::from(host::xinput_buttons(self.buttons))
            | u32::from(self.axes[4] >= TRIGGER_DOWN) << 16
            | u32::from(self.axes[5] >= TRIGGER_DOWN) << 17
    }
}

fn rumble_to_send(
    asked: Option<(u16, u16)>,
    held: Option<((u16, u16), Instant)>,
    stopped: bool,
    now: Instant,
) -> Option<(u16, u16)> {
    match asked {
        Some((0, 0)) => (held.is_some() || !stopped).then_some((0, 0)),
        Some(speeds) => match held {
            Some((held, sent))
                if held == speeds && now.saturating_duration_since(sent) < RUMBLE_RESEND =>
            {
                None
            }
            _ => Some(speeds),
        },
        None => held
            .filter(|(_, sent)| now.saturating_duration_since(*sent) >= RUMBLE_RESEND)
            .map(|(speeds, _)| speeds),
    }
}

struct Thread<'a> {
    api: Api,
    shared: &'a Shared,
    pads: [Option<Pad>; PADS],
    changes: [u32; PADS],
    refused: Vec<u32>,
    rumble_refused: bool,
    effects: bool,
    effect_refused: bool,
    playstation_open: Option<bool>,
    touch_mode: TouchpadMode,
    touch_enabled: bool,
    config: &'static remap::Config,
}

fn run(ready: SyncSender<Result<String, String>>, shared: &Shared) {
    let (api, what) = match sdl() {
        Ok(started) => started,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    let mut thread = Thread {
        api,
        shared,
        pads: [const { None }; PADS],
        changes: [0; PADS],
        refused: Vec::new(),
        rumble_refused: false,
        effects: playstation::hooks_enabled() && !leila_core::switch::off("LEILA_SDL_EFFECTS"),
        effect_refused: false,
        playstation_open: None,
        touch_mode: touchpad::mode(),
        touch_enabled: env_switch("LEILA_SDL_TOUCHPAD"),
        config: remap::config(),
    };
    thread.tick();
    if ready.send(Ok(what)).is_err() {
        thread.stop();
        return;
    }
    RUNNING.store(true, Ordering::Release);
    loop {
        std::thread::sleep(tick_wait(thread.has_pad()));
        thread.tick();
    }
}

impl Thread<'_> {
    fn has_pad(&self) -> bool {
        self.pads.iter().any(Option::is_some)
    }

    fn tick(&mut self) {
        pump();
        unsafe { (self.api.update_gamepads)() };
        self.plug();
        self.read();
        self.rumble();
        self.effects();
    }

    fn plug(&mut self) {
        let Some(listed) = self.api.gamepads() else {
            return;
        };
        let raw = if self.config.enabled() { self.api.joysticks().unwrap_or_default() } else { Vec::new() };
        let candidates = || listed.iter().copied().map(|id| (id, true))
            .chain(raw.iter().copied().filter(|id| !listed.contains(id)).map(|id| (id, false)));
        for slot in 0..PADS {
            let Some(pad) = &self.pads[slot] else { continue };
            if candidates().any(|entry| entry == (pad.id, pad.device.mapped)) && pad.connected(&self.api) {
                continue;
            }
            tracing::info!(slot, "host pads: disconnected: {}", pad.name);
            self.pads[slot].take().unwrap().close(&self.api);
            lock(&self.shared.pads)[slot] = None;
        }
        self.refused.retain(|id| candidates().any(|(listed, _)| listed == *id));
        for (id, mapped) in candidates() {
            if self.refused.contains(&id) || self.pads.iter().flatten().any(|p| p.id == id) {
                continue;
            }
            let Some(slot) = self.pads.iter().position(Option::is_none) else { return };
            if !mapped && !self.config.for_pad(Family::Generic, Device::usb(&self.api, id)).active() {
                continue;
            }
            let Some(pad) = Pad::open(&self.api, id, mapped, Some(self.config)) else {
                tracing::warn!(id, "host pads: SDL did not open a pad: {}", self.api.error());
                self.refused.push(id);
                continue;
            };
            tracing::info!(slot, family = pad.device.family.name(), "host pads: connected: {}", pad.name);
            self.changes[slot] = self.changes[slot].wrapping_add(1);
            lock(&self.shared.pads)[slot] = Some(Snapshot {
                state: pad.state,
                down: pad.down(),
                changes: self.changes[slot],
            });
            self.pads[slot] = Some(pad);
        }
    }

    fn read(&mut self) {
        let mut changed = [None; PADS];
        let now = Instant::now();
        let touch_enabled = self.touch_enabled;
        let touch_mode = self.touch_mode;
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let mut raw = pad.read(&self.api);
            if touch_enabled && pad.playstation() {
                let (packets, click_held, create_held) = touch_sample(&self.api, pad);
                raw.buttons = pad.touch.apply(
                    touch_mode,
                    &packets,
                    click_held,
                    create_held,
                    raw.buttons,
                    now,
                );
            }
            let state = pad.map(&self.api, raw.state());
            let different = if pad.routes.active() { state != pad.state } else { raw != pad.raw };
            if different {
                pad.raw = raw;
                pad.state = state;
                self.changes[slot] = self.changes[slot].wrapping_add(1);
                changed[slot] = Some(Snapshot {
                    state,
                    down: pad.down(),
                    changes: self.changes[slot],
                });
            }
        }
        if changed.iter().any(Option::is_some) {
            let mut snapshot = lock(&self.shared.pads);
            for (slot, pad) in changed.into_iter().enumerate() {
                if pad.is_some() {
                    snapshot[slot] = pad;
                }
            }
        }
    }

    fn rumble(&mut self) {
        let asked = std::mem::take(&mut *lock(&self.shared.rumble));
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            if pad.gamepad.is_null() {
                continue;
            }
            let Some(speeds @ (low, high)) =
                rumble_to_send(asked[slot], pad.rumble, pad.stopped, Instant::now())
            else {
                continue;
            };
            let stop = speeds == (0, 0);
            let sent = unsafe {
                (self.api.rumble_gamepad)(
                    pad.gamepad,
                    low,
                    high,
                    if stop { 0 } else { RUMBLE_HOLD_MS },
                )
            };
            if !sent && !self.rumble_refused {
                self.rumble_refused = true;
                tracing::warn!(
                    slot,
                    "host pads: SDL refused a rumble, the pad stays still: {}",
                    self.api.error()
                );
            }
            if stop {
                pad.stopped = sent;
                pad.rumble = None;
            } else {
                pad.stopped = false;
                pad.rumble = Some((speeds, Instant::now()));
            }
        }
    }

    fn effects(&mut self) {
        let releasing = playstation::releasing();
        if self.effects {
            if !releasing {
                let open = self.pads.iter().flatten().any(Pad::playstation);
                if self.playstation_open != Some(open) {
                    self.playstation_open = Some(open);
                    playstation::set_sdl_connected(open);
                }
            }
            let (triggers, lightbar) = if releasing {
                (Triggers::default(), None)
            } else {
                (playstation::triggers(), playstation::lightbar())
            };
            for slot in 0..PADS {
                let Some(pad) = self.pads[slot].as_mut().filter(|pad| pad.dualsense()) else {
                    continue;
                };
                let effect = if releasing {
                    if pad.released {
                        continue;
                    }
                    pad.released = true;
                    playstation::sdl_release_effect(pad.sent_lightbar.is_some())
                } else {
                    let new_lightbar = lightbar.is_some() && lightbar != pad.sent_lightbar;
                    if triggers == pad.sent_triggers && !new_lightbar {
                        continue;
                    }
                    let outgoing =
                        playstation::resolve_trigger_transition(pad.sent_triggers, triggers);
                    pad.sent_triggers = triggers;
                    pad.sent_lightbar = lightbar;
                    playstation::sdl_effect(outgoing, lightbar)
                };
                if effect[..2] == [0, 0] {
                    continue;
                }
                let sent = unsafe {
                    (self.api.send_gamepad_effect)(
                        pad.gamepad,
                        effect.as_ptr().cast(),
                        effect.len() as c_int,
                    )
                };
                if !sent && !self.effect_refused {
                    self.effect_refused = true;
                    tracing::warn!(
                        slot,
                        "host pads: SDL refused a DualSense effect, the triggers and light bar stay as they are: {}",
                        self.api.error()
                    );
                }
            }
        }
        if releasing {
            let mut done = RELEASED.lock().unwrap_or_else(PoisonError::into_inner);
            if !*done {
                *done = true;
                RELEASED_NOW.notify_all();
            }
        }
    }

    fn stop(&mut self) {
        for pad in self.pads.iter_mut().filter_map(Option::take) {
            pad.close(&self.api);
        }
        unsafe { (self.api.quit)() };
    }
}

fn pump() {
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touchpad_click_and_back_both_map_to_view() {
        const SDL_GAMEPAD_BUTTON_BACK: c_int = 4;
        const SDL_GAMEPAD_BUTTON_TOUCHPAD: c_int = 20;

        assert_eq!(buttons_from(|b| b == SDL_GAMEPAD_BUTTON_TOUCHPAD), VIEW);
        assert_eq!(buttons_from(|b| b == SDL_GAMEPAD_BUTTON_BACK), VIEW);
        assert_eq!(
            buttons_from(|b| b == SDL_GAMEPAD_BUTTON_TOUCHPAD || b == SDL_GAMEPAD_BUTTON_BACK),
            VIEW
        );

        let raw = Raw {
            buttons: buttons_from(|b| b == SDL_GAMEPAD_BUTTON_TOUCHPAD),
            axes: [0; AXES],
        };
        assert_eq!(raw.state().buttons, VIEW);
        assert_eq!(raw.down(), 0x0020);
    }

    #[test]
    fn sdl_opt_in_switches_accept_only_on_words() {
        assert!(parse_switch(Some("1")));
        assert!(parse_switch(Some(" on ")));
        assert!(parse_switch(Some("TRUE")));
        assert!(parse_switch(Some("yes")));
        assert!(!parse_switch(None));
        for off in ["", "0", "off", "false", "no", "2", "onx"] {
            assert!(!parse_switch(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn unmapped_sdl_buttons_do_not_leak_bits() {
        assert_eq!(buttons_from(|b| matches!(b, 5 | 15..=19 | 21..=25)), 0);
        assert_eq!(buttons_from(|b| b == 0 || b == 6 || b == 20), A | MENU | VIEW);
    }

    #[test]
    fn the_sdl_thread_ticks_rarely_while_no_pad_is_open() {
        assert_eq!(tick_wait(true), TICK);
        assert_eq!(tick_wait(false), IDLE_TICK);
        assert!(IDLE_TICK >= TICK * 10);
    }

    #[test]
    fn repeated_rumble_requests_do_not_resend_until_the_hold_needs_renewing() {
        let t0 = Instant::now();
        assert_eq!(rumble_to_send(Some((100, 200)), None, false, t0), Some((100, 200)));
        let held = Some(((100, 200), t0));
        assert_eq!(
            rumble_to_send(Some((100, 200)), held, false, t0 + Duration::from_millis(8)),
            None
        );
        assert_eq!(
            rumble_to_send(Some((300, 200)), held, false, t0 + Duration::from_millis(8)),
            Some((300, 200))
        );
        let due = t0 + RUMBLE_RESEND;
        assert_eq!(rumble_to_send(None, held, false, due), Some((100, 200)));
        assert_eq!(rumble_to_send(Some((100, 200)), held, false, due), Some((100, 200)));
        assert_eq!(rumble_to_send(Some((0, 0)), held, false, t0), Some((0, 0)));
        assert_eq!(rumble_to_send(Some((0, 0)), None, false, t0), Some((0, 0)));
        assert_eq!(rumble_to_send(Some((0, 0)), None, true, t0), None);
        assert_eq!(rumble_to_send(None, None, false, t0), None);
    }
}
