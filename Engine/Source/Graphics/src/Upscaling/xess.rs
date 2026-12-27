use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::object::This;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

#[repr(C)]
struct InitParams {
    output: [u32; 2],
    quality: i32,
    flags: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
}

#[repr(C)]
struct ExecuteParams {
    color: *mut c_void,
    velocity: *mut c_void,
    depth: *mut c_void,
    exposure_scale: *mut c_void,
    responsive_mask: *mut c_void,
    output: *mut c_void,
    jitter: [f32; 2],
    exposure: f32,
    reset_history: u32,
    input: [u32; 2],
    color_base: [u32; 2],
    velocity_base: [u32; 2],
    depth_base: [u32; 2],
    responsive_mask_base: [u32; 2],
    reserved0: [u32; 2],
    output_base: [u32; 2],
    descriptor_heap: *mut c_void,
    descriptor_heap_offset: u32,
}

const _: () = {
    assert!(std::mem::size_of::<InitParams>() == 64);
    assert!(std::mem::offset_of!(InitParams, temp_buffer_heap) == 24);
    assert!(std::mem::offset_of!(ExecuteParams, jitter) == 48);
    assert!(std::mem::offset_of!(ExecuteParams, input) == 64);
    assert!(std::mem::offset_of!(ExecuteParams, descriptor_heap) == 120);
    assert!(std::mem::size_of::<ExecuteParams>() == 136);
};

const SUCCESS: i32 = 0;

const HIGH_RES_MV: u32 = 1 << 0;
const INVERTED_DEPTH: u32 = 1 << 1;
const EXPOSURE_SCALE_TEXTURE: u32 = 1 << 2;
const LDR_INPUT_COLOR: u32 = 1 << 6;
const JITTERED_MV: u32 = 1 << 7;
const ENABLE_AUTOEXPOSURE: u32 = 1 << 8;

const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;

type GetVersion = unsafe extern "C" fn(*mut Version) -> i32;
type CreateContext = unsafe extern "C" fn(device: *mut c_void, context: *mut Handle) -> i32;
type BuildPipelines = unsafe extern "C" fn(Handle, library: *mut c_void, blocking: bool, flags: u32) -> i32;
type Init = unsafe extern "C" fn(Handle, *const InitParams) -> i32;
type Execute = unsafe extern "C" fn(Handle, list: *mut c_void, *const ExecuteParams) -> i32;
type DestroyContext = unsafe extern "C" fn(Handle) -> i32;
type SetPair = unsafe extern "C" fn(Handle, f32, f32) -> i32;
type SetOne = unsafe extern "C" fn(Handle, f32) -> i32;
type LogCallback = unsafe extern "C" fn(message: *const std::ffi::c_char, level: i32);
type SetLogging = unsafe extern "C" fn(Handle, level: i32, Option<LogCallback>) -> i32;

struct Api {
    create: CreateContext,
    build: BuildPipelines,
    init: Init,
    execute: Execute,
    destroy: DestroyContext,
    velocity_scale: SetPair,
    exposure_multiplier: SetOne,
    logging: SetLogging,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Api> = OnceLock::new();

static VERSION: OnceLock<String> = OnceLock::new();

pub fn version() -> Option<String> {
    if ready() { VERSION.get().cloned() } else { None }
}

static CREATED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

const LIBRARY: &str = "libxess.dll";

fn library_path() -> Result<String, String> {
    file_in_folder(LIBRARY)
}

pub(crate) fn file_in_folder(name: &str) -> Result<String, String> {
    if let Some(folder) = std::env::var("LEILA_XESS_PATH").ok().filter(|p| !p.trim().is_empty()) {
        let file = Path::new(folder.trim()).join(name);
        return if file.is_file() {
            Ok(file.display().to_string())
        } else {
            Err(format!("no {name} in LEILA_XESS_PATH ({})", file.display()))
        };
    }
    let program = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    [program.as_ref().map(|p| p.join("xess")), program]
        .into_iter()
        .flatten()
        .map(|folder| folder.join(name))
        .find(|file| file.is_file())
        .map(|file| file.display().to_string())
        .ok_or_else(|| format!("no {name} in xess\\ beside leila.exe or beside leila.exe, and LEILA_XESS_PATH unset"))
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn export(module: isize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("{LIBRARY} has no {}", name.to_string_lossy())),
    }
}

pub(crate) fn verify_wanted() -> bool {
    !std::env::var("LEILA_XESS_VERIFY").is_ok_and(|v| v.trim() == "0")
}

pub(crate) fn verify_signature(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide(&path.display().to_string());
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    if code == 0 {
        Ok(())
    } else {
        Err(format!(
            "{} is not validly signed ({:#x}; LEILA_XESS_VERIFY=0 skips the check)",
            path.display(),
            code as u32
        ))
    }
}

pub fn prepare() -> Result<String, String> {
    static ANSWER: OnceLock<Result<String, String>> = OnceLock::new();
    if ANSWER.get().is_none() && crate::host::host().is_none() {
        return Err("no host D3D12 device yet".to_owned());
    }
    ANSWER.get_or_init(load).clone()
}

pub fn ready() -> bool {
    prepare().is_ok()
}

pub fn loaded() -> bool {
    API.get().is_some()
}

fn load() -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LoadLibraryExW,
    };
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let path = library_path()?;
    let path = std::path::absolute(Path::new(&path)).map_err(|e| e.to_string())?.display().to_string();
    if verify_wanted() {
        verify_signature(Path::new(&path))?;
    } else {
        tracing::warn!("XeSS: {LIBRARY}'s signature is not checked (LEILA_XESS_VERIFY=0)");
    }
    let w = wide(&path);
    let module = unsafe {
        LoadLibraryExW(
            w.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    };
    if module.is_null() {
        return Err(format!("{LIBRARY} at {path} did not load"));
    }
    let module = module as isize;
    let get_version = export(module, c"xessGetVersion")?;
    let api = unsafe {
        Api {
            create: std::mem::transmute::<usize, CreateContext>(export(module, c"xessD3D12CreateContext")?),
            build: std::mem::transmute::<usize, BuildPipelines>(export(module, c"xessD3D12BuildPipelines")?),
            init: std::mem::transmute::<usize, Init>(export(module, c"xessD3D12Init")?),
            execute: std::mem::transmute::<usize, Execute>(export(module, c"xessD3D12Execute")?),
            destroy: std::mem::transmute::<usize, DestroyContext>(export(module, c"xessDestroyContext")?),
            velocity_scale: std::mem::transmute::<usize, SetPair>(export(module, c"xessSetVelocityScale")?),
            exposure_multiplier: std::mem::transmute::<usize, SetOne>(export(module, c"xessSetExposureMultiplier")?),
            logging: std::mem::transmute::<usize, SetLogging>(export(module, c"xessSetLoggingCallback")?),
        }
    };
    let mut version = Version::default();
    let result = unsafe { std::mem::transmute::<usize, GetVersion>(get_version)(&mut version) };
    let version = if result == SUCCESS {
        format!("{}.{}.{}", version.major, version.minor, version.patch)
    } else {
        "?".to_owned()
    };
    let mut probe: Handle = std::ptr::null_mut();
    let result = unsafe { (api.create)(host.device.as_raw(), &mut probe) };
    if result < SUCCESS || probe.is_null() {
        return Err(format!("XeSS {version} at {path} takes no context on this card ({})", result_name(result)));
    }
    unsafe { (api.destroy)(probe) };
    let _ = API.set(api);
    let _ = VERSION.set(version.clone());
    Ok(format!("XeSS {version} at {path}"))
}

fn result_name(result: i32) -> String {
    let name = match result {
        1 => "warning: nonexisting folder",
        2 => "warning: old driver",
        0 => "success",
        -1 => "unsupported device",
        -2 => "unsupported driver",
        -3 => "uninitialized",
        -4 => "invalid argument",
        -5 => "device out of memory",
        -6 => "device error",
        -7 => "not implemented",
        -8 => "invalid context",
        -9 => "operation in progress",
        -10 => "unsupported",
        -11 => "cannot load library",
        -12 => "wrong call order",
        _ => "unknown",
    };
    format!("{result}, {name}")
}

unsafe extern "C" fn log(message: *const std::ffi::c_char, level: i32) {
    if message.is_null() {
        return;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::error!("XeSS: {text}");
    } else {
        tracing::warn!("XeSS: {text}");
    }
}

fn preset(ratio: f32) -> (i32, &'static str) {
    match ratio {
        r if r <= 1.01 => (106, "native anti-aliasing"),
        r if r <= 1.51 => (104, "ultra quality"),
        r if r <= 1.71 => (103, "quality"),
        r if r <= 2.01 => (102, "balanced"),
        r if r <= 2.31 => (101, "performance"),
        _ => (100, "ultra performance"),
    }
}

struct Runtime {
    handle: Handle,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    initialised: Option<u32>,
    velocity_scale: [f32; 2],
    exposure_multiplier: f32,
    evaluated: bool,
}

unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        if let Some(api) = API.get() {
            unsafe { (api.destroy)(self.handle) };
            DESTROYED.fetch_add(1, Relaxed);
        }
    }
}

pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
    flags: u32,
    max_render: [u32; 2],
    output: [u32; 2],
    quality: i32,
}

fn init_flags(ffx_flags: u32, exposure_texture: bool) -> u32 {
    let mut flags = 0;
    if ffx_flags & FFX_HDR == 0 {
        flags |= LDR_INPUT_COLOR;
    }
    if ffx_flags & FFX_DISPLAY_RESOLUTION_MV != 0 {
        flags |= HIGH_RES_MV;
    }
    if ffx_flags & FFX_MV_JITTERED != 0 {
        flags |= JITTERED_MV;
    }
    if ffx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= INVERTED_DEPTH;
    }
    if exposure_texture && ffx_flags & FFX_AUTO_EXPOSURE == 0 {
        flags |= EXPOSURE_SCALE_TEXTURE;
    } else {
        flags |= ENABLE_AUTOEXPOSURE;
    }
    flags
}

pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    let read = |offset: usize| -> u32 {
        unsafe { desc.add(offset).cast::<u32>().read_unaligned() }
    };
    let flags = read(0x10);
    let max_render = [read(0x14), read(0x18)];
    let output = [read(0x1C), read(0x20)];
    let ratio = (output[0] as f32 / max_render[0].max(1) as f32).max(output[1] as f32 / max_render[1].max(1) as f32);
    let (quality, quality_name) = preset(ratio);
    let mut ctx = Context { runtime: None, flags, max_render, output, quality };
    let refused = |why: String| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!("XeSS: the title's upscaler context was not made: {why}; its dispatches record nothing");
    };
    let (Some(api), Some(host)) = (API.get(), crate::host::host()) else {
        refused("no XeSS runtime or host device".to_owned());
        return (ctx, FFX_ERROR);
    };
    let mut handle: Handle = std::ptr::null_mut();
    let result = unsafe { (api.create)(host.device.as_raw(), &mut handle) };
    if result < SUCCESS || handle.is_null() {
        refused(format!("the runtime refused it ({})", result_name(result)));
        return (ctx, FFX_ERROR);
    }
    unsafe { (api.logging)(handle, 2, Some(log)) };
    let runtime = Arc::new(Runtime { handle, state: Mutex::new(State::default()) });
    CREATED.fetch_add(1, Relaxed);
    let predicted = init_flags(flags, flags & FFX_AUTO_EXPOSURE == 0);
    let started = std::time::Instant::now();
    let built = unsafe { (api.build)(handle, std::ptr::null_mut(), true, predicted) };
    tracing::info!(
        flags = format_args!("{flags:#x}"),
        max_render = format_args!("{}x{}", max_render[0], max_render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        preset = quality_name,
        pipelines = %result_name(built),
        build_ms = started.elapsed().as_millis() as u64,
        "XeSS: the title's upscaler context made"
    );
    ctx.runtime = Some(runtime);
    (ctx, FFX_OK)
}

fn once_failed(what: &str, result: i32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = %result_name(result),
            "XeSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

pub(crate) struct Dispatch {
    pub color: This,
    pub depth: This,
    pub vectors: This,
    pub exposure: This,
    pub output: This,
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub pre_exposure: f32,
    pub reset: bool,
}

fn negate_jitter() -> bool {
    static NEGATE: OnceLock<bool> = OnceLock::new();
    *NEGATE.get_or_init(|| std::env::var("LEILA_XESS_JITTER").is_ok_and(|v| v.trim().eq_ignore_ascii_case("negate")))
}

fn safe_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

fn safe_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

pub(crate) fn dispatch(
    ctx: &Context,
    list: &crate::host::HostList,
    state: &mut crate::draw::State,
    d: &Dispatch,
) -> Result<(), ()> {
    let _zone = leila_tracy::zone!("upscaler: XeSS execute");
    let (Some(api), Some(runtime)) = (API.get(), ctx.runtime.as_ref()) else {
        SKIPPED.fetch_add(1, Relaxed);
        return Err(());
    };
    if d.upscale != ctx.output || d.render[0] > ctx.max_render[0] || d.render[1] > ctx.max_render[1] {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                render = format_args!("{}x{}", d.render[0], d.render[1]),
                upscale = format_args!("{}x{}", d.upscale[0], d.upscale[1]),
                made_for = format_args!(
                    "{}x{} to {}x{}",
                    ctx.max_render[0], ctx.max_render[1], ctx.output[0], ctx.output[1]
                ),
                "XeSS: a dispatch asks sizes the context was not made for; nothing recorded (said once; counted)"
            );
        }
        return Err(());
    }
    let found = (
        crate::dlss::input_resource(list, d.color),
        crate::dlss::input_resource(list, d.depth),
        crate::dlss::input_resource(list, d.vectors),
        crate::dlss::output_resource(list, d.output),
    );
    let (Some(color), Some(depth), Some(vectors), Some(output)) = found else {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                colour = found.0.is_some(),
                depth = found.1.is_some(),
                motion_vectors = found.2.is_some(),
                output = found.3.is_some(),
                "XeSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                 output keeps what it had (said once; counted)"
            );
        }
        return Err(());
    };
    let exposure = crate::dlss::input_resource(list, d.exposure);
    let mut s = runtime.state.lock().unwrap_or_else(|e| e.into_inner());
    let flags = match s.initialised {
        Some(flags) => flags,
        None => {
            let flags = init_flags(ctx.flags, exposure.is_some());
            let params = InitParams {
                output: ctx.output,
                quality: ctx.quality,
                flags,
                creation_node_mask: 1,
                visible_node_mask: 1,
                temp_buffer_heap: std::ptr::null_mut(),
                buffer_heap_offset: 0,
                temp_texture_heap: std::ptr::null_mut(),
                texture_heap_offset: 0,
                pipeline_library: std::ptr::null_mut(),
            };
            let memory = |when| {
                if let Some(host) = crate::host::host() {
                    host.log_video_memory(when);
                }
            };
            memory("right before the XeSS context is initialised");
            let result = unsafe { (api.init)(runtime.handle, &params) };
            memory("right after the XeSS context is initialised");
            if result < SUCCESS {
                once_failed("initialising", result);
                return Err(());
            }
            tracing::info!(
                init_flags = format_args!("{flags:#x}"),
                exposure_texture = flags & EXPOSURE_SCALE_TEXTURE != 0,
                auto_exposure = flags & ENABLE_AUTOEXPOSURE != 0,
                result = %result_name(result),
                "XeSS: context initialised"
            );
            s.initialised = Some(flags);
            flags
        }
    };
    let scale = safe_scale(d.vectors_scale);
    if s.velocity_scale != scale {
        unsafe { (api.velocity_scale)(runtime.handle, scale[0], scale[1]) };
        s.velocity_scale = scale;
    }
    let multiplier =
        if d.pre_exposure.is_finite() && d.pre_exposure > 0.0 { 1.0 / d.pre_exposure } else { 1.0 };
    if s.exposure_multiplier != multiplier {
        unsafe { (api.exposure_multiplier)(runtime.handle, multiplier) };
        s.exposure_multiplier = multiplier;
    }
    let jitter = if negate_jitter() { [-d.jitter[0], -d.jitter[1]] } else { d.jitter };
    let jitter = safe_jitter(jitter);
    let exposure_texture = if flags & EXPOSURE_SCALE_TEXTURE != 0 {
        match exposure {
            Some(e) => e.as_raw(),
            None => {
                SKIPPED.fetch_add(1, Relaxed);
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        "XeSS: a dispatch without the exposure texture the context was initialised for recorded \
                         nothing (said once; counted)"
                    );
                }
                return Err(());
            }
        }
    } else {
        std::ptr::null_mut()
    };
    let params = ExecuteParams {
        color: color.as_raw(),
        velocity: vectors.as_raw(),
        depth: depth.as_raw(),
        exposure_scale: exposure_texture,
        responsive_mask: std::ptr::null_mut(),
        output: output.as_raw(),
        jitter,
        exposure: 1.0,
        reset_history: u32::from(d.reset || !s.evaluated),
        input: d.render,
        color_base: [0, 0],
        velocity_base: [0, 0],
        depth_base: [0, 0],
        responsive_mask_base: [0, 0],
        reserved0: [0, 0],
        output_base: [0, 0],
        descriptor_heap: std::ptr::null_mut(),
        descriptor_heap_offset: 0,
    };
    crate::cardzones::own(list, "layer: upscaler (XeSS)");
    let result = unsafe { (api.execute)(runtime.handle, list.list.as_raw(), &params) };
    drop(s);
    state.after_foreign(list);
    list.hold(Box::new(runtime.clone()));
    if result < SUCCESS {
        once_failed("executing", result);
        return Err(());
    }
    runtime.state.lock().unwrap_or_else(|e| e.into_inner()).evaluated = true;
    EVALUATED.fetch_add(1, Relaxed);
    Ok(())
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "XeSS {:.2} executed, {:.2} failed, {:.2} with nothing recorded; since the start {} contexts made, {} \
         destroyed, {} refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_hold_the_title_ratios() {
        assert_eq!(preset(1.0).0, 106);
        assert_eq!(preset(1.5).0, 104);
        assert_eq!(preset(1.0 / 0.58).0, 102);
        assert_eq!(preset(2.0).0, 102);
        assert_eq!(preset(3.0).0, 100);
    }

    #[test]
    fn flags_follow_the_title() {
        assert_eq!(init_flags(0x29, false), INVERTED_DEPTH | ENABLE_AUTOEXPOSURE);
        assert_eq!(init_flags(0x29, true), INVERTED_DEPTH | ENABLE_AUTOEXPOSURE);
        assert_eq!(init_flags(FFX_DEPTH_INVERTED, true), LDR_INPUT_COLOR | INVERTED_DEPTH | EXPOSURE_SCALE_TEXTURE);
    }

    #[test]
    fn scalars_handed_to_the_runtime_are_finite_and_nonzero() {
        assert_eq!(safe_scale([1.0, 2.0]), [1.0, 2.0]);
        assert_eq!(safe_scale([-1.0, -0.5]), [-1.0, -0.5]);
        assert_eq!(safe_scale([0.0, -0.0]), [1.0, 1.0]);
        assert_eq!(safe_scale([f32::NAN, f32::INFINITY]), [1.0, 1.0]);
        assert_eq!(safe_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(safe_jitter([f32::NAN, f32::NEG_INFINITY]), [0.0, 0.0]);
        assert_eq!(safe_jitter([f32::INFINITY, 0.125]), [0.0, 0.125]);
    }
}
