use std::any::Any;
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{D3D12_VIEWPORT, ID3D12CommandQueue, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3};
use windows::core::Interface;

use crate::host::Host;

pub(crate) mod abi;

const FRAMES_FILE: &str = "libxess_fg.dll";
const LATENCY_FILE: &str = "libxell.dll";
const FAILURES_TO_GIVE_UP: u32 = 8;
const CLOSE_TRIES: u32 = 8;
const IDLE_TO_GIVE_UP: u32 = 300;
const LINE_EVERY_S: u64 = 20;
const OLDEST_RUNTIME: (u16, u16) = (14, 40);
const KEPT_INPUTS: usize = 5;

pub(crate) const BUFFERS: u32 = 3;

struct Frames {
    create: abi::CreateContext,
    logging: abi::SetFramesLog,
    latency: abi::SetLatency,
    init: abi::InitFromDesc,
    swap_chain: abi::GetSwapChain,
    properties: abi::GetProperties,
    enable: abi::SetNumber,
    generated: abi::SetNumber,
    present_id: abi::SetNumber,
    resource: abi::TagResource,
    constants: abi::TagConstants,
    status: abi::GetPresentStatus,
    destroy: abi::OnHandle,
}

struct Latency {
    mode: abi::SetSleepMode,
    sleep: abi::SetNumber,
    marker: abi::AddMarker,
}

struct Runtime {
    frames: Frames,
    latency: Latency,
    context: usize,
    most: u32,
}

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

static CONTEXT: AtomicUsize = AtomicUsize::new(0);
static HOLDS: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicBool = AtomicBool::new(false);
static LATENCY: AtomicBool = AtomicBool::new(false);
static CLOSING: AtomicU32 = AtomicU32::new(0);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static STUCK: AtomicBool = AtomicBool::new(false);
static ADVICE: AtomicU8 = AtomicU8::new(0);
static INPUT_FLAGS: AtomicU32 = AtomicU32::new(abi::INVERTED_DEPTH);
static UNFIT_FORMAT: AtomicBool = AtomicBool::new(false);
static SHOWN_EACH: AtomicU32 = AtomicU32::new(1);

static PRESENTS: AtomicU64 = AtomicU64::new(0);
static TAGGED: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static PRESENT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);

static LAST_ID: AtomicU32 = AtomicU32::new(0);
static SLEPT: Slept = Slept([const { AtomicU64::new(0) }; 16]);

struct Slept([AtomicU64; 16]);

impl Slept {
    fn note(&self, frame: u64, id: u32) {
        self.0[id as usize % self.0.len()].store(frame << 32 | u64::from(id), Release);
    }

    fn id(&self, frame: u64) -> Option<u32> {
        let known = |slot: &AtomicU64| Some(slot.load(Acquire)).filter(|kept| kept >> 32 == frame & 0xffff_ffff);
        if frame == 0 { None } else { self.0.iter().find_map(known).map(|kept| kept as u32).filter(|&id| id != 0) }
    }
}

#[derive(Default)]
struct State {
    on: bool,
    generated: u32,
    most: u32,
    flags: u32,
    failures: u32,
    idle: u32,
    sizes: Option<[[u32; 2]; 2]>,
    last: Option<Instant>,
    called: Option<Instant>,
    said: Option<Instant>,
    kept: Vec<Box<dyn Any + Send>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Missing {
    Number,
    OneSize,
    Camera,
    Unusable,
}

impl Missing {
    fn also_for_fsr(self) -> bool {
        self == Missing::Camera
    }

    fn text(self) -> &'static str {
        match self {
            Missing::Number => "the presented frames carry no frame number",
            Missing::OneSize => "the depth and the motion vectors are not of one size",
            Missing::Camera => "the camera of the frames is not known",
            Missing::Unusable => "the frame's depth, motion vectors or projection cannot be used",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Advice {
    Driver = 1,
    Runtime = 2,
}

pub(crate) enum Closed {
    Gone,
    NotYet,
    Kept(IDXGISwapChain3),
}

pub(crate) struct Frame {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub size: [u32; 2],
    pub view: [[f32; 4]; 4],
    pub projection: [[f32; 4]; 4],
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub reset: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(code: i32) -> bool {
    code < 0
}

fn named(what: &str, code: i32) -> String {
    format!("{what}: {code}, {}", abi::result_name(code))
}

fn checked(what: &str, code: i32) -> Result<(), String> {
    if failed(code) { Err(named(what, code)) } else { Ok(()) }
}

fn said(name: &str, message: *const c_char, level: i32) {
    if message.is_null() {
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    let n = SAID.fetch_add(1, Relaxed);
    if n >= 100 && !n.is_multiple_of(1000) {
        return;
    }
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= abi::LOG_ERROR {
        tracing::error!("{name}: {}", text.trim_end());
    } else {
        tracing::warn!("{name}: {}", text.trim_end());
    }
}

unsafe extern "C" fn frames_said(message: *const c_char, level: i32, _: *mut c_void) {
    said("XeSS frame generation", message, level);
}

unsafe extern "C" fn latency_said(message: *const c_char, level: i32) {
    said("XeLL", message, level);
}

fn excluded(wine: bool, streamline: bool) -> Option<&'static str> {
    if wine {
        Some("XeSS frame generation needs Windows")
    } else if streamline {
        Some("NVIDIA's frame timing holds the window in this run")
    } else {
        None
    }
}

pub(crate) fn found() -> Result<(), String> {
    if let Some(why) = excluded(crate::host::on_wine(), crate::slfg::backend_streamline()) {
        return Err(why.to_owned());
    }
    for name in [LATENCY_FILE, FRAMES_FILE] {
        crate::xess::file_in_folder(name)?;
    }
    Ok(())
}

pub(crate) fn most() -> u32 {
    loaded().map_or(1, |runtime| runtime.most)
}

pub(crate) fn look() {
    let _ = runtime();
}

fn advise(advice: Advice) {
    ADVICE.store(advice as u8, Relaxed);
}

pub(crate) fn why_fsr() -> &'static str {
    let key = if unfit() {
        "status.fg_xess_picture"
    } else {
        match ADVICE.load(Relaxed) {
            1 => "status.fg_xess_driver",
            2 => "status.fg_xess_runtime",
            _ => "status.fg_xess_fsr",
        }
    };
    leila_core::i18n::text(key)
}

pub(crate) fn prepare() -> Result<(), String> {
    RUNTIME.get_or_init(load).as_ref().map(|_| ()).map_err(Clone::clone)
}

fn runtime() -> Option<&'static Runtime> {
    match RUNTIME.get_or_init(load) {
        Ok(runtime) => Some(runtime),
        Err(why) => {
            crate::dlssfg::give_up_xess(why);
            None
        }
    }
}

fn loaded() -> Option<&'static Runtime> {
    RUNTIME.get()?.as_ref().ok()
}

fn needs_runtime(error: Option<i32>) -> bool {
    matches!(error, Some(126 | 127))
}

fn not_opened(name: &str, error: &std::io::Error) -> String {
    if needs_runtime(error.raw_os_error()) {
        format!("{name} did not open: the Microsoft Visual C++ Runtime is missing or too old")
    } else {
        format!("{name} did not open ({error})")
    }
}

fn too_old(version: [u16; 4]) -> bool {
    (version[0], version[1]) < OLDEST_RUNTIME
}

fn microsoft_runtime() -> Option<[u16; 4]> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    const FILE: &str = "msvcp140.dll";
    if let Some((_, version)) = crate::dlssfg::loaded_dll_path_and_version(FILE) {
        return Some(version);
    }
    let mut buffer = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    let system = buffer.get(..length).map(|p| std::path::PathBuf::from(std::ffi::OsString::from_wide(p)));
    let program = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let file = [program, system].into_iter().flatten().map(|folder| folder.join(FILE)).find(|file| file.is_file())?;
    crate::dlssfg::file_version(&std::fs::read(file).ok()?)
}

fn runtime_fits() -> Result<(), String> {
    match microsoft_runtime() {
        Some(v) if too_old(v) => {
            advise(Advice::Runtime);
            Err(format!("it needs a newer Microsoft Visual C++ Runtime (at least 14.40; here is {}.{})", v[0], v[1]))
        }
        _ => Ok(()),
    }
}

fn open_file(name: &str) -> Result<isize, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
    };
    let path = crate::xess::file_in_folder(name)?;
    let path = std::path::absolute(Path::new(&path)).map_err(|e| e.to_string())?;
    if crate::xess::verify_wanted() {
        crate::xess::verify_signature(&path)?;
    } else {
        tracing::warn!("XeSS: {name}'s signature is not checked (LEILA_XESS_VERIFY=0)");
    }
    let wide = crate::xess::wide(&path.display().to_string());
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    };
    if module.is_null() {
        let error = std::io::Error::last_os_error();
        if needs_runtime(error.raw_os_error()) {
            advise(Advice::Runtime);
        }
        return Err(not_opened(name, &error));
    }
    Ok(module as isize)
}

fn load() -> Result<Runtime, String> {
    found()?;
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let device = host.device.as_raw();
    runtime_fits()?;
    let latency_module = open_file(LATENCY_FILE)?;
    let frames_module = open_file(FRAMES_FILE)?;
    let export = |module: isize, file: &str, name: &CStr| -> Result<usize, String> {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
        unsafe { GetProcAddress(module as _, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("{file} has no {}", name.to_string_lossy()))
    };
    macro_rules! latency {
        ($name:literal, $t:ty) => {
            unsafe { std::mem::transmute::<usize, $t>(export(latency_module, LATENCY_FILE, $name)?) }
        };
    }
    macro_rules! frames {
        ($name:literal, $t:ty) => {
            unsafe { std::mem::transmute::<usize, $t>(export(frames_module, FRAMES_FILE, $name)?) }
        };
    }
    let frames = Frames {
        create: frames!(c"xefgSwapChainD3D12CreateContext", abi::CreateContext),
        logging: frames!(c"xefgSwapChainSetLoggingCallback", abi::SetFramesLog),
        latency: frames!(c"xefgSwapChainSetLatencyReduction", abi::SetLatency),
        init: frames!(c"xefgSwapChainD3D12InitFromSwapChainDesc", abi::InitFromDesc),
        swap_chain: frames!(c"xefgSwapChainD3D12GetSwapChainPtr", abi::GetSwapChain),
        properties: frames!(c"xefgSwapChainGetProperties", abi::GetProperties),
        enable: frames!(c"xefgSwapChainSetEnabled", abi::SetNumber),
        generated: frames!(c"xefgSwapChainSetNumInterpolatedFrames", abi::SetNumber),
        present_id: frames!(c"xefgSwapChainSetPresentId", abi::SetNumber),
        resource: frames!(c"xefgSwapChainD3D12TagFrameResource", abi::TagResource),
        constants: frames!(c"xefgSwapChainTagFrameConstants", abi::TagConstants),
        status: frames!(c"xefgSwapChainGetLastPresentStatus", abi::GetPresentStatus),
        destroy: frames!(c"xefgSwapChainDestroy", abi::OnHandle),
    };
    let latency = Latency {
        mode: latency!(c"xellSetSleepMode", abi::SetSleepMode),
        sleep: latency!(c"xellSleep", abi::SetNumber),
        marker: latency!(c"xellAddMarkerData", abi::AddMarker),
    };
    let make_latency = latency!(c"xellD3D12CreateContext", abi::CreateContext);
    let drop_latency = latency!(c"xellDestroyContext", abi::OnHandle);
    let latency_log = latency!(c"xellSetLoggingCallback", abi::SetLatencyLog);
    let versions = [
        frames!(c"xefgSwapChainGetVersion", abi::GetVersion),
        latency!(c"xellGetVersion", abi::GetVersion),
    ]
    .map(|get| {
        let mut v = abi::Version::default();
        let code = unsafe { get(&mut v) };
        if failed(code) { "?".to_owned() } else { format!("{}.{}.{}", v.major, v.minor, v.patch) }
    });

    let mut probe: abi::Handle = std::ptr::null_mut();
    let code = unsafe { (frames.create)(device, &mut probe) };
    if failed(code) || probe.is_null() {
        note_driver(code);
        return Err(named("this graphics card or its driver does not take XeSS frame generation", code));
    }
    let mut properties = abi::Properties::default();
    let asked = unsafe { (frames.properties)(probe, &mut properties) };
    unsafe { (frames.destroy)(probe) };
    let most = if failed(asked) { 1 } else { properties.most_generated.clamp(1, 5) };

    let mut context: abi::Handle = std::ptr::null_mut();
    let code = unsafe { make_latency(device, &mut context) };
    if failed(code) || context.is_null() {
        if !context.is_null() {
            unsafe { drop_latency(context) };
        }
        note_driver(code);
        return Err(named("this graphics card or its driver does not take XeLL", code));
    }
    unsafe { latency_log(context, abi::LOG_WARNING, Some(latency_said)) };
    tracing::info!(
        frame_generation = versions[0],
        latency = versions[1],
        most,
        "XeSS frame generation: loaded, at most {most} generated to each frame"
    );
    Ok(Runtime { frames, latency, context: context as usize, most })
}

fn note_driver(code: i32) {
    if code == abi::OLD_DRIVER {
        advise(Advice::Driver);
    }
}

fn fits(format: DXGI_FORMAT) -> bool {
    format != DXGI_FORMAT_R16G16B16A16_FLOAT
}

pub(crate) fn unfit() -> bool {
    UNFIT_FORMAT.load(Relaxed)
}

pub(crate) fn stuck() -> bool {
    STUCK.load(Acquire)
}

fn count() -> u32 {
    if unfit() || stuck() { 0 } else { crate::dlssfg::asked_of_xess() }
}

fn leaves(wanted: u32, others: bool, fits: bool, made_with: u32, seen: u32) -> bool {
    !fits || if wanted == 0 { others } else { made_with != seen }
}

pub(crate) fn another_swap_chain(format: DXGI_FORMAT) -> bool {
    let fits = fits(format);
    UNFIT_FORMAT.store(!fits, Relaxed);
    if stuck() {
        return false;
    }
    let wanted = count();
    if !live() {
        return wanted != 0 && crate::dlssfg::generated_each() == 0 && runtime().is_some();
    }
    let others = crate::dlssfg::asked_of_others() != 0 || crate::frame_warp::asked();
    lock(&STATE).as_ref().is_none_or(|s| leaves(wanted, others, fits, s.flags, INPUT_FLAGS.load(Relaxed)))
}

pub(crate) struct Opening {
    handle: usize,
    flags: u32,
}

pub(crate) fn open(host: &Host, format: DXGI_FORMAT) -> Option<Opening> {
    UNFIT_FORMAT.store(!fits(format), Relaxed);
    if count() == 0 || crate::dlssfg::generated_each() != 0 {
        return None;
    }
    let runtime = runtime()?;
    let mut handle: abi::Handle = std::ptr::null_mut();
    let code = unsafe { (runtime.frames.create)(host.device.as_raw(), &mut handle) };
    if failed(code) || handle.is_null() {
        note_driver(code);
        crate::dlssfg::give_up_xess(&named("no context", code));
        return None;
    }
    unsafe { (runtime.frames.logging)(handle, abi::LOG_WARNING, Some(frames_said), std::ptr::null_mut()) };
    HOLDS.store(true, Release);
    Some(Opening { handle: handle as usize, flags: INPUT_FLAGS.load(Relaxed) })
}

impl Opening {
    pub(crate) fn make(
        self,
        host: &Host,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
        queue: &ID3D12CommandQueue,
        factory: &IDXGIFactory2,
    ) -> Option<IDXGISwapChain3> {
        let runtime = loaded()?;
        match self.swap_chain(runtime, host, hwnd, desc, queue, factory) {
            Ok(swap_chain) => {
                *lock(&STATE) = Some(State {
                    generated: told_at_first(runtime.most),
                    most: runtime.most,
                    flags: self.flags,
                    ..State::default()
                });
                WINDOW.store(hwnd.0 as usize, Relaxed);
                CONTEXT.store(self.handle, Release);
                CLOSING.store(0, Relaxed);
                LATENCY.store(true, Release);
                LIVE.store(true, Release);
                crate::reflex::follow();
                tracing::info!(
                    most = runtime.most,
                    buffers = desc.BufferCount,
                    "XeSS frame generation: the swap chain is Intel's"
                );
                Some(swap_chain)
            }
            Err(why) => {
                sleep_mode(runtime, false);
                if failed(unsafe { (runtime.frames.destroy)(self.handle as abi::Handle) }) {
                    WINDOW.store(hwnd.0 as usize, Relaxed);
                    CLOSING.store(0, Relaxed);
                    CONTEXT.store(self.handle, Release);
                }
                HOLDS.store(false, Release);
                crate::dlssfg::give_up_xess(&why);
                None
            }
        }
    }

    fn swap_chain(
        &self,
        runtime: &Runtime,
        host: &Host,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
        queue: &ID3D12CommandQueue,
        factory: &IDXGIFactory2,
    ) -> Result<IDXGISwapChain3, String> {
        let handle = self.handle as abi::Handle;
        let context = runtime.context as abi::Handle;
        if !host.drain_graphics() {
            return Err("the graphics card did not finish its work in time".to_owned());
        }
        checked("the latency context was refused", unsafe { (runtime.frames.latency)(handle, context) })?;
        let params = abi::InitParams {
            application_swap_chain: std::ptr::null_mut(),
            flags: self.flags,
            most_generated: runtime.most,
            creation_node_mask: 0,
            visible_node_mask: 0,
            temp_buffer_heap: std::ptr::null_mut(),
            buffer_heap_offset: 0,
            temp_texture_heap: std::ptr::null_mut(),
            texture_heap_offset: 0,
            pipeline_library: std::ptr::null_mut(),
            interface_mode: abi::INTERFACE_NONE,
        };
        checked("the swap chain was refused", unsafe {
            (runtime.frames.init)(handle, hwnd.0, desc, std::ptr::null(), queue.as_raw(), factory.as_raw(), &params)
        })?;
        checked("the low latency mode was refused", sleep_mode(runtime, true))?;
        swap_chain_of(runtime, handle)
    }
}

fn told_at_first(most: u32) -> u32 {
    if most == 1 { 1 } else { 0 }
}

fn swap_chain_of(runtime: &Runtime, handle: abi::Handle) -> Result<IDXGISwapChain3, String> {
    let mut raw = std::ptr::null_mut();
    let code = unsafe { (runtime.frames.swap_chain)(handle, &IDXGISwapChain3::IID, &mut raw) };
    checked("no swap chain came back", code)?;
    if raw.is_null() {
        return Err("no swap chain came back".to_owned());
    }
    Ok(unsafe { IDXGISwapChain3::from_raw(raw) })
}

fn sleep_mode(runtime: &Runtime, on: bool) -> i32 {
    let mode = abi::SleepMode { interval_us: 0, flags: if on { abi::LOW_LATENCY } else { 0 } };
    unsafe { (runtime.latency.mode)(runtime.context as abi::Handle, &mode) }
}

pub(crate) fn live() -> bool {
    LIVE.load(Acquire)
}

pub(crate) fn holds() -> bool {
    HOLDS.load(Acquire)
}

pub(crate) fn resizing(host: &Host) {
    if !live() {
        return;
    }
    pause();
    host.drain_graphics();
}

fn pause() {
    let handle = CONTEXT.load(Acquire);
    let Some(runtime) = loaded().filter(|_| handle != 0) else { return };
    if let Some(state) = lock(&STATE).as_mut() {
        if state.on {
            unsafe { (runtime.frames.enable)(handle as abi::Handle, 0) };
        }
        state.on = false;
        state.sizes = None;
        state.last = None;
    }
    shows(1);
}

fn shows(each: u32) {
    SHOWN_EACH.store(each, Relaxed);
    crate::reflex::set_shown_per_frame(each);
}

pub(crate) fn closing(host: &Host) {
    if !live() {
        return;
    }
    pause();
    LATENCY.store(false, Release);
    LIVE.store(false, Release);
    host.drain_graphics();
}

#[derive(Debug, PartialEq)]
enum Refused {
    TryAgain,
    KeepIt,
    LeaveIt,
}

fn refused(tries: u32, same_window: bool) -> Refused {
    if !same_window {
        Refused::LeaveIt
    } else if tries < CLOSE_TRIES {
        Refused::TryAgain
    } else {
        Refused::KeepIt
    }
}

pub(crate) fn close(host: &Host, hwnd: HWND) -> Closed {
    let handle = CONTEXT.load(Acquire);
    let Some(runtime) = loaded().filter(|_| handle != 0) else { return Closed::Gone };
    closing(host);
    host.drain_graphics();
    let code = unsafe { (runtime.frames.destroy)(handle as abi::Handle) };
    if !failed(code) {
        let_go(runtime);
        tracing::info!("XeSS frame generation: off, the swap chain is the layer's again");
        return Closed::Gone;
    }
    let tries = CLOSING.fetch_add(1, Relaxed) + 1;
    if tries == 1 {
        tracing::warn!("{}", named("XeSS frame generation: its swap chain was not let go yet", code));
    }
    match refused(tries, WINDOW.load(Relaxed) == hwnd.0 as usize) {
        Refused::TryAgain => return Closed::NotYet,
        Refused::KeepIt => match swap_chain_of(runtime, handle as abi::Handle) {
            Ok(swap_chain) => {
                sleep_mode(runtime, false);
                HOLDS.store(true, Release);
                STUCK.store(true, Release);
                LIVE.store(true, Release);
                crate::reflex::follow();
                tracing::warn!(
                    "{}",
                    named("XeSS frame generation: its swap chain is kept without added frames until the restart", code)
                );
                return Closed::Kept(swap_chain);
            }
            Err(why) if tries == CLOSE_TRIES => tracing::error!("XeSS frame generation: {why}; another swap chain is tried"),
            Err(_) => {}
        },
        Refused::LeaveIt => {}
    }
    crate::dlssfg::give_up_xess(&named("its swap chain was not let go", code));
    Closed::Gone
}

fn let_go(runtime: &Runtime) {
    CONTEXT.store(0, Release);
    HOLDS.store(false, Release);
    STUCK.store(false, Release);
    CLOSING.store(0, Relaxed);
    WINDOW.store(0, Relaxed);
    sleep_mode(runtime, false);
    if let Some(state) = lock(&STATE).take() {
        for inputs in state.kept {
            crate::host::retire(inputs);
        }
    }
    crate::reflex::follow();
}

pub(crate) fn another_made() {
    if CONTEXT.load(Acquire) == 0 || live() {
        return;
    }
    if let Some(runtime) = loaded() {
        let_go(runtime);
        tracing::warn!("XeSS frame generation: its swap chain is left behind; the window has another one");
    }
}

fn next_id(last: &AtomicU32) -> u32 {
    last.fetch_add(1, Relaxed).wrapping_add(1)
}

pub(crate) fn latency() -> bool {
    LATENCY.load(Acquire)
}

pub(crate) fn sleep(frame: u64) -> i32 {
    let Some(runtime) = loaded() else { return -1 };
    let id = next_id(&LAST_ID);
    let code = unsafe { (runtime.latency.sleep)(runtime.context as abi::Handle, id) };
    if failed(code) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("{}", named("XeLL: the wait before a frame was refused (said once)", code)));
    }
    SLEPT.note(frame, id);
    code
}

pub(crate) fn mark(frame: u64, kind: u32) -> i32 {
    let Some(runtime) = loaded() else { return -1 };
    let Some(id) = SLEPT.id(frame) else { return 0 };
    unsafe { (runtime.latency.marker)(runtime.context as abi::Handle, id, kind) }
}

fn input_flags(depth_inverted: bool, vectors_jittered: bool) -> u32 {
    let flag = |on: bool, bit: u32| if on { bit } else { 0 };
    flag(depth_inverted, abi::INVERTED_DEPTH) | flag(vectors_jittered, abi::JITTERED_VECTORS)
}

fn milliseconds(step: Option<Duration>) -> f32 {
    step.map_or(0.0, |s| s.as_secs_f32() * 1e3).clamp(0.0, 1000.0)
}

fn constants(frame: &Frame, reset: bool, frame_ms: f32) -> abi::FrameConstants {
    abi::FrameConstants {
        view: frame.view,
        projection: frame.projection,
        jitter: frame.jitter,
        vectors_scale: frame.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
        reset: u32::from(reset || frame.reset),
        frame_ms,
    }
}

fn input(kind: i32, resource: &ID3D12Resource, size: [u32; 2]) -> abi::ResourceData {
    abi::ResourceData {
        kind,
        validity: abi::UNTIL_NEXT_PRESENT,
        base: [0, 0],
        size,
        resource: resource.as_raw(),
        state: abi::NON_PIXEL_SHADER_RESOURCE,
    }
}

fn picture(bars: Option<D3D12_VIEWPORT>) -> Option<abi::ResourceData> {
    let part = crate::slfg::picture_extent(&bars?);
    Some(abi::ResourceData {
        kind: abi::BACK_BUFFER,
        validity: abi::UNTIL_NEXT_PRESENT,
        base: [part.left, part.top],
        size: [part.width, part.height],
        resource: std::ptr::null_mut(),
        state: 0,
    })
}

fn tag(runtime: &Runtime, handle: abi::Handle, id: u32, frame: &Frame, window: [u32; 2], reset: bool, frame_ms: f32) -> bool {
    let constants = constants(frame, reset, frame_ms);
    let inputs = [
        Some(input(abi::DEPTH, &frame.depth, frame.size)),
        Some(input(abi::MOTION_VECTORS, &frame.vectors, frame.size)),
        picture(crate::planes::aspect_viewport(window)),
    ];
    let mut code = unsafe { (runtime.frames.constants)(handle, id, &constants) };
    for data in inputs.iter().flatten() {
        if failed(code) {
            break;
        }
        code = unsafe { (runtime.frames.resource)(handle, std::ptr::null_mut(), id, data) };
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::info!(
            code,
            inputs = ?frame.size,
            window = ?window,
            jitter = ?frame.jitter,
            vectors_scale = ?constants.vectors_scale,
            frame_ms,
            "XeSS frame generation: the first frame with inputs"
        );
    });
    !failed(code)
}

fn latency_follows(host: &Host, runtime: &Runtime, on: bool) {
    if latency() == on || !host.finish_all() {
        return;
    }
    let code = sleep_mode(runtime, on);
    if on && failed(code) {
        crate::dlssfg::give_up_xess(&named("the low latency mode was refused", code));
        return;
    }
    LATENCY.store(on, Release);
    crate::reflex::follow();
}

pub(crate) fn before_present(host: &Host, frame: u64, window: [u32; 2]) {
    let handle = CONTEXT.load(Acquire);
    let Some(runtime) = loaded().filter(|_| live() && handle != 0) else { return };
    let wanted = count();
    if wanted != 0 {
        latency_follows(host, runtime, true);
    }
    PRESENTS.fetch_add(1, Relaxed);
    if let Some(state) = lock(&STATE).as_mut() {
        give_frame(runtime, handle as abi::Handle, state, frame, window, wanted.min(state.most));
        state.called = Some(Instant::now());
    }
    if wanted == 0 {
        latency_follows(host, runtime, false);
    }
}

fn give_frame(runtime: &Runtime, handle: abi::Handle, state: &mut State, frame: u64, window: [u32; 2], wanted: u32) {
    let numbered = SLEPT.id(frame);
    let now = Instant::now();
    let step = state.last.replace(now).map(|last| now.duration_since(last));
    let calm = wanted == 0 || crate::dlssfg::calm_for_makers();
    let given = calm && crate::dlssfg::frame_waits();
    let inputs = crate::dlssfg::for_streamline(wanted != 0 && numbered.is_some() && calm);
    let earlier = state.sizes.take();
    let mut tagged = false;
    let mut missing = not_given(given, numbered.is_some(), inputs.is_some());
    if let Some(f) = &inputs {
        let (inverted, jittered) = f.input_kind();
        let flags = input_flags(inverted, jittered);
        INPUT_FLAGS.store(flags, Relaxed);
        match f.for_xess() {
            Ok(frame) if flags == state.flags => {
                let sizes = Some([frame.size, window]);
                let reset = !state.on || earlier != sizes;
                switch(runtime, handle, state, true, wanted);
                if let Some(id) = numbered.filter(|_| state.on) {
                    tagged = tag(runtime, handle, id, &frame, window, reset, milliseconds(step));
                    if tagged {
                        TAGGED.fetch_add(1, Relaxed);
                        state.sizes = sizes;
                    } else {
                        fails(state, "a frame's inputs were refused");
                    }
                }
            }
            Ok(_) => {}
            Err(why) => missing = Some(why),
        }
    }
    if let Some(f) = inputs {
        state.kept.push(f.keep);
        while state.kept.len() > KEPT_INPUTS {
            crate::host::retire(state.kept.remove(0));
        }
    }
    if !tagged {
        switch(runtime, handle, state, false, wanted);
    }
    state.idle = idles(state.idle, wanted, tagged, missing);
    if state.idle == IDLE_TO_GIVE_UP
        && let Some(why) = missing
    {
        crate::dlssfg::give_up_xess(why.text());
    }
    let Some(id) = numbered.filter(|_| wanted != 0) else { return };
    let code = unsafe { (runtime.frames.present_id)(handle, id) };
    if failed(code) {
        fails(state, &named("a frame number was refused", code));
    }
}

fn not_given(given: bool, numbered: bool, usable: bool) -> Option<Missing> {
    match (given, numbered, usable) {
        (true, false, _) => Some(Missing::Number),
        (true, true, false) => Some(Missing::Unusable),
        _ => None,
    }
}

fn idles(before: u32, wanted: u32, tagged: bool, missing: Option<Missing>) -> u32 {
    if wanted == 0 || tagged {
        0
    } else if missing.is_some_and(|why| !why.also_for_fsr()) {
        before.saturating_add(1)
    } else {
        before
    }
}

fn switch(runtime: &Runtime, handle: abi::Handle, state: &mut State, on: bool, wanted: u32) {
    if on && wanted != state.generated {
        let code = unsafe { (runtime.frames.generated)(handle, wanted) };
        if failed(code) {
            crate::dlssfg::give_up_xess(&named("another number of added frames was refused", code));
            return;
        }
        state.generated = wanted;
        if state.on {
            shows(wanted + 1);
        }
    }
    if on == state.on {
        return;
    }
    let code = unsafe { (runtime.frames.enable)(handle, u32::from(on)) };
    if failed(code) {
        fails(state, &named("it could not be switched", code));
        return;
    }
    state.on = on;
    shows(if on { state.generated + 1 } else { 1 });
}

fn gives_up(failures: u32) -> bool {
    failures >= FAILURES_TO_GIVE_UP
}

fn fails(state: &mut State, why: &str) {
    FAILED.fetch_add(1, Relaxed);
    state.failures += 1;
    if state.failures == 1 {
        tracing::warn!("XeSS frame generation: {why}");
    }
    if gives_up(state.failures) {
        crate::dlssfg::give_up_xess(why);
    }
}

pub(crate) fn after_present(covered: bool) {
    let handle = CONTEXT.load(Acquire);
    let Some(runtime) = loaded().filter(|_| live() && handle != 0) else { return };
    let mut state = lock(&STATE);
    let Some(state) = state.as_mut() else { return };
    if let Some(called) = state.called.take() {
        let took = called.elapsed().as_micros() as u64;
        PRESENT_US.fetch_add(took, Relaxed);
        LONGEST_US.fetch_max(took, Relaxed);
    }
    if state.said.get_or_insert_with(Instant::now).elapsed().as_secs() >= LINE_EVERY_S {
        state.said = Some(Instant::now());
        line();
    }
    if !state.on {
        return;
    }
    let mut status = abi::PresentStatus::default();
    let code = unsafe { (runtime.frames.status)(handle as abi::Handle, &mut status) };
    let result = if failed(code) { code } else { status.result };
    if failed(result) {
        SHOWN_EACH.store(1, Relaxed);
        if covered || minimised() {
            return;
        }
        fails(state, &named("a frame was not generated", result));
        return;
    }
    state.failures = 0;
    SHOWN_EACH.store(status.shown.max(1), Relaxed);
    SHOWN.fetch_add(u64::from(status.shown), Relaxed);
}

fn minimised() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    unsafe { IsIconic(HWND(WINDOW.load(Relaxed) as *mut c_void)) }.as_bool()
}

pub(crate) fn shown_per_frame() -> u32 {
    if live() { SHOWN_EACH.load(Relaxed) } else { 1 }
}

pub(crate) fn status() -> String {
    let shown = shown_per_frame();
    if shown > 1 {
        leila_core::i18n::format("status.fg_xess_active", &[&(shown - 1), &shown])
    } else if live() {
        leila_core::i18n::text("status.fg_xess_ready").to_owned()
    } else {
        leila_core::i18n::format("status.fg_next_present", &[&"XeSS"])
    }
}

fn line() {
    let presents = PRESENTS.swap(0, Relaxed);
    if presents == 0 {
        return;
    }
    tracing::info!(
        "XeSS frame generation: {presents} presents, {} with inputs, {} frames shown, {} failures; \
         a present took {:.2} ms on average, the longest {:.2} ms",
        TAGGED.swap(0, Relaxed),
        SHOWN.swap(0, Relaxed),
        FAILED.swap(0, Relaxed),
        PRESENT_US.swap(0, Relaxed) as f64 / 1e3 / presents as f64,
        LONGEST_US.swap(0, Relaxed) as f64 / 1e3,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_stays_out_on_wine_and_beside_streamline() {
        assert_eq!(excluded(false, false), None);
        assert!(excluded(true, false).is_some_and(|why| why.contains("Windows")));
        assert!(excluded(false, true).is_some_and(|why| why.contains("NVIDIA")));
    }

    #[test]
    fn the_swap_chain_stays_for_off_and_other_counts_and_goes_for_another_generator() {
        let (inverted, jittered) = (abi::INVERTED_DEPTH, abi::INVERTED_DEPTH | abi::JITTERED_VECTORS);
        for wanted in [1, 2, 3] {
            assert!(!leaves(wanted, false, true, inverted, inverted), "{wanted}");
            assert!(leaves(wanted, false, true, inverted, jittered), "{wanted}");
        }
        assert!(!leaves(0, false, true, inverted, inverted) && !leaves(0, false, true, inverted, jittered));
        assert!(leaves(0, true, true, inverted, inverted));
        assert!(leaves(0, false, false, inverted, inverted));
    }

    #[test]
    fn a_swap_chain_that_is_not_let_go_is_kept_after_a_few_presents() {
        assert!((1..CLOSE_TRIES).all(|tries| refused(tries, true) == Refused::TryAgain));
        assert_eq!(refused(CLOSE_TRIES, true), Refused::KeepIt);
        assert_eq!(refused(CLOSE_TRIES + 50, true), Refused::KeepIt);
        assert!([1, CLOSE_TRIES].into_iter().all(|tries| refused(tries, false) == Refused::LeaveIt));
        assert!(CLOSE_TRIES <= 10);
    }

    #[test]
    fn frames_that_never_come_are_counted_but_menus_and_loading_are_not() {
        let mut idle = 0;
        for _ in 0..IDLE_TO_GIVE_UP {
            idle = idles(idle, 1, false, Some(Missing::OneSize));
        }
        assert_eq!(idle, IDLE_TO_GIVE_UP);
        assert_eq!(idles(7, 1, false, Some(Missing::Number)), 8);
        assert_eq!(idles(7, 1, false, None), 7);
        assert_eq!(idles(7, 1, false, Some(Missing::Camera)), 7);
        assert_eq!(idles(7, 1, true, None), 0);
        assert_eq!(idles(7, 0, false, Some(Missing::Number)), 0);
        assert_eq!(idles(7, 1, false, Some(Missing::Unusable)), 8);
    }

    #[test]
    fn a_frame_that_is_given_but_cannot_be_used_has_a_reason() {
        assert_eq!(not_given(false, false, false), None);
        assert_eq!(not_given(false, true, false), None);
        assert_eq!(not_given(true, false, false), Some(Missing::Number));
        assert_eq!(not_given(true, true, false), Some(Missing::Unusable));
        assert_eq!(not_given(true, true, true), None);
    }

    #[test]
    fn a_card_with_one_added_frame_is_not_told_its_number_again() {
        assert_eq!((told_at_first(1), told_at_first(3)), (1, 0));
    }

    #[test]
    fn an_old_microsoft_runtime_is_refused_before_the_files_open() {
        assert!(too_old([14, 29, 30133, 0]) && too_old([14, 39, 33519, 0]) && too_old([12, 0, 0, 0]));
        assert!(!too_old([14, 40, 33810, 0]) && !too_old([14, 51, 1, 0]) && !too_old([15, 0, 0, 0]));
        assert!(needs_runtime(Some(126)) && needs_runtime(Some(127)) && !needs_runtime(Some(5)) && !needs_runtime(None));
    }

    #[test]
    fn this_pcs_microsoft_runtime_can_be_read() {
        if let Some(version) = microsoft_runtime() {
            assert_eq!(version[0], 14, "{version:?}");
        }
    }

    #[test]
    fn the_input_flags_follow_the_title() {
        assert_eq!(input_flags(false, false), 0);
        assert_eq!(input_flags(true, false), 1);
        assert_eq!(input_flags(false, true), 16);
        assert_eq!(input_flags(true, true), 17);
    }

    #[test]
    fn only_a_float_picture_does_not_fit() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM};
        assert!(fits(DXGI_FORMAT_R8G8B8A8_UNORM) && fits(DXGI_FORMAT_R10G10B10A2_UNORM));
        assert!(!fits(DXGI_FORMAT_R16G16B16A16_FLOAT));
    }

    #[test]
    fn sleeps_are_numbered_without_a_gap_whatever_presents_came_between() {
        let last = AtomicU32::new(0);
        let slept = Slept([const { AtomicU64::new(0) }; 16]);
        assert_eq!((slept.id(0), slept.id(5)), (None, None));
        for (at, frame) in [5_u64, 6, 11, 40, 41, (1 << 32) + 7].into_iter().enumerate() {
            let id = next_id(&last);
            assert_eq!(id as usize, at + 1);
            slept.note(frame, id);
            assert_eq!(slept.id(frame), Some(id));
            assert_eq!(slept.id(frame + 1), None, "a present of its own has no number of XeLL's");
        }
        assert_eq!((slept.id(5), slept.id(11)), (Some(1), Some(3)), "frames still under way keep theirs");
        for frame in 100..116 {
            slept.note(frame, next_id(&last));
        }
        assert_eq!((slept.id(5), slept.id(100), slept.id(115)), (None, Some(7), Some(22)));
    }

    #[test]
    fn warnings_are_no_failures() {
        assert!(!failed(0) && !failed(3) && failed(-1) && failed(-1000));
        assert_eq!(checked("x", 2), Ok(()));
        assert_eq!(checked("refused", -2), Err("refused: -2, unsupported driver".to_owned()));
        assert!((0..FAILURES_TO_GIVE_UP).all(|n| !gives_up(n)) && gives_up(FAILURES_TO_GIVE_UP));
    }

    #[test]
    fn every_result_of_the_header_has_a_name() {
        for code in [0, 2, 3, 4, 5, 6, -1000].into_iter().chain(-21..=-1) {
            assert_ne!(abi::result_name(code), "unnamed result", "{code}");
        }
        assert_eq!(abi::result_name(7), "unnamed result");
    }

    #[test]
    fn a_missing_microsoft_runtime_is_named() {
        let missing = not_opened(FRAMES_FILE, &std::io::Error::from_raw_os_error(126));
        assert!(missing.starts_with(FRAMES_FILE) && missing.contains("Visual C++"), "{missing}");
        assert!(!not_opened(FRAMES_FILE, &std::io::Error::from_raw_os_error(5)).contains("Visual C++"));
    }

    #[test]
    fn a_frame_time_is_kept_in_bounds() {
        assert_eq!(milliseconds(None), 0.0);
        assert!((milliseconds(Some(Duration::from_millis(40))) - 40.0).abs() < 1e-3);
        assert_eq!(milliseconds(Some(Duration::from_secs(9))), 1000.0);
    }

    #[test]
    fn the_picture_is_named_only_where_there_are_bars() {
        assert!(picture(None).is_none());
        let bars = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 72.0, Width: 2560.0, Height: 1296.0, MinDepth: 0.0, MaxDepth: 1.0 };
        let part = picture(Some(bars)).unwrap();
        assert_eq!((part.kind, part.base, part.size), (abi::BACK_BUFFER, [0, 72], [2560, 1296]));
        assert!(part.resource.is_null());
    }
}
