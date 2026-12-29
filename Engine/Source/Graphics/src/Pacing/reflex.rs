use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;
const SET_REFLEX_SYNC: u32 = 0xB9F6_FAFF;

#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

#[repr(C)]
struct ReflexSync {
    version: u32,
    flags: u32,
    vblank_interval_us: u32,
    time_in_queue_us: i32,
    time_in_queue_us_target: u32,
    fg_multiplier: u8,
    dfg_max_multiplier: u8,
    reserved1: [u8; 2],
    dfg_target_fps: u32,
    reserved: [u8; 20],
}

impl ReflexSync {
    fn frame_generation(fg_multiplier: u8) -> Self {
        ReflexSync {
            version: version::<ReflexSync>(),
            flags: 0,
            vblank_interval_us: 0,
            time_in_queue_us: 0,
            time_in_queue_us_target: 0,
            fg_multiplier,
            dfg_max_multiplier: 0,
            reserved1: [0; 2],
            dfg_target_fps: 0,
            reserved: [0; 20],
        }
    }
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);
const _: () = assert!(size_of::<ReflexSync>() == 48);

const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
}

unsafe extern "C" fn unused_mode(_: *mut c_void, _: *mut SleepMode) -> i32 {
    -1
}

unsafe extern "C" fn unused_sleep(_: *mut c_void) -> i32 {
    -1
}

unsafe extern "C" fn unused_marker(_: *mut c_void, _: *mut Marker) -> i32 {
    -1
}

static INTEL: Api = Api {
    streamline: false,
    intel: true,
    device: 0,
    set_sleep_mode: unused_mode,
    sleep: unused_sleep,
    marker: unused_marker,
    set_reflex_sync: None,
};

struct Api {
    streamline: bool,
    intel: bool,
    device: usize,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
    set_reflex_sync: Option<unsafe extern "C" fn(*mut c_void, *mut ReflexSync) -> i32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    Boost = 2,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static WANTED: AtomicU8 = AtomicU8::new(Mode::On as u8);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static GIVEN_US: AtomicU32 = AtomicU32::new(NONE_US);
static ACTIVE: AtomicBool = AtomicBool::new(false);
const NONE: u8 = u8::MAX;
const NONE_US: u32 = u32::MAX;

static SHOWN_PER_FRAME: AtomicU32 = AtomicU32::new(1);

pub fn set(mode: Mode) {
    WANTED.store(mode as u8, Relaxed);
}

pub fn status() -> String {
    if crate::xefg::latency() && WANTED.load(Relaxed) != Mode::Off as u8 {
        return leila_core::i18n::text("status.reflex_xess").to_owned();
    }
    let wanted = wanted_now();
    if GIVEN.load(Relaxed) != wanted {
        return leila_core::i18n::text("status.reflex_next_frame").to_owned();
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => leila_core::i18n::format("status.not_there", &[why]),
        _ if wanted != Mode::Off as u8 && !ACTIVE.load(Relaxed) => {
            leila_core::i18n::text("status.reflex_refused").to_owned()
        }
        _ => String::new(),
    }
}

fn wanted_now() -> u8 {
    if crate::xefg::latency() {
        return Mode::Off as u8;
    }
    let wanted = WANTED.load(Relaxed);
    if wanted == Mode::Off as u8 && crate::slfg::live() && crate::dlssfg::asked_count() != 0 { Mode::On as u8 } else { wanted }
}

fn shown_per_frame() -> u32 {
    SHOWN_PER_FRAME.load(Relaxed).clamp(1, 6)
}

fn interval_for_shown(interval_us: u32, shown: u32) -> u32 {
    if interval_us == 0 {
        return 0;
    }
    let shown = u64::from(shown.max(1));
    ((u64::from(interval_us) + shown / 2) / shown).clamp(1, u64::from(u32::MAX)) as u32
}

fn parse_reflex_limit(value: Option<&str>) -> u32 {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else { return 0 };
    if matches!(raw.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no" | "none") {
        return 0;
    }
    match raw.parse::<f64>() {
        Ok(fps) if fps.is_finite() && (1.0..=1000.0).contains(&fps) => {
            (1_000_000.0 / fps).round().clamp(1.0, 1_000_000.0) as u32
        }
        _ => {
            tracing::warn!(value = raw, "Reflex: LEILA_REFLEX_LIMIT is not a frame rate from 1 to 1000 fps; no limit");
            0
        }
    }
}

fn limit_base_us() -> u32 {
    static US: OnceLock<u32> = OnceLock::new();
    *US.get_or_init(|| {
        let us = parse_reflex_limit(std::env::var("LEILA_REFLEX_LIMIT").ok().as_deref());
        if us != 0 {
            if !sleep_enabled() {
                tracing::warn!(
                    "Reflex: LEILA_REFLEX_LIMIT is set while LEILA_REFLEX_SLEEP is off; the driver's limiter acts inside the sleep call"
                );
            }
            tracing::info!(
                interval_us = us,
                "Reflex: frame rate limit asked for (LEILA_REFLEX_LIMIT); the driver's sleep paces the title's frames, divided by the pictures frame generation shows"
            );
        }
        us
    })
}

fn parse_sync_fg(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    })
}

fn sync_fg_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sync_fg(std::env::var("LEILA_REFLEX_SYNC_FG").ok().as_deref());
        if on {
            tracing::info!(
                "Reflex: the driver is told the frame generation multiplier (LEILA_REFLEX_SYNC_FG=1)"
            );
        }
        on
    })
}

pub(crate) fn pictures_a_frame() -> u32 {
    shown_per_frame()
}

pub(crate) fn limit_ms() -> f64 {
    f64::from(limit_base_us()) / 1e3
}

fn effective_limit_us() -> u32 {
    interval_for_shown(limit_base_us(), shown_per_frame())
}

fn wanted_limit(wanted: u8) -> u32 {
    if wanted == Mode::Off as u8 { 0 } else { effective_limit_us() }
}

fn tell_frame_generation(api: &Api, shown: u32) {
    let Some(set) = api.set_reflex_sync else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "Reflex: LEILA_REFLEX_SYNC_FG is set but NVAPI has no NvAPI_D3D_SetReflexSync (driver older than R530)"
            );
        });
        return;
    };
    let mut params = ReflexSync::frame_generation(shown.clamp(1, 6) as u8);
    static SYNCING: Mutex<()> = Mutex::new(());
    let _one = SYNCING.lock().unwrap_or_else(PoisonError::into_inner);
    let status = unsafe { set(api.device as *mut c_void, &mut params) };
    if status != 0 {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(status, "Reflex: NvAPI_D3D_SetReflexSync refused the frame generation multiplier");
        });
    }
}

pub(crate) fn set_shown_per_frame(shown: u32) {
    let shown = shown.clamp(1, 6);
    if SHOWN_PER_FRAME.swap(shown, Relaxed) == shown {
        return;
    }
    if let Some(api) = api()
        && !api.streamline
        && !api.intel
        && sync_fg_enabled()
    {
        tell_frame_generation(api, shown);
    }
}

fn api() -> Option<&'static Api> {
    let wanted = wanted_now();
    let limit = wanted_limit(wanted);
    if GIVEN.load(Relaxed) != wanted || GIVEN_US.load(Relaxed) != limit {
        give(wanted);
    }
    if crate::xefg::latency() {
        return Some(&INTEL);
    }
    if ACTIVE.load(Relaxed) { API.get()?.as_ref().ok() } else { None }
}

pub(crate) fn follow() {
    let _ = api();
}

fn active() -> bool {
    ACTIVE.load(Relaxed) || crate::xefg::latency()
}

#[cold]
fn give(wanted: u8) {
    static GIVING: Mutex<()> = Mutex::new(());
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let limit = wanted_limit(wanted);
    if GIVEN.load(Relaxed) == wanted && GIVEN_US.load(Relaxed) == limit {
        return;
    }
    let mode_changed = GIVEN.load(Relaxed) != wanted;
    let on = wanted != Mode::Off as u8;
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on && mode_changed {
                tracing::info!("Reflex: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let boost = wanted == Mode::Boost as u8;
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us: limit,
                use_markers: 1,
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            let status = if api.streamline {
                crate::slfg::reflex_set(u32::from(on) + u32::from(boost), limit)
            } else {
                unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) }
            };
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on && mode_changed {
                tracing::info!(
                    boost,
                    minimum_interval_us = limit,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else if on {
                tracing::info!(minimum_interval_us = limit, "Reflex: the driver's sleep settings changed");
                true
            } else if mode_changed {
                tracing::info!("Reflex: low latency mode off");
                false
            } else {
                false
            }
        }
    };
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Relaxed);
    GIVEN_US.store(limit, Relaxed);
    if active
        && on
        && let Some(Ok(api)) = API.get()
        && !api.streamline
        && sync_fg_enabled()
    {
        tell_frame_generation(api, shown_per_frame());
    }
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let host = crate::host::host().ok_or("no host device")?;
    if crate::slfg::reflex_ready() {
        tracing::info!("Reflex: through Streamline (its frame generation needs Streamline's Reflex and PCL markers)");
        return Ok(Api {
            streamline: true,
            intel: false,
            device: 0,
            set_sleep_mode: unused_mode,
            sleep: unused_sleep,
            marker: unused_marker,
            set_reflex_sync: None,
        });
    }
    let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
    }
    let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
    let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
    let find = |id: u32, name: &str| {
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    let (initialize, set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(find(INITIALIZE, "NvAPI_Initialize")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    let set_reflex_sync = {
        let f = unsafe { query(SET_REFLEX_SYNC) };
        (!f.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut ReflexSync) -> i32>(f) })
    };
    let status = unsafe { initialize() };
    if status != 0 {
        return Err(format!("NvAPI_Initialize: status {status}"));
    }
    Ok(Api { streamline: false, intel: false, device: host.device.as_raw() as usize, set_sleep_mode, sleep, marker, set_reflex_sync })
}

static LAST: AtomicU64 = AtomicU64::new(0);

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

static TICK: AtomicU64 = AtomicU64::new(0);
static FLIPPED: AtomicU64 = AtomicU64::new(0);

static BUILT: AtomicU64 = AtomicU64::new(0);

type Frame = (u64, bool);

#[derive(Default)]
struct Submitting {
    posted: VecDeque<Frame>,
    current: Option<Frame>,
}

const POSTED: usize = 4;

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    static SUBMITTING: OnceLock<Mutex<Submitting>> = OnceLock::new();
    SUBMITTING.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn mark(api: &Api, frame: u64, kind: Kind) {
    if api.streamline {
        if crate::slfg::pcl_marker(frame, kind as u32) != 0 {
            REFUSED.fetch_add(1, Relaxed);
        }
        return;
    }
    if api.intel {
        if crate::xefg::mark(frame, kind as u32) < 0 {
            REFUSED.fetch_add(1, Relaxed);
        }
        return;
    }
    let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
    if unsafe { (api.marker)(api.device as *mut c_void, &mut marker) } != 0 {
        REFUSED.fetch_add(1, Relaxed);
    }
}

fn parse_sleep_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn sleep_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sleep_enabled(std::env::var("LEILA_REFLEX_SLEEP").ok().as_deref());
        if !on {
            tracing::info!(
                "Reflex: pre-tick CPU sleep disabled (LEILA_REFLEX_SLEEP=0); Streamline Reflex & PCL markers remain active for frame generation"
            );
        }
        on
    })
}

pub fn tick_begin() {
    let since = STEP_CLOCK.get_or_init(Instant::now).elapsed().as_millis() as u64;
    LAST_STEP.store(since + 1, Relaxed);
    crate::hitch::stands(crate::hitch::Role::Update);
    crate::present_latency::frame_begin();
    let paced = crate::cardpace::tick_begin();
    let Some(api) = api() else { return };
    let frame = number();
    if api.intel || (sleep_enabled() && !paced) {
        let _zone = leila_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let before = Instant::now();
        let refused = if api.streamline {
            crate::slfg::reflex_sleep(frame) != 0
        } else if api.intel {
            crate::xefg::sleep(frame) < 0
        } else {
            unsafe { (api.sleep)(api.device as *mut c_void) != 0 }
        };
        if refused {
            REFUSED.fetch_add(1, Relaxed);
        }
        slept(before.elapsed().as_micros() as u64);
    }
    TICK.store(frame, Relaxed);
    TICKS.lock().unwrap_or_else(PoisonError::into_inner)[(frame % 8) as usize] = Some((frame, Instant::now()));
    mark(api, frame, Kind::SimulationStart);
}

static LAST_STEP: AtomicU64 = AtomicU64::new(0);
static STEP_CLOCK: OnceLock<Instant> = OnceLock::new();

pub fn stands_still() -> bool {
    let last = LAST_STEP.load(Relaxed);
    last == 0 || STEP_CLOCK.get().is_none_or(|c| c.elapsed().as_millis() as u64 + 1 >= last + 1_000)
}

static TICKS: Mutex<[Option<(u64, Instant)>; 8]> = Mutex::new([None; 8]);

pub(crate) fn tick_of(frame: u64) -> Option<Instant> {
    let ticks = TICKS.lock().unwrap_or_else(PoisonError::into_inner);
    ticks[(frame % 8) as usize].filter(|(f, _)| *f == frame).map(|(_, at)| at)
}

fn slept(us: u64) {
    SLEEPS.fetch_add(1, Relaxed);
    SLEPT_US.fetch_add(us, Relaxed);
    LONGEST_US.fetch_max(us, Relaxed);
}

pub fn tick_end() {
    crate::cardpace::tick_end();
    let frame = TICK.swap(0, Relaxed);
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::SimulationEnd);
    }
}

pub fn frame_built() {
    crate::cardpace::frame_built();
    let frame = TICK.load(Relaxed);
    if frame == 0 {
        if !active() || FLIPPED.load(Relaxed) == 0 {
            crate::frame_warp::frame_built();
        }
        return;
    }
    if FLIPPED.swap(frame, Relaxed) == frame {
        return;
    }
    crate::frame_warp::frame_built();
    if BUILT.swap(frame, Relaxed) != 0 {
        NOT_BEGUN.fetch_add(1, Relaxed);
    }
}

pub fn frame_posted(token: u64) {
    crate::hitch::stands(crate::hitch::Role::Render);
    crate::cardpace::frame_posted(token == 0);
    if token == 0 {
        crate::frame_warp::frame_begun();
    }
    let built = BUILT.swap(0, Relaxed);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !active() {
        return;
    }
    let frame = if built != 0 { (built, true) } else { (number(), false) };
    let mut submitting = submitting();
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

pub(crate) fn submit_begin() {
    crate::cardpace::submit_begin();
    let Some(api) = api() else { return };
    let frame = {
        let mut submitting = submitting();
        let frame = submitting.posted.pop_front().unwrap_or_else(|| (number(), false));
        submitting.current = Some(frame);
        frame.0
    };
    mark(api, frame, Kind::SubmitStart);
}

pub(crate) fn present_begin() -> u64 {
    let Some(api) = api() else { return 0 };
    if !api.streamline && !api.intel && sync_fg_enabled() {
        tell_frame_generation(api, shown_per_frame());
    }
    let (frame, ticked) = submitting().current.take().unwrap_or_else(|| (number(), false));
    if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
    mark(api, frame, Kind::SubmitEnd);
    mark(api, frame, Kind::PresentStart);
    PRESENTING.store(frame, Relaxed);
    frame
}

static PRESENTING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presenting() -> u64 {
    if active() { PRESENTING.load(Relaxed) } else { 0 }
}

pub(crate) fn present_end(frame: u64) {
    crate::cardpace::presented();
    if frame != 0
        && let Some(api) = api()
    {
        mark(api, frame, Kind::PresentEnd);
    }
}

pub(crate) fn line() {
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    let longest = LONGEST_US.swap(0, Relaxed);
    if !active() {
        return;
    }
    if sleeps != 0 {
        tracing::info!(
            "  {}: {} sleeps before a game tick since the last line, {:.1} ms on average, the longest {:.1} ms",
            if crate::xefg::latency() { "XeLL" } else { "Reflex" },
            sleeps,
            slept as f64 / 1e3 / sleeps as f64,
            longest as f64 / 1e3,
        );
    }
    tracing::debug!(
        "Reflex since the last line: {} sleeps before a game tick, {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        longest as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

#[cfg(test)]
pub(crate) mod testing {
    use super::{ACTIVE, LONGEST_US, Relaxed, SLEEPS, SLEPT_US};

    pub(crate) struct On;

    impl On {
        pub(crate) fn new() -> Self {
            ACTIVE.store(true, Relaxed);
            On
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            ACTIVE.store(false, Relaxed);
            for count in [&SLEEPS, &SLEPT_US, &LONGEST_US] {
                count.store(0, Relaxed);
            }
        }
    }

    pub(crate) fn slept(us: u64) {
        super::slept(us);
    }
}

#[cfg(test)]
mod tests {
    use super::{ReflexSync, interval_for_shown, parse_reflex_limit, parse_sleep_enabled, parse_sync_fg};
    use std::mem::{offset_of, size_of};

    #[test]
    fn reflex_sync_fg_switch_is_off_unless_explicitly_on() {
        assert!(!parse_sync_fg(None));
        for off in ["", "0", "off", "false", "no", "streamline"] {
            assert!(!parse_sync_fg(Some(off)), "{off:?}");
        }
        for on in ["1", "on", "ON", " true ", "yes"] {
            assert!(parse_sync_fg(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn reflex_sync_layout_matches_nvapi() {
        assert_eq!(size_of::<ReflexSync>(), 48);
        assert_eq!(offset_of!(ReflexSync, flags), 4);
        assert_eq!(offset_of!(ReflexSync, vblank_interval_us), 8);
        assert_eq!(offset_of!(ReflexSync, time_in_queue_us), 12);
        assert_eq!(offset_of!(ReflexSync, time_in_queue_us_target), 16);
        assert_eq!(offset_of!(ReflexSync, fg_multiplier), 20);
        assert_eq!(offset_of!(ReflexSync, dfg_max_multiplier), 21);
        assert_eq!(offset_of!(ReflexSync, dfg_target_fps), 24);
        assert_eq!(offset_of!(ReflexSync, reserved), 28);
        let params = ReflexSync::frame_generation(4);
        assert_eq!(params.version, 48 | 1 << 16);
        assert_eq!(params.flags, 0);
        assert_eq!(params.fg_multiplier, 4);
        assert_eq!(params.dfg_max_multiplier, 0);
        assert_eq!(params.dfg_target_fps, 0);
        assert!(params.reserved1.iter().all(|&b| b == 0));
        assert!(params.reserved.iter().all(|&b| b == 0));
    }

    #[test]
    fn reflex_limit_is_rendered_fps_divided_by_shown_pictures() {
        assert_eq!(parse_reflex_limit(None), 0);
        for off in ["0", "off", "OFF", "false", "no", "none", "  "] {
            assert_eq!(parse_reflex_limit(Some(off)), 0, "{off:?}");
        }
        assert_eq!(parse_reflex_limit(Some("60")), 16_667);
        assert_eq!(parse_reflex_limit(Some(" 30 ")), 33_333);
        assert_eq!(parse_reflex_limit(Some("240")), 4_167);
        for bad in ["abc", "0.5", "1001", "-60", "inf", "NaN"] {
            assert_eq!(parse_reflex_limit(Some(bad)), 0, "{bad:?}");
        }
        assert_eq!(interval_for_shown(0, 5), 0);
        assert_eq!(interval_for_shown(16_667, 1), 16_667);
        assert_eq!(interval_for_shown(16_667, 5), 3_333);
        assert_eq!(interval_for_shown(33_333, 2), 16_667);
        assert_eq!(interval_for_shown(3, 6), 1);
    }

    #[test]
    fn reflex_sleep_defaults_on_and_honors_disable_values() {
        assert!(parse_sleep_enabled(None));
        assert!(parse_sleep_enabled(Some("")));
        assert!(parse_sleep_enabled(Some("1")));
        assert!(parse_sleep_enabled(Some("true")));
        assert!(!parse_sleep_enabled(Some("0")));
        assert!(!parse_sleep_enabled(Some("off")));
        assert!(!parse_sleep_enabled(Some("FALSE")));
        assert!(!parse_sleep_enabled(Some(" no ")));
    }
}
