use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::descriptor::View;
use crate::ffx::{self, Header};
use crate::host::{HostList, transition};
use crate::object::This;
use crate::reflection::{self, HIT_DWORD, Pass};

const SOURCE: &str = include_str!("ray_regen.hlsl");

pub(crate) const RADIANCE_DWORD: u32 = 64;
pub(crate) const CAMERA_BYTES: usize = 480;

const GBUFFER_PASS: [u32; 6] = [29, 28, 28, 28, 34, 28];
const NORMALS_SLOT: usize = 1;
const SPECULAR_SLOT: usize = 2;
const FRESH: u64 = 2;

const EFFECT_DENOISER: u64 = 0x0005_0000;
const CREATE_DENOISER: u64 = 0x0005_0001;
const CONFIGURE_KEY_VALUE: u64 = 0x0005_0021;
const DISPATCH_DENOISER: u64 = 0x0005_0041;
const DISPATCH_INDIRECT_SPECULAR: u64 = 0x0005_0048;
const DENOISER_VERSION: u32 = (1 << 22) | (2 << 12) | 1;
const SIGNAL_INDIRECT_SPECULAR: u32 = 1 << 5;
const DISPATCH_RESET: u32 = 1 << 0;
const KEY_STABILITY_BIAS: u64 = 2;
const KEY_RADIANCE_CLIP_STD_K: u64 = 4;
const DLL: &str = "amd_fidelityfx_denoiser_dx12.dll";
const LOADER: &str = "amd_fidelityfx_loader_dx12.dll";

const GIVE_UP_AFTER: u64 = 30;

#[repr(C)]
struct CreateDenoiser {
    header: Header,
    version: u32,
    max_render: [u32; 2],
    signals: u32,
    checkerboard: u32,
    flags: u32,
}

#[repr(C)]
struct KeyValue {
    header: Header,
    key: u64,
    count: u64,
    data: *const c_void,
}

#[repr(C)]
struct DispatchDenoiser {
    header: Header,
    command_list: *mut c_void,
    linear_depth: ffx::Resource,
    motion_vectors: ffx::Resource,
    normals: ffx::Resource,
    specular_albedo: ffx::Resource,
    diffuse_albedo: ffx::Resource,
    motion_vector_scale: [f32; 3],
    jitter: [f32; 2],
    camera_delta: [f32; 3],
    view: [[f32; 4]; 4],
    projection: [[f32; 4]; 4],
    depth_bounds: [f32; 2],
    render: [u32; 2],
    frame_index: u32,
    flags: u32,
}

#[repr(C)]
struct DispatchIndirectSpecular {
    header: Header,
    input: ffx::Resource,
    output: ffx::Resource,
    checkerboard_origin: u32,
}

const _: () = {
    assert!(size_of::<CreateDenoiser>() == 40);
    assert!(size_of::<KeyValue>() == 40);
    assert!(std::mem::offset_of!(DispatchDenoiser, linear_depth) == 24);
    assert!(std::mem::offset_of!(DispatchDenoiser, motion_vector_scale) == 264);
    assert!(std::mem::offset_of!(DispatchDenoiser, view) == 296);
    assert!(std::mem::offset_of!(DispatchDenoiser, projection) == 360);
    assert!(std::mem::offset_of!(DispatchDenoiser, depth_bounds) == 424);
    assert!(std::mem::offset_of!(DispatchDenoiser, frame_index) == 440);
    assert!(size_of::<DispatchDenoiser>() == 448);
    assert!(std::mem::offset_of!(DispatchIndirectSpecular, checkerboard_origin) == 112);
    assert!(size_of::<DispatchIndirectSpecular>() == 120);
};

static ASKED: AtomicBool = AtomicBool::new(false);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static DENOISED: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);
static REFUSED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static LAST_RUN: AtomicU64 = AtomicU64::new(0);
static LAST_WHY: Mutex<String> = Mutex::new(String::new());

pub fn ask(on: bool) {
    ASKED.store(on, Relaxed);
    if !on {
        *CONTEXT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let_go();
    }
}

pub(crate) fn active() -> bool {
    crate::queues::private_use(ASKED.load(Relaxed) && !GIVEN_UP.load(Relaxed) && prepare().is_ok())
}

pub fn shown() -> bool {
    crate::host::host().is_some_and(|h| h.is_amd())
}

pub fn prepare() -> Result<&'static str, &'static str> {
    static ANSWER: OnceLock<Result<String, String>> = OnceLock::new();
    if let Some(answer) = ANSWER.get() {
        return answer.as_deref().map_err(String::as_str);
    }
    let Some(host) = crate::host::host() else { return Err("the host device is not made yet") };
    let answer = ANSWER.get_or_init(|| {
        let answer = if host.is_amd() { load() } else { Err("AMD Radeon RX 9000 (RDNA 4) only".to_owned()) };
        match &answer {
            Ok(line) => tracing::info!("FSR Ray Regeneration: available ({line}); LEILA_FSR_RAY_REGEN=1 or F1 fsr_ray_regeneration"),
            Err(why) => tracing::info!("FSR Ray Regeneration: unavailable: {why}"),
        }
        answer
    });
    answer.as_deref().map_err(String::as_str)
}

pub fn startup() -> Option<String> {
    if !shown() {
        return None;
    }
    Some(match prepare() {
        Ok(line) => format!("FSR Ray Regeneration available ({line}), {}", if ASKED.load(Relaxed) { "on" } else { "off" }),
        Err(why) => format!("FSR Ray Regeneration not there: {why}"),
    })
}

fn load() -> Result<String, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    ffx::prepare(ffx::Library::Amd).map_err(|why| format!("AMD's FidelityFX runtime is not there ({why})"))?;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let loader = unsafe { GetModuleHandleW(wide(LOADER).as_ptr()) };
    if loader.is_null() {
        return Err(format!("{LOADER} is not loaded"));
    }
    let mut path = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(loader, path.as_mut_ptr(), path.len() as u32) } as usize;
    let loader_path = std::path::PathBuf::from(String::from_utf16_lossy(&path[..len.min(path.len())]));
    let dll = loader_path.parent().ok_or("the loader has no folder")?.join(DLL);
    if !dll.is_file() {
        return Err(format!("no {} (it comes with AMD's FidelityFX SDK 2.4.0 or newer, beside the loader)", dll.display()));
    }
    let w = wide(&dll.to_string_lossy());
    if unsafe { LoadLibraryExW(w.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) }.is_null() {
        return Err(format!("{} could not be loaded", dll.display()));
    }
    let versions: Vec<String> = ffx::versions(ffx::Library::Amd, EFFECT_DENOISER).into_iter().map(|v| v.1).collect();
    if versions.is_empty() {
        return Err(format!(
            "the FidelityFX runtime offers no denoiser on this card ({}; it needs an RX 9000, RDNA 4, a recent driver and the loader of SDK 2.4.0 or newer beside it)",
            dll.display()
        ));
    }
    Ok(format!("{}, denoiser versions {}", dll.display(), versions.join(", ")))
}

pub fn status() -> String {
    if !shown() {
        return "Unavailable: AMD Radeon RX 9000 (RDNA 4) only.".to_owned();
    }
    if let Err(why) = prepare() {
        return format!("Unavailable: {why}.");
    }
    if GIVEN_UP.load(Relaxed) {
        return "Stopped for this run: the denoiser refused (the log says why).".to_owned();
    }
    if !ASKED.load(Relaxed) {
        return "Off.".to_owned();
    }
    let (denoised, left) = (DENOISED.load(Relaxed), LEFT.load(Relaxed));
    let why = LAST_WHY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if denoised == 0 {
        if why.is_empty() { "On (no reflections yet).".to_owned() } else { format!("On, waiting: {why}.") }
    } else if left == 0 {
        format!("On: {denoised} frames denoised.")
    } else {
        format!("On: {denoised} frames denoised, {left} left to the title ({why}).")
    }
}

fn left(why: &str) {
    LEFT.fetch_add(1, Relaxed);
    let mut last = LAST_WHY.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            denoised = DENOISED.load(Relaxed),
            left = LEFT.load(Relaxed),
            "FSR Ray Regeneration: {why}; the title's reflections are left as they are"
        );
        why.clone_into(&mut last);
    }
}

fn motion_from(from: Result<(), &'static str>) {
    static LAST: Mutex<Option<Result<(), &'static str>>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != Some(from) {
        match from {
            Ok(()) => tracing::info!("FSR Ray Regeneration: motion vectors: the title's (as handed to the upscaler)"),
            Err(why) => tracing::info!("FSR Ray Regeneration: motion vectors: the camera's alone ({why})"),
        }
        *last = Some(from);
    }
}

fn tuning(var: &str, default: f32, range: std::ops::RangeInclusive<f32>) -> f32 {
    parse_tuning(std::env::var(var).ok().as_deref(), default, range).unwrap_or_else(|text| {
        tracing::warn!("FSR Ray Regeneration: {var}={text} is not a number in range, {default} used");
        default
    })
}

fn parse_tuning(text: Option<&str>, default: f32, range: std::ops::RangeInclusive<f32>) -> Result<f32, String> {
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        None => Ok(default),
        Some(t) => t.parse::<f32>().ok().filter(|v| v.is_finite() && range.contains(v)).ok_or_else(|| t.to_owned()),
    }
}

#[cfg(test)]
fn linear_depth(d: f32, p: &[[f32; 4]; 4]) -> f32 {
    (p[3][2] - d * p[3][3]) / (d * p[2][3] - p[2][2])
}

#[cfg(test)]
fn oct24(gba: [f32; 3]) -> [f32; 3] {
    let b = gba.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u32);
    let p = b[0] | (b[1] << 8) | (b[2] << 16);
    let e = [(p & 0xfff) as f32 / 2047.5 - 1.0, ((p >> 12) & 0xfff) as f32 / 2047.5 - 1.0];
    let mut n = [e[0], e[1], 1.0 - e[0].abs() - e[1].abs()];
    let t = (-n[2]).clamp(0.0, 1.0);
    n[0] -= if n[0] >= 0.0 { t } else { -t };
    n[1] -= if n[1] >= 0.0 { t } else { -t };
    normalized(n)
}

#[cfg(test)]
fn oct_encode(n: [f32; 3]) -> [f32; 2] {
    let s = n[0].abs() + n[1].abs() + n[2].abs();
    let (x, y) = (n[0] / s, n[1] / s);
    let k = [if x >= 0.0 { 1.0 } else { -1.0 }, if y >= 0.0 { 1.0 } else { -1.0 }];
    let e = if n[2] < 0.0 { [(1.0 - y.abs()) * k[0], (1.0 - x.abs()) * k[1]] } else { [x, y] };
    [e[0] * 0.5 + 0.5, e[1] * 0.5 + 0.5]
}

#[cfg(test)]
fn oct_decode(uv: [f32; 2]) -> [f32; 3] {
    let e = [uv[0] * 2.0 - 1.0, uv[1] * 2.0 - 1.0];
    let mut n = [e[0], e[1], 1.0 - e[0].abs() - e[1].abs()];
    let t = (-n[2]).clamp(0.0, 1.0);
    let sign = |v: f32| if v > 0.0 { 1.0 } else if v < 0.0 { -1.0 } else { 0.0 };
    n[0] -= sign(n[0]) * t;
    n[1] -= sign(n[1]) * t;
    normalized(n)
}

#[cfg(test)]
fn normalized(n: [f32; 3]) -> [f32; 3] {
    let l = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
    if l > 1e-12 { n.map(|c| c / l.sqrt()) } else { [0.0, 0.0, 1.0] }
}

#[cfg(test)]
fn env_brdf(f0: [f32; 3], alpha: f32, nov: f32) -> [f32; 3] {
    let nov = nov.abs().clamp(0.0, 1.0);
    let x = [1.0, nov, nov * nov, nov * nov * nov];
    let y = [1.0, alpha, alpha * alpha, alpha * alpha * alpha];
    let m2v = |m: [[f32; 2]; 2], v: [f32; 2]| [m[0][0] * v[0] + m[0][1] * v[1], m[1][0] * v[0] + m[1][1] * v[1]];
    let m3v = |m: [[f32; 3]; 3], v: [f32; 3]| {
        [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
    };
    let dot2 = |a: [f32; 2], b: [f32; 2]| a[0] * b[0] + a[1] * b[1];
    let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let m1 = [[0.99044, -1.28514], [1.29678, -0.755907]];
    let m2 = [[1.0, 2.92338, 59.4188], [20.3225, -27.0302, 222.592], [121.563, 626.13, 316.627]];
    let m3 = [[0.0365463, 3.32707], [9.0632, -9.04756]];
    let m4 = [[1.0, 3.59685, -1.36772], [9.04401, -16.3174, 9.22949], [5.56589, 19.7886, -20.2123]];
    let mut bias = dot2(m2v(m1, [x[0], x[1]]), [y[0], y[1]]) / dot3(m3v(m2, [x[0], x[1], x[3]]), [y[0], y[1], y[3]]);
    let scale = dot2(m2v(m3, [x[0], x[1]]), [y[0], y[1]]) / dot3(m3v(m4, [x[0], x[2], x[3]]), [y[0], y[1], y[3]]);
    bias *= (f0[1] * 50.0).clamp(0.0, 1.0);
    f0.map(|c| c * scale.max(0.0) + bias.max(0.0))
}

#[cfg(test)]
fn f0_of(stored: f32) -> f32 {
    let x2 = stored.clamp(0.0, 1.0).powi(2);
    x2 * (2.0 - x2)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Camera {
    pub(crate) to_view: [[f32; 4]; 4],
    pub(crate) to_world: [[f32; 4]; 4],
    pub(crate) projection: [[f32; 4]; 4],
}

impl Camera {
    pub(crate) fn position(&self) -> [f32; 3] {
        [self.to_world[3][0], self.to_world[3][1], self.to_world[3][2]]
    }
}

pub(crate) fn camera_of(words: &[u32]) -> Result<Camera, String> {
    if words.len() < 51 {
        return Err(format!("the camera's constants are {} words", words.len()));
    }
    let w = |i: usize| f32::from_bits(words[i]);
    let block = |at: usize| -> [[f32; 4]; 4] { std::array::from_fn(|r| std::array::from_fn(|c| w(at + r * 4 + c))) };
    let (rotation, projection, inverse) = (block(0), block(16), block(32));
    let dot = |a: &[f32; 4], b: &[f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let orthonormal = (0..3).all(|i| {
        (0..3).all(|j| (dot(&rotation[i], &rotation[j]) - if i == j { 1.0 } else { 0.0 }).abs() < 1e-3)
            && rotation[i][3] == 0.0
    });
    let unmoved = rotation[3] == [0.0, 0.0, 0.0, 1.0] && inverse[3] == [0.0, 0.0, 0.0, 1.0];
    let transposed = (0..3).all(|i| (0..3).all(|j| (rotation[i][j] - inverse[j][i]).abs() < 1e-4));
    if !(orthonormal && unmoved && transposed) {
        return Err("the camera's constants hold no rotation and its inverse".to_owned());
    }
    let position = [w(48), w(49), w(50)];
    if !position.iter().all(|p| p.is_finite()) {
        return Err("the camera's position is not finite".to_owned());
    }
    let mut to_view = rotation;
    for j in 0..3 {
        to_view[3][j] = -(position[0] * rotation[0][j] + position[1] * rotation[1][j] + position[2] * rotation[2][j]);
    }
    let mut to_world = inverse;
    to_world[3] = [position[0], position[1], position[2], 1.0];
    Ok(Camera { to_view, to_world, projection: perspective(projection)? })
}

pub(crate) fn perspective(p: [[f32; 4]; 4]) -> Result<[[f32; 4]; 4], String> {
    let unit = |v: f32| (v.abs() - 1.0).abs() < 1e-3;
    let mut p = if unit(p[2][3]) && p[3][3].abs() < 1e-6 {
        p
    } else if unit(p[3][2]) && p[3][3].abs() < 1e-6 {
        std::array::from_fn(|r| std::array::from_fn(|c| p[c][r]))
    } else {
        return Err("the camera's constants hold no perspective projection".to_owned());
    };
    let finite = p.iter().flatten().all(|v| v.is_finite());
    if !finite || p[0][0].abs() < 1e-6 || p[1][1].abs() < 1e-6 || (p[2][2] == 0.0 && p[3][2] == 0.0) {
        return Err("the camera's projection is degenerate".to_owned());
    }
    p[2][0] = 0.0;
    p[2][1] = 0.0;
    Ok(p)
}

#[cfg(test)]
fn camera_motion(now: &Camera, before: &Camera, uv: [f32; 2], z: f32) -> [f32; 3] {
    let p = &now.projection;
    let ndc = [uv[0] * 2.0 - 1.0, 1.0 - uv[1] * 2.0];
    let w = z * p[2][3] + p[3][3];
    let v = [ndc[0] * w / p[0][0], ndc[1] * w / p[1][1], z];
    let world: [f32; 3] = std::array::from_fn(|j| v[0] * now.to_world[0][j] + v[1] * now.to_world[1][j] + v[2] * now.to_world[2][j] + now.to_world[3][j]);
    let m = &before.to_view;
    let pv: [f32; 3] = std::array::from_fn(|j| world[0] * m[0][j] + world[1] * m[1][j] + world[2] * m[2][j] + m[3][j]);
    let q = &before.projection;
    let pw = pv[2] * q[2][3] + q[3][3];
    let puv = [pv[0] * q[0][0] / pw * 0.5 + 0.5, 0.5 - pv[1] * q[1][1] / pw * 0.5];
    [puv[0] - uv[0], puv[1] - uv[1], pv[2] - z]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    two_d: bool,
    pub(crate) width: u64,
    pub(crate) height: u32,
    layers: u16,
    samples: u32,
    pub(crate) format: i32,
    unordered: bool,
}

impl Shape {
    pub(crate) fn of(texture: &ID3D12Resource) -> Shape {
        let d = unsafe { texture.GetDesc() };
        Shape {
            two_d: d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            width: d.Width,
            height: d.Height,
            layers: d.DepthOrArraySize,
            samples: d.SampleDesc.Count,
            format: d.Format.0,
            unordered: d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
        }
    }

    pub(crate) fn plain(&self, what: &str) -> Result<[u32; 2], String> {
        if !self.two_d || self.layers != 1 || self.samples != 1 {
            return Err(format!("the {what} is no single 2D texture"));
        }
        let width = u32::try_from(self.width).map_err(|_| format!("the {what} is too wide"))?;
        if width == 0 || self.height == 0 {
            return Err(format!("the {what} is empty"));
        }
        Ok([width, self.height])
    }
}

pub(crate) fn check_signal(hit: Shape, radiance: Shape) -> Result<[u32; 2], String> {
    let size = hit.plain("hit distance")?;
    if radiance.plain("radiance")? != size {
        return Err(format!(
            "the radiance is {}x{}, the hit distance {}x{}",
            radiance.width, radiance.height, size[0], size[1]
        ));
    }
    if !matches!(DXGI_FORMAT(hit.format), DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS) {
        return Err(format!("the hit distance is of format {}, expected RG16F", hit.format));
    }
    if !matches!(DXGI_FORMAT(radiance.format), DXGI_FORMAT_R11G11B10_FLOAT) {
        return Err(format!("the radiance is of format {}, not R11G11B10F", radiance.format));
    }
    if !radiance.unordered {
        return Err("the radiance takes no unordered access".to_owned());
    }
    Ok(size)
}

pub(crate) fn check_gbuffer(signal: [u32; 2], normals: Shape, specular: Shape, depth: Shape) -> Result<[u32; 2], String> {
    let size = normals.plain("G-buffer's normals")?;
    for (shape, what) in [(specular, "G-buffer's specular"), (depth, "depth")] {
        if shape.plain(what)? != size {
            return Err(format!("the {what} is {}x{}, the G-buffer {}x{}", shape.width, shape.height, size[0], size[1]));
        }
    }
    for (shape, what) in [(normals, "normals"), (specular, "specular")] {
        if !matches!(DXGI_FORMAT(shape.format), DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS) {
            return Err(format!("the G-buffer's {what} is of format {}, not RGBA8", shape.format));
        }
    }
    if depth_view(DXGI_FORMAT(depth.format)).is_none() {
        return Err(format!("the depth is of format {}, no depth format", depth.format));
    }
    let fits = |s: u32, f: u32| f >= s && f <= 2 * s + 1;
    if !fits(signal[0], size[0]) || !fits(signal[1], size[1]) {
        return Err(format!(
            "the signal is {}x{}, the G-buffer {}x{}: not half its size or more",
            signal[0], signal[1], size[0], size[1]
        ));
    }
    Ok(size)
}

pub(crate) fn depth_view(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => Some(DXGI_FORMAT_R16_UNORM),
        _ => None,
    }
}

pub(crate) type Held = (usize, Arc<crate::resource::HostTexture>);

#[derive(Clone)]
pub(crate) struct GBuffer {
    frame: u64,
    size: [u32; 2],
    pub(crate) targets: Vec<Held>,
    pub(crate) depth: Held,
}

impl GBuffer {
    pub(crate) fn normals(&self) -> &Held {
        &self.targets[NORMALS_SLOT]
    }

    pub(crate) fn specular(&self) -> &Held {
        &self.targets[SPECULAR_SLOT]
    }
}

static GBUFFERS: Mutex<Vec<GBuffer>> = Mutex::new(Vec::new());

fn gbuffer_pass(formats: &[u32]) -> bool {
    formats == GBUFFER_PASS
}

fn fresh(frame: u64, now: u64) -> bool {
    now.saturating_sub(frame) <= FRESH
}

pub(crate) fn targets_set(targets: &[crate::descriptor::RtvRecord], depth: Option<This>) {
    if targets.len() != GBUFFER_PASS.len() || !(active() || crate::smooth_reflections::active()) {
        return;
    }
    let Some(depth) = depth.and_then(|d| Some((d as usize, crate::resource::host_copy_made(d)?))) else { return };
    let mut copies: Vec<Held> = Vec::with_capacity(targets.len());
    let mut formats = [0u32; 6];
    for (k, record) in targets.iter().enumerate() {
        let Some(copy) = crate::resource::host_copy_made(record.resource) else { return };
        let own = unsafe { copy.texture.GetDesc() }.Format.0 as u32;
        formats[k] = record.desc().map(|d| d.Format.0 as u32).filter(|&f| f != 0).unwrap_or(own);
        copies.push((record.resource as usize, copy));
    }
    if !gbuffer_pass(&formats) {
        return;
    }
    let d = unsafe { copies[NORMALS_SLOT].1.texture.GetDesc() };
    let Ok(width) = u32::try_from(d.Width) else { return };
    let size = [width, d.Height];
    let now = crate::queue::presented() + 1;
    let noted = GBuffer { frame: now, size, targets: copies, depth };
    let mut all = GBUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let first = all.is_empty();
    all.retain(|g| fresh(g.frame, now));
    if first {
        tracing::info!(size = format_args!("{}x{}", size[0], size[1]), "reflections: the title's G-buffer pass found");
    }
    match all.iter_mut().find(|g| g.size == size) {
        Some(g) => *g = noted,
        None => {
            if all.len() >= 4
                && let Some(oldest) = all.iter().enumerate().min_by_key(|(_, g)| g.frame).map(|(i, _)| i)
            {
                all.swap_remove(oldest);
            }
            all.push(noted);
        }
    }
}

pub(crate) fn gbuffer_for(signal: [u32; 2], now: u64) -> Result<GBuffer, String> {
    let mut all = GBUFFERS.lock().unwrap_or_else(|e| e.into_inner());
    let had = !all.is_empty();
    all.retain(|g| fresh(g.frame, now));
    if !had {
        return Err("the title's G-buffer pass was not seen yet".to_owned());
    }
    let fits = |s: u32, f: u32| f >= s && f <= 2 * s + 1;
    all.iter()
        .filter(|g| fits(signal[0], g.size[0]) && fits(signal[1], g.size[1]))
        .max_by_key(|g| u64::from(g.size[0]) * u64::from(g.size[1]))
        .cloned()
        .ok_or_else(|| format!("no G-buffer pass of this frame fits the signal ({}x{})", signal[0], signal[1]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Vectors {
    this: usize,
    scale: [f32; 2],
    render: [u32; 2],
    at_output: bool,
    jitter: [f32; 2],
}

static VECTORS: Mutex<Option<Vectors>> = Mutex::new(None);

pub(crate) fn vectors_named() -> Option<Vectors> {
    *VECTORS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn let_go() {
    if !ASKED.load(Relaxed) && !crate::smooth_reflections::active() {
        GBUFFERS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *VECTORS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub(crate) fn upscaler_named(d: &crate::dlssfg::Dispatched) {
    if ASKED.load(Relaxed) || crate::smooth_reflections::active() {
        let v = Vectors {
            this: d.vectors as usize,
            scale: d.vectors_scale,
            render: d.render,
            at_output: d.vectors_at_output,
            jitter: d.jitter,
        };
        *VECTORS.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
    }
}

fn jitter_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_FSR_RAY_REGEN_JITTER").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        })
    })
}

fn signal_jitter(jitter: [f32; 2], render: [u32; 2], signal: [u32; 2]) -> [f32; 2] {
    let axis = |i: usize| {
        if render[i] == 0 || !jitter[i].is_finite() {
            0.0
        } else {
            jitter[i] * signal[i] as f32 / render[i] as f32
        }
    };
    [axis(0), axis(1)]
}

pub(crate) fn title_vectors(v: Option<Vectors>, targets: &[(usize, Shape)], full: [u32; 2]) -> Result<(usize, [f32; 2]), &'static str> {
    let v = v.ok_or("no upscaler of the layer's was handed the title's motion vectors")?;
    if v.at_output || v.render != full {
        return Err("the title's motion vectors are not at the G-buffer's size");
    }
    let slot = targets
        .iter()
        .position(|(this, _)| *this == v.this)
        .ok_or("the title's motion vectors are not written by its G-buffer pass")?;
    let shape = targets[slot].1;
    if shape.plain("motion vectors").ok() != Some(full) {
        return Err("the title's motion vectors are not at the G-buffer's size");
    }
    if !matches!(DXGI_FORMAT(shape.format), DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R32G32_FLOAT) {
        return Err("the title's motion vectors are of no float format with x and y");
    }
    let uv = [v.scale[0] / full[0] as f32, v.scale[1] / full[1] as f32];
    if !uv.iter().all(|s| s.is_finite() && *s != 0.0) {
        return Err("the title's motion vectors' scale is zero or not finite");
    }
    Ok((slot, uv))
}

const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;

pub(crate) fn readable_here(list: &HostList, copy: &Arc<crate::resource::HostTexture>, what: &str) -> Result<(), String> {
    match list.layout_stated_here(copy, 0) {
        Some(layout)
            if list.compute
                && !crate::barriers::compute_holds(layout)
                    .is_some_and(|holds| holds & crate::barriers::ACCESS_SHADER_RESOURCE != 0) =>
        {
            Err(format!("the {what} is in layout {layout}, not one a compute list's shaders read"))
        }
        Some(layout)
            if !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE)
                && layout != LAYOUT_DEPTH_STENCIL_READ =>
        {
            Err(format!("the {what} is in layout {layout}, not one shaders read"))
        }
        _ => Ok(()),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    size: [u32; 2],
    full: [u32; 2],
    proj: [f32; 4],
    projw: [f32; 2],
    flags: u32,
    pad: u32,
    to_world: [[f32; 4]; 4],
    before: [[f32; 4]; 4],
    before_proj: [f32; 4],
    vectors_scale: [f32; 2],
    pad2: [u32; 2],
}
const CONSTANTS: u32 = 52;
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);
const PREVIOUS_CAMERA: u32 = 1;
const TITLE_VECTORS: u32 = 2;

const SRVS: u32 = 8;
const SLOTS: u32 = 14;
const TABLES: u32 = 64;

const PREPARE: usize = 0;
const WRITE_BACK: usize = 1;

struct Shared {
    root: ID3D12RootSignature,
    pipelines: [ID3D12PipelineState; 2],
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: std::sync::atomic::AtomicU32,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges =
            [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, SLOTS - SRVS, SRVS)];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: SLOTS * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let pipeline = |pass: usize| -> Result<ID3D12PipelineState, String> {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .map_err(|e| format!("its pass {pass} did not compile ({e})"))?;
            unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))
        };
        let pipelines = [pipeline(PREPARE)?, pipeline(WRITE_BACK)?];
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                next: std::sync::atomic::AtomicU32::new(0),
            })
        }
    }
}

struct History {
    index: u32,
    frame: u64,
    camera: Option<Camera>,
}

struct Context {
    size: [u32; 2],
    context: Mutex<ffx::Context>,
    inputs: [ID3D12Resource; 5],
    output: ID3D12Resource,
    history: Mutex<History>,
}

unsafe impl Send for Context {}
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api(ffx::Library::Amd) else { return };
        let context = self.context.get_mut().unwrap_or_else(|e| e.into_inner());
        let result = unsafe { (api.destroy)(context, std::ptr::null()) };
        if result != ffx::OK {
            tracing::warn!(result, "FSR Ray Regeneration: the denoiser's context could not be destroyed");
        }
    }
}

const INPUT_FORMATS: [DXGI_FORMAT; 5] = [
    DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R32_FLOAT,
    DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM,
];
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

static CONTEXT: Mutex<Option<Arc<Context>>> = Mutex::new(None);

fn texture(size: [u32; 2], format: DXGI_FORMAT, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
        .map_err(|e| format!("a texture of ours could not be made ({e})"))?;
    let made = made.ok_or("a texture of ours could not be made")?;
    crate::hostmem::committed(crate::hostmem::Pool::RayTracing, &heap, &made);
    crate::residency::set_resource(&host.device, &made, crate::residency::Priority::Critical);
    Ok(made)
}

fn context_for(size: [u32; 2]) -> Result<Arc<Context>, String> {
    let mut held = CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = held.as_ref().filter(|c| c.size == size) {
        return Ok(c.clone());
    }
    *held = None;
    let made = Arc::new(make_context(size).inspect_err(|_| GIVEN_UP.store(true, Relaxed))?);
    *held = Some(made.clone());
    Ok(made)
}

fn make_context(size: [u32; 2]) -> Result<Context, String> {
    let api = ffx::api(ffx::Library::Amd).ok_or("no FidelityFX runtime")?;
    let mut backend = ffx::backend().ok_or("no host device")?;
    let inputs = [0, 1, 2, 3, 4].map(|k| texture(size, INPUT_FORMATS[k], INPUT_REST));
    let [a, b, c, d, e] = inputs;
    let inputs = [a?, b?, c?, d?, e?];
    let output = texture(size, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)?;
    let mut create = CreateDenoiser {
        header: Header { kind: CREATE_DENOISER, next: &mut backend.header },
        version: DENOISER_VERSION,
        max_render: size,
        signals: SIGNAL_INDIRECT_SPECULAR,
        checkerboard: 0,
        flags: 0,
    };
    let mut context: ffx::Context = std::ptr::null_mut();
    let started = std::time::Instant::now();
    let result = unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) };
    if result != ffx::OK || context.is_null() {
        return Err(format!("the runtime made no denoiser context for {}x{} (result {result})", size[0], size[1]));
    }
    let made = Context {
        size,
        context: Mutex::new(context),
        inputs,
        output,
        history: Mutex::new(History { index: 0, frame: 0, camera: None }),
    };
    let stability = tuning("LEILA_FSR_RAY_REGEN_STABILITY", 0.5, 0.0..=4.0);
    let clip = tuning("LEILA_FSR_RAY_REGEN_CLIP", 4.0, 0.01..=100.0);
    {
        let mut context = made.context.lock().unwrap_or_else(|e| e.into_inner());
        for (key, value, name) in [(KEY_STABILITY_BIAS, stability, "stability bias"), (KEY_RADIANCE_CLIP_STD_K, clip, "radiance clip")] {
            let desc = KeyValue {
                header: Header::new(CONFIGURE_KEY_VALUE),
                key,
                count: 1,
                data: std::ptr::from_ref(&value).cast(),
            };
            let result = unsafe { (api.configure)(&mut *context, &desc.header) };
            if result != ffx::OK {
                tracing::warn!(result, "FSR Ray Regeneration: the denoiser took no {name} of {value}");
            }
        }
    }
    let runs = {
        let mut context = made.context.lock().unwrap_or_else(|e| e.into_inner());
        ffx::provider(ffx::Library::Amd, &mut context)
    };
    tracing::info!(
        size = format_args!("{}x{}", size[0], size[1]),
        runs = runs.as_deref().unwrap_or("?"),
        stability,
        clip,
        ms = started.elapsed().as_millis() as u64,
        "FSR Ray Regeneration: denoiser context made"
    );
    Ok(made)
}

pub(crate) fn before(list: &HostList, table: u64) -> bool {
    let now = crate::queue::presented() + 1;
    if LAST_RUN.load(Relaxed) >= now {
        return false;
    }
    match run(list, table, now) {
        Ok(false) => false,
        Ok(true) => {
            DENOISED.fetch_add(1, Relaxed);
            REFUSED_IN_A_ROW.store(0, Relaxed);
            true
        }
        Err(Left { why, recorded }) => {
            left(&why);
            recorded
        }
    }
}

struct Left {
    why: String,
    recorded: bool,
}

impl From<String> for Left {
    fn from(why: String) -> Left {
        Left { why, recorded: false }
    }
}

impl From<&str> for Left {
    fn from(why: &str) -> Left {
        Left { why: why.to_owned(), recorded: false }
    }
}

pub(crate) fn shown_texture(view: Option<View>, what: &str) -> Result<(crate::resource::Held, Arc<crate::resource::HostTexture>, Option<[u32; 10]>), String> {
    let view = view.ok_or_else(|| format!("the {what}'s table entry holds no view"))?;
    let placed = crate::descriptor::host::placed_texture(&view);
    let view = placed.as_ref().unwrap_or(&view);
    let View::Shader(resource, desc) = view else {
        return Err(format!("the {what}'s table entry is no shader view of a texture"));
    };
    let held = crate::resource::held_texture(*resource).ok_or_else(|| format!("the {what} was released"))?;
    let side = crate::descriptor::host::TextureSide::of(view, placed.is_some());
    if side.cast || side.alias.is_some() {
        return Err(format!("the {what} is shown through another texture"));
    }
    let copy = side.copy.ok_or_else(|| format!("the {what} has no host texture"))?;
    Ok((held, copy, *desc))
}

pub(crate) fn constants(view: Option<View>) -> Result<Vec<u32>, String> {
    let Some(View::Constant(address, size)) = view else {
        return Err("the camera's table entry is no constant view".to_owned());
    };
    if (size as usize) < CAMERA_BYTES {
        return Err(format!("the camera's constants are {size} bytes, not {CAMERA_BYTES}"));
    }
    let mut bytes = vec![0u8; CAMERA_BYTES];
    if !crate::host::read_into(address as *const u8, &mut bytes) {
        return Err("the camera's constants could not be read".to_owned());
    }
    Ok(bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

fn run(list: &HostList, table: u64, now: u64) -> Result<bool, Left> {
    let view_at = |dword: u32| crate::descriptor::view(table + u64::from(dword) * 4);
    let (hit_title, hit, hit_srv) = shown_texture(view_at(HIT_DWORD), "hit distance")?;
    let (radiance_title, radiance, radiance_srv) = shown_texture(view_at(RADIANCE_DWORD), "radiance")?;
    let camera = camera_of(&constants(view_at(Pass::Spatial.camera()))?)?;
    let hit_format = Pass::Spatial.hit_format(unsafe { hit.texture.GetDesc() }, hit_srv)
        .ok_or("the hit distance/PDF is not a mip-zero RG16F input")?;
    if !reflection::shader_view(unsafe { radiance.texture.GetDesc() }, radiance_srv, DXGI_FORMAT_R11G11B10_FLOAT, None) {
        return Err("the radiance is not a mip-zero R11G11B10F input".into());
    }
    let size = check_signal(Shape::of(&hit.texture), Shape::of(&radiance.texture))?;
    if radiance.shape() != [1, 1, 1] {
        return Err("the radiance has more than one subresource".into());
    }
    let layout = list
        .layout_stated_here(&radiance, 0)
        .ok_or("the title's barriers in this list do not say the radiance's layout")?;
    if !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE) {
        return Err(format!("the radiance is in layout {layout}, not one shaders read").into());
    }
    readable_here(list, &radiance, "radiance")?;
    readable_here(list, &hit, "hit distance")?;
    let g = gbuffer_for(size, now)?;
    let full = check_gbuffer(size, Shape::of(&g.normals().1.texture), Shape::of(&g.specular().1.texture), Shape::of(&g.depth.1.texture))?;
    for (held, what) in [(g.normals(), "G-buffer's normals"), (g.specular(), "G-buffer's specular"), (&g.depth, "depth")] {
        readable_here(list, &held.1, what)?;
    }
    let shapes: Vec<(usize, Shape)> = g.targets.iter().map(|(this, copy)| (*this, Shape::of(&copy.texture))).collect();
    let noted = *VECTORS.lock().unwrap_or_else(|e| e.into_inner());
    let vectors = title_vectors(noted, &shapes, full)
        .and_then(|(slot, scale)| {
            let held = &g.targets[slot];
            readable_here(list, &held.1, "title's motion vectors").map_err(|_| "the title's motion vectors are not in a layout shaders read")?;
            Ok((held.clone(), DXGI_FORMAT(shapes[slot].1.format), scale))
        });
    motion_from(vectors.as_ref().map(|_| ()).map_err(|why| *why));
    let jitter = if jitter_on() {
        noted.map_or([0.0; 2], |v| signal_jitter(v.jitter, v.render, size))
    } else {
        [0.0; 2]
    };
    let host = crate::host::host().ok_or("no host device")?;
    let shared = shared(&host.device).map_err(|why| format!("our passes could not be made: {why}"))?;
    let api = ffx::api(ffx::Library::Amd).ok_or("no FidelityFX runtime")?;
    let context = context_for(size)?;
    for resource in context.inputs.iter().chain(std::iter::once(&context.output)) {
        list.private_use(resource, true);
    }

    let mut history = context.history.lock().unwrap_or_else(|e| e.into_inner());
    if LAST_RUN.fetch_update(Relaxed, Relaxed, |last| (last < now).then_some(now)).is_err() {
        return Ok(false);
    }
    let reset = history.camera.is_none() || history.frame + 1 != now;
    let before = if reset { None } else { history.camera };
    let p = &camera.projection;
    let constants = Constants {
        size,
        full,
        proj: [p[0][0], p[1][1], p[2][2], p[3][2]],
        projw: [p[2][3], p[3][3]],
        flags: if before.is_some() { PREVIOUS_CAMERA } else { 0 } | if vectors.is_ok() { TITLE_VECTORS } else { 0 },
        pad: 0,
        to_world: camera.to_world,
        before: before.map_or(camera.to_view, |b| b.to_view),
        before_proj: before.map_or([0.0; 4], |b| [b.projection[0][0], b.projection[1][1], b.projection[2][3], b.projection[3][3]]),
        vectors_scale: vectors.as_ref().map_or([0.0; 2], |v| v.2),
        pad2: [0; 2],
    };

    let device = &host.device;
    let slot = shared.next.fetch_add(1, Relaxed) % TABLES * SLOTS;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
    let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: u32| {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(resource, Some(&desc), cpu(at)) };
    };
    let uav = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: u32| {
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
        };
        unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), cpu(at)) };
    };
    let depth_format = depth_view(unsafe { g.depth.1.texture.GetDesc() }.Format).ok_or("the depth has no depth format")?;
    srv(&hit.texture, hit_format, 0);
    srv(&radiance.texture, DXGI_FORMAT_R11G11B10_FLOAT, 1);
    srv(&g.normals().1.texture, DXGI_FORMAT_R8G8B8A8_UNORM, 2);
    srv(&g.specular().1.texture, DXGI_FORMAT_R8G8B8A8_UNORM, 3);
    srv(&g.depth.1.texture, depth_format, 4);
    srv(&context.output, DXGI_FORMAT_R16G16B16A16_FLOAT, 5);
    srv(&context.inputs[0], INPUT_FORMATS[0], 6);
    match &vectors {
        Ok((held, format, _)) => srv(&held.1.texture, *format, 7),
        Err(_) => {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), cpu(7)) };
        }
    }
    for (k, input) in context.inputs.iter().enumerate() {
        uav(input, INPUT_FORMATS[k], SRVS + k as u32);
    }
    uav(&radiance.texture, DXGI_FORMAT_R11G11B10_FLOAT, SRVS + 5);
    let table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) };

    const READ: u32 = 0x40;
    list.uses(hit_title.get(), &hit, READ);
    list.uses(radiance_title.get(), &radiance, 0x8);
    let mut read_too = vec![g.normals(), g.specular(), &g.depth];
    if let Ok((held, ..)) = &vectors {
        read_too.push(held);
    }
    for (this, copy) in read_too {
        list.uses(*this as This, copy, READ);
    }
    list.hold(Box::new((context.clone(), g.clone(), hit.clone(), radiance.clone())));

    let l = &list.list;
    let groups = [size[0].div_ceil(8), size[1].div_ceil(8)];
    let pass = |pass: usize| {
        unsafe {
            l.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            l.SetComputeRootSignature(&shared.root);
            l.SetPipelineState(&shared.pipelines[pass]);
            l.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(&constants).cast(), 0);
            l.SetComputeRootDescriptorTable(1, table);
            l.Dispatch(groups[0], groups[1], 1);
        }
    };
    let inputs = |from, to| context.inputs.iter().map(|t| transition(t, from, to)).collect::<Vec<_>>();
    unsafe { l.ResourceBarrier(&inputs(INPUT_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)) };
    pass(PREPARE);
    unsafe { l.ResourceBarrier(&inputs(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, INPUT_REST)) };

    let read = |t: &ID3D12Resource| ffx::resource(t, ffx::STATE_COMPUTE_READ);
    let mut specular = DispatchIndirectSpecular {
        header: Header::new(DISPATCH_INDIRECT_SPECULAR),
        input: read(&context.inputs[0]),
        output: ffx::resource(&context.output, ffx::STATE_UNORDERED_ACCESS),
        checkerboard_origin: 0,
    };
    let position = camera.position();
    let delta = before.map_or([0.0; 3], |b| {
        let was = b.position();
        [was[0] - position[0], was[1] - position[1], was[2] - position[2]]
    });
    history.index = history.index.wrapping_add(1);
    let desc = DispatchDenoiser {
        header: Header { kind: DISPATCH_DENOISER, next: &mut specular.header },
        command_list: l.as_raw(),
        linear_depth: read(&context.inputs[1]),
        motion_vectors: read(&context.inputs[2]),
        normals: read(&context.inputs[3]),
        specular_albedo: read(&context.inputs[4]),
        diffuse_albedo: ffx::Resource::NONE,
        motion_vector_scale: [1.0, 1.0, 1.0],
        jitter,
        camera_delta: delta,
        view: camera.to_view,
        projection: camera.projection,
        depth_bounds: [0.0, 60_000.0],
        render: size,
        frame_index: history.index,
        flags: if reset { DISPATCH_RESET } else { 0 },
    };
    let result = {
        let mut ffx_context = context.context.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { (api.dispatch)(&mut *ffx_context, &desc.header) }
    };
    history.frame = now;
    history.camera = Some(camera);
    if result != ffx::OK {
        history.camera = None;
        if REFUSED_IN_A_ROW.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
            tracing::warn!("FSR Ray Regeneration: {GIVE_UP_AFTER} refusals of the denoiser in a row; not asked again this run");
        }
        return Err(Left { why: format!("the denoiser refused the dispatch (result {result})"), recorded: true });
    }

    let [there, back] = crate::barriers::unordered_around(&radiance.texture, layout);
    unsafe {
        l.ResourceBarrier(&[transition(&context.output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, INPUT_REST)]);
    }
    crate::barriers::record_textures(l, &[there]);
    pass(WRITE_BACK);
    crate::barriers::record_textures(l, &[back]);
    unsafe {
        l.ResourceBarrier(&[transition(&context.output, INPUT_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
    }
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        tracing::info!(
            signal = format_args!("{}x{}", size[0], size[1]),
            gbuffer = format_args!("{}x{}", full[0], full[1]),
            layout,
            "FSR Ray Regeneration: running (distance/PDF at table 1 dword 16)"
        );
    });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reversed(near: f32, far: Option<f32>, sx: f32, sy: f32) -> [[f32; 4]; 4] {
        let (a, b) = match far {
            Some(far) => (near / (far - near), far * near / (far - near)),
            None => (0.0, near),
        };
        [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]]
    }

    fn device_depth(z: f32, p: &[[f32; 4]; 4]) -> f32 {
        (z * p[2][2] + p[3][2]) / (z * p[2][3] + p[3][3])
    }

    fn close(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance * b.abs().max(1.0)
    }

    #[test]
    fn linear_depth_inverts_the_titles_reversed_z_projection() {
        for far in [Some(5000.0), Some(20.0), None] {
            let p = reversed(0.1, far, 1.2, 2.1);
            assert!(close(device_depth(-0.1, &p), 1.0, 1e-5), "the near plane is at 1");
            for z in [-0.1f32, -0.5, -3.0, -19.0, -250.0, -4000.0] {
                if far.is_some_and(|f| -z > f) {
                    continue;
                }
                let got = linear_depth(device_depth(z, &p), &p);
                assert!(close(got, z, 1e-3), "far {far:?}: {z} came back {got}");
                assert!(got < 0.0, "signed: the camera looks down -z");
            }
        }
        let p = reversed(0.1, Some(5000.0), 1.0, 1.0);
        assert!(close(linear_depth(0.0, &p), -5000.0, 1e-3), "the far plane at depth 0");
    }

    #[test]
    fn a_projection_stored_for_column_vectors_reads_the_same_and_loses_its_jitter() {
        let mut p = reversed(0.25, Some(1000.0), 1.5, 2.0);
        p[2][0] = 0.003;
        p[2][1] = -0.002;
        let t: [[f32; 4]; 4] = std::array::from_fn(|r| std::array::from_fn(|c| p[c][r]));
        let (a, b) = (perspective(p).unwrap(), perspective(t).unwrap());
        assert_eq!(a, b);
        assert_eq!((a[2][0], a[2][1]), (0.0, 0.0));
        assert_eq!(a[2][3], -1.0);
        assert!(perspective([[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]).is_err(), "orthographic");
        let mut flat = p;
        flat[0][0] = 0.0;
        assert!(perspective(flat).is_err());
    }

    fn oct24_encode(n: [f32; 3]) -> [f32; 3] {
        let s = n[0].abs() + n[1].abs() + n[2].abs();
        let (x, y) = (n[0] / s, n[1] / s);
        let e = if n[2] < 0.0 {
            [(1.0 - y.abs()) * x.signum(), (1.0 - x.abs()) * y.signum()]
        } else {
            [x, y]
        };
        let q = e.map(|v| (((v + 1.0) * 2047.5).round() as u32).min(4095));
        let p = q[0] | (q[1] << 12);
        [p & 0xff, (p >> 8) & 0xff, (p >> 16) & 0xff].map(|b| b as f32 / 255.0)
    }

    fn normals() -> Vec<[f32; 3]> {
        let mut all = vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.6, -0.8, 0.0]];
        for i in 0..64 {
            let (a, b) = (i as f32 * 0.37, i as f32 * 0.91);
            all.push(normalized([a.cos() * b.sin(), a.sin() * b.sin(), b.cos()]));
        }
        all
    }

    fn near(a: [f32; 3], b: [f32; 3], tolerance: f32) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tolerance)
    }

    #[test]
    fn octahedral_normals_decode_as_they_were_encoded() {
        for n in normals() {
            let back = oct24(oct24_encode(n));
            assert!(near(back, n, 3e-3), "oct24: {n:?} came back {back:?}");
            let uv = oct_encode(n);
            assert!(uv.iter().all(|c| (0.0..=1.0).contains(c)), "{uv:?}");
            let back = oct_decode(uv);
            assert!(near(back, n, 1e-4), "denoiser's: {n:?} came back {back:?}");
        }
        let n = oct24([0.0; 3]);
        assert!(((n[0] * n[0] + n[1] * n[1] + n[2] * n[2]) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn the_split_sum_fit_stays_an_albedo() {
        let white = env_brdf([1.0; 3], 0.0, 1.0);
        assert!(white.iter().all(|c| (c - 1.0).abs() < 0.05), "a white mirror seen head-on: {white:?}");
        let dielectric = env_brdf([0.04; 3], 0.0, 1.0);
        assert!(dielectric.iter().all(|c| (c - 0.04).abs() < 0.01), "plastic seen head-on: {dielectric:?}");
        assert_eq!(env_brdf([0.0; 3], 0.5, 0.5), [0.0; 3], "no F0, no specular");
        let grazing = env_brdf([0.04; 3], 0.0, 0.05)[1];
        assert!(grazing > dielectric[1], "Fresnel rises at grazing angles: {grazing}");
        assert_eq!(env_brdf([0.5; 3], 0.3, -0.7), env_brdf([0.5; 3], 0.3, 0.7), "a back-facing normal keeps |N.V|");
        for f0 in [0.02f32, 0.04, 0.2, 0.6, 1.0] {
            for alpha in [0.0f32, 0.04, 0.25, 0.6, 1.0] {
                for nov in [0.0f32, 0.1, 0.5, 0.9, 1.0] {
                    let s = env_brdf([f0; 3], alpha, nov);
                    assert!(s.iter().all(|c| c.is_finite() && (0.0..=1.1).contains(c)), "f0 {f0} alpha {alpha} nov {nov}: {s:?}");
                }
            }
        }
        assert_eq!((f0_of(0.0), f0_of(1.0)), (0.0, 1.0));
        assert!(f0_of(0.2) > 0.04 && f0_of(0.2) < 0.2, "{}", f0_of(0.2));
    }

    fn words_of(rotation: [[f32; 4]; 4], projection: [[f32; 4]; 4], position: [f32; 3]) -> Vec<u32> {
        let mut words = vec![0u32; CAMERA_BYTES / 4];
        for r in 0..4 {
            for c in 0..4 {
                words[r * 4 + c] = rotation[r][c].to_bits();
                words[16 + r * 4 + c] = projection[r][c].to_bits();
                words[32 + r * 4 + c] = rotation[c][r].to_bits();
            }
        }
        for (k, p) in position.iter().enumerate() {
            words[48 + k] = p.to_bits();
        }
        words
    }

    fn yawed(yaw: f32) -> [[f32; 4]; 4] {
        let (s, c) = yaw.sin_cos();
        [[c, -s, 0.0, 0.0], [s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
    }

    #[test]
    fn the_camera_constants_are_checked_and_put_the_camera_at_the_origin() {
        let p = reversed(0.1, Some(3000.0), 1.0, 1.7);
        let pos = [12.5, -34.25, 7.75];
        let camera = camera_of(&words_of(yawed(0.7), p, pos)).unwrap();
        let at: [f32; 4] = std::array::from_fn(|j| (0..3).map(|i| pos[i] * camera.to_view[i][j]).sum::<f32>() + camera.to_view[3][j]);
        assert!(near([at[0], at[1], at[2]], [0.0; 3], 1e-4), "{at:?}");
        assert_eq!(camera.position(), pos);
        let mut bad = words_of(yawed(0.7), p, pos);
        bad[0] = 2.0f32.to_bits();
        assert!(camera_of(&bad).is_err());
        let mut bad = words_of(yawed(0.7), p, pos);
        bad[33] = 0.5f32.to_bits();
        assert!(camera_of(&bad).is_err());
        let mut bad = words_of(yawed(0.7), p, pos);
        bad[48] = f32::NAN.to_bits();
        assert!(camera_of(&bad).is_err());
        assert!(camera_of(&words_of(yawed(0.7), p, pos)[..50]).is_err());
    }

    #[test]
    fn a_camera_that_did_not_move_gives_no_motion_and_one_that_did_gives_some() {
        let p = reversed(0.1, Some(3000.0), 1.0, 1.7);
        let still = camera_of(&words_of(yawed(0.3), p, [1.0, 2.0, 3.0])).unwrap();
        for (uv, z) in [([0.5, 0.5], -10.0), ([0.1, 0.9], -2.5), ([0.97, 0.03], -800.0)] {
            let m = camera_motion(&still, &still, uv, z);
            assert!(near(m, [0.0; 3], 1e-4), "{uv:?} {z}: {m:?}");
        }
        let moved = camera_of(&words_of(yawed(0.0), p, [0.0, 0.0, 2.0])).unwrap();
        let was = camera_of(&words_of(yawed(0.0), p, [0.0, 0.0, 0.0])).unwrap();
        let m = camera_motion(&moved, &was, [0.5, 0.5], -10.0);
        assert!(near(m, [0.0, 0.0, 2.0], 1e-3), "{m:?}");
        let side = camera_motion(&moved, &was, [0.75, 0.5], -10.0);
        assert!(side[0] > 0.0, "a point right of the middle was further right: {side:?}");
    }

    fn shape(width: u64, height: u32, format: DXGI_FORMAT) -> Shape {
        Shape { two_d: true, width, height, layers: 1, samples: 1, format: format.0, unordered: true }
    }

    #[test]
    fn the_signal_is_checked() {
        let hit = shape(960, 540, DXGI_FORMAT_R16G16_FLOAT);
        let radiance = shape(960, 540, DXGI_FORMAT_R11G11B10_FLOAT);
        assert_eq!(check_signal(hit, radiance), Ok([960, 540]));
        assert!(check_signal(shape(960, 540, DXGI_FORMAT_R32_FLOAT), radiance).is_err(), "primary depth is not hit distance");
        assert!(check_signal(hit, shape(960, 540, DXGI_FORMAT_R16G16B16A16_FLOAT)).is_err(), "radiance format");
        assert!(check_signal(hit, shape(1920, 1080, DXGI_FORMAT_R11G11B10_FLOAT)).is_err(), "sizes differ");
        assert!(check_signal(hit, Shape { unordered: false, ..radiance }).is_err(), "radiance not writable");
        assert!(check_signal(Shape { layers: 2, ..hit }, radiance).is_err(), "an array");
        assert!(check_signal(Shape { samples: 4, ..hit }, radiance).is_err(), "multisampled");
        assert!(check_signal(Shape { two_d: false, ..hit }, radiance).is_err(), "not 2D");
        assert!(check_signal(shape(0, 540, DXGI_FORMAT_R16G16_FLOAT), shape(0, 540, DXGI_FORMAT_R11G11B10_FLOAT)).is_err(), "empty");
    }

    #[test]
    fn the_gbuffer_is_checked_against_the_signal() {
        let rgba = |w, h| shape(w, h, DXGI_FORMAT_R8G8B8A8_UNORM);
        let depth = |w, h| shape(w, h, DXGI_FORMAT_D32_FLOAT);
        assert_eq!(check_gbuffer([960, 540], rgba(1920, 1080), rgba(1920, 1080), depth(1920, 1080)), Ok([1920, 1080]));
        assert_eq!(check_gbuffer([641, 361], rgba(1281, 721), rgba(1281, 721), depth(1281, 721)), Ok([1281, 721]), "odd");
        assert_eq!(check_gbuffer([1920, 1080], rgba(1920, 1080), rgba(1920, 1080), depth(1920, 1080)), Ok([1920, 1080]), "full");
        assert!(check_gbuffer([960, 540], rgba(3840, 2160), rgba(3840, 2160), depth(3840, 2160)).is_err(), "a quarter");
        assert!(check_gbuffer([960, 540], rgba(800, 600), rgba(800, 600), depth(800, 600)).is_err(), "smaller than the signal");
        assert!(check_gbuffer([960, 540], rgba(1920, 1080), rgba(1920, 1080), depth(1280, 720)).is_err(), "depth of another size");
        assert!(check_gbuffer([960, 540], rgba(1920, 1080), rgba(1024, 1024), depth(1920, 1080)).is_err(), "slots of other sizes");
        assert!(
            check_gbuffer([960, 540], shape(1920, 1080, DXGI_FORMAT_R10G10B10A2_UNORM), rgba(1920, 1080), depth(1920, 1080)).is_err(),
            "normals of another format"
        );
        assert!(check_gbuffer([960, 540], rgba(1920, 1080), rgba(1920, 1080), rgba(1920, 1080)).is_err(), "no depth format");
        for f in [DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_FORMAT_D24_UNORM_S8_UINT] {
            assert!(check_gbuffer([960, 540], rgba(1920, 1080), rgba(1920, 1080), shape(1920, 1080, f)).is_ok(), "{f:?}");
        }
    }

    #[test]
    fn gbuffer_passes_go_stale_after_the_freshness_window() {
        assert!(fresh(10, 10));
        assert!(fresh(9, 10));
        assert!(fresh(8, 10), "FRESH is 2");
        assert!(fresh(10, 9), "a pass noted for the frame being recorded stays");
        assert!(!fresh(7, 10));
        assert!(!fresh(0, 10));
        assert!(!fresh(0, FRESH + 1));
        assert!(fresh(0, FRESH));
    }

    #[test]
    fn only_the_titles_gbuffer_pass_is_taken() {
        assert!(gbuffer_pass(&GBUFFER_PASS));
        assert!(!gbuffer_pass(&[29, 28, 28, 28, 34]));
        assert!(!gbuffer_pass(&[28, 28, 28, 28, 34, 28]));
    }

    #[test]
    fn the_titles_motion_vectors_are_taken_only_from_its_gbuffer_pass() {
        let rg = |w, h| shape(w, h, DXGI_FORMAT_R16G16_FLOAT);
        let rgba = |w, h| shape(w, h, DXGI_FORMAT_R8G8B8A8_UNORM);
        let targets = [(10, rgba(1920, 1080)), (11, rgba(1920, 1080)), (14, rg(1920, 1080))];
        let v = Vectors {
            this: 14,
            scale: [1920.0, -1080.0],
            render: [1920, 1080],
            at_output: false,
            jitter: [0.0; 2],
        };
        let (slot, uv) = title_vectors(Some(v), &targets, [1920, 1080]).unwrap();
        assert_eq!(slot, 2);
        assert_eq!(uv, [1.0, -1.0]);
        let pixels = Vectors { scale: [1.0, 1.0], ..v };
        assert_eq!(title_vectors(Some(pixels), &targets, [1920, 1080]).unwrap().1, [1.0 / 1920.0, 1.0 / 1080.0]);
        assert!(title_vectors(None, &targets, [1920, 1080]).is_err(), "no upscaler");
        assert!(title_vectors(Some(Vectors { this: 99, ..v }), &targets, [1920, 1080]).is_err(), "not a G-buffer target");
        assert!(title_vectors(Some(Vectors { at_output: true, ..v }), &targets, [1920, 1080]).is_err(), "at the output");
        assert!(title_vectors(Some(Vectors { render: [1280, 720], ..v }), &targets, [1920, 1080]).is_err(), "another render");
        assert!(title_vectors(Some(Vectors { scale: [0.0, 1.0], ..v }), &targets, [1920, 1080]).is_err(), "no scale");
        assert!(title_vectors(Some(Vectors { this: 10, ..v }), &targets, [1920, 1080]).is_err(), "RGBA8 is no motion");
        let small = [(14, rg(960, 540))];
        assert!(title_vectors(Some(v), &small, [1920, 1080]).is_err(), "a texture of another size");
    }

    #[test]
    fn denoiser_jitter_is_scaled_from_render_to_signal_pixels() {
        assert_eq!(
            signal_jitter([0.5, -0.25], [2576, 1088], [1288, 544]),
            [0.25, -0.125]
        );
        assert_eq!(signal_jitter([f32::NAN, 0.5], [100, 200], [50, 100]), [0.0, 0.25]);
        assert_eq!(signal_jitter([1.0, 1.0], [0, 100], [50, 50]), [0.0, 0.5]);
        assert_eq!(signal_jitter([0.5, 0.5], [100, 100], [100, 100]), [0.5, 0.5]);
    }

    #[test]
    fn tuning_values_are_numbers_in_range_or_the_default() {
        assert_eq!(parse_tuning(None, 0.5, 0.0..=4.0), Ok(0.5));
        assert_eq!(parse_tuning(Some(" "), 0.5, 0.0..=4.0), Ok(0.5));
        assert_eq!(parse_tuning(Some("1.0"), 0.5, 0.0..=4.0), Ok(1.0));
        assert!(parse_tuning(Some("-1"), 0.5, 0.0..=4.0).is_err());
        assert!(parse_tuning(Some("NaN"), 0.5, 0.0..=4.0).is_err());
        assert!(parse_tuning(Some("lots"), 4.0, 0.01..=100.0).is_err());
    }

    #[test]
    fn both_passes_compile_with_the_registers_the_table_gives() {
        assert!(SOURCE.contains("#if PASS == 0"));
        for name in ["prev_proj", "projw", "mv_scale", "radiance_out : register(u5)", "vectors_in : register(t7)"] {
            assert!(SOURCE.contains(name), "{name}");
        }
        assert_eq!(SRVS + 6, SLOTS, "t0-t7, u0-u5");
        assert!(CONSTANTS < 64, "root constants and a table fit a root signature");
        assert_eq!(std::mem::offset_of!(Constants, vectors_scale), 48 * 4, "mv_scale in the cbuffer's 13th register");
        for pass in [PREPARE, WRITE_BACK] {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"));
            assert!(code.is_ok_and(|c| !c.is_empty()), "pass {pass}");
        }
    }
}
