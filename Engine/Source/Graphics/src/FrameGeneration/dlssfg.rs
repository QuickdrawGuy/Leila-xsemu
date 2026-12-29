use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::dlss::{Map, Params, init_result_text, result_text, succeeded};
use crate::host::{Host, HostList, OwnTouch, transition};
use crate::object::This;

const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

const NGX_INVALID_PARAMETER: u32 = 0xBAD0_0005;

const MOST_GENERATED: u32 = 5;

const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

fn picture_rest() -> D3D12_RESOURCE_STATES {
    if queued() && beside_wanted() { D3D12_RESOURCE_STATE_COMMON } else { PICTURE_REST }
}

fn beside_configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("LEILA_FG_OFFLOAD").ok();
        let on = beside_from(value.as_deref(), || {
            !crate::host::on_wine() && crate::host::host().is_some_and(|h| roomy(h.is_discrete_nvidia(), h.dedicated_mib()))
        });
        tracing::info!(on, value, "frame generation: FSR's on a compute queue of its own (LEILA_FG_OFFLOAD)");
        on
    })
}

fn roomy(nvidia: bool, mib: u64) -> bool {
    nvidia && mib >= 5 * 1024 + 512
}

fn beside_from(value: Option<&str>, known: impl FnOnce() -> bool) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("compute") => true,
        None | Some("" | "auto") => known(),
        _ => false,
    }
}

fn on_present_from(value: Option<&str>, on: impl FnOnce() -> bool) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("compute" | "auto")) && on()
}

#[cfg(test)]
#[test]
fn the_offload_words_name_one_queue_each() {
    for (value, known, beside, present) in [
        (None, true, true, false),
        (None, false, false, false),
        (Some(""), true, true, false),
        (Some("0"), true, false, false),
        (Some("off"), true, false, false),
        (Some("1"), true, false, true),
        (Some("compute"), false, true, false),
        (Some(" Auto "), true, true, false),
        (Some("auto"), false, false, false),
    ] {
        assert_eq!(beside_from(value, || known), beside, "{value:?}");
        assert_eq!(on_present_from(value, || value == Some("1")), present, "{value:?}");
    }
    assert!(roomy(true, 5955) && roomy(true, 8 * 1024));
    assert!(!roomy(true, 4 * 1024) && !roomy(true, 0) && !roomy(false, 16 * 1024));
}

fn beside_now() -> bool {
    beside_configured() != crate::flip::on(crate::flip::FG_COMPUTE)
}

fn beside_wanted() -> bool {
    beside_configured() || crate::flip::switches(crate::flip::FG_COMPUTE)
}

pub(crate) static MADE_BESIDE: AtomicU64 = AtomicU64::new(0);

const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

const FAILURES_TO_GIVE_UP: u32 = 8;

const FSR_MOST: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    Dlss,
    Fsr,
    Mvfg,
    Ditto,
    Xess,
}

impl Generator {
    const COUNT: usize = 5;
    const ALL: [Generator; Self::COUNT] =
        [Generator::Dlss, Generator::Fsr, Generator::Mvfg, Generator::Ditto, Generator::Xess];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
            Generator::Ditto => "DittoSR",
            Generator::Xess => "XeSS",
        }
    }

    fn card_name(self) -> &'static str {
        match self {
            Generator::Dlss => "layer: DLSS frame generation",
            Generator::Fsr => "layer: FSR frame generation",
            Generator::Mvfg => "layer: MVFG frame generation",
            Generator::Ditto => "layer: DittoSR frame generation",
            Generator::Xess => "layer: XeSS frame generation",
        }
    }

    fn library(self) -> crate::ffx::Library {
        match self {
            Generator::Ditto => crate::ffx::Library::Ditto,
            _ => crate::ffx::Library::Amd,
        }
    }
}

static ASKED: AtomicU32 = AtomicU32::new(0);

static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

static OFFERED: [OnceLock<Result<u32, String>>; Generator::COUNT] = [const { OnceLock::new() }; Generator::COUNT];

static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

static GAVE_UP: [OnceLock<String>; Generator::COUNT] = [const { OnceLock::new() }; Generator::COUNT];

const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

fn not_prepared(generator: Generator) -> String {
    let upscaler = match generator {
        Generator::Dlss => Some(crate::dlss::DLSS),
        Generator::Fsr => Some(crate::dlss::FSR),
        Generator::Ditto => Some(crate::dlss::DITTO),
        Generator::Mvfg | Generator::Xess => None,
    };
    no_upscaler(upscaler.and_then(crate::dlss::why_missing))
}

fn no_upscaler(runtime: Option<&str>) -> String {
    match runtime {
        Some(why) => format!("its runtime is not there ({why}), so the layer does not answer the title's upscaler"),
        None => NO_UPSCALER.to_owned(),
    }
}

fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    let raw = OFFERED[generator.index()].get().cloned().unwrap_or_else(|| Err(not_prepared(generator)))?;
    Ok(match generator {
        Generator::Dlss => crate::mfg::effective_max_generated(raw).clamp(1, MOST_GENERATED),
        Generator::Xess => crate::xefg::most(),
        Generator::Fsr if crate::fsrmulti::on() && !crate::fsrmulti::out() => crate::fsrmulti::MOST,
        _ => raw,
    })
}

fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        3 => Generator::Mvfg,
        4 => Generator::Ditto,
        5 if fsr_instead(xess_out(), crate::xefg::unfit(), can(Generator::Fsr)) => Generator::Fsr,
        5 => Generator::Xess,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

fn fsr_instead(out: bool, unfit: bool, fsr: bool) -> bool {
    fsr && (out || unfit)
}

fn xess_out() -> bool {
    let index = Generator::Xess.index();
    GAVE_UP[index].get().is_some() || matches!(OFFERED[index].get(), Some(Err(_)))
}

pub fn offers(which: u32) -> bool {
    let Some(&generator) = which.checked_sub(1).and_then(|i| Generator::ALL.get(i as usize)) else { return false };
    if crate::slfg::live() { generator == Generator::Dlss } else { can(generator) }
}

pub fn card_timed() -> bool {
    crate::slfg::live()
}

pub fn shown_by_maker() -> bool {
    crate::slfg::live() || crate::xefg::live()
}

pub fn fsr_multi() -> bool {
    crate::fsrmulti::on()
}

pub fn needs_newer_rtx() -> bool {
    !matches!(crate::mfg::arch(), crate::mfg::Arch::Ada | crate::mfg::Arch::Blackwell) && !offers(Generator::Dlss as u32 + 1)
}

fn numbered(which: u32) -> Option<Generator> {
    match which.checked_sub(1) {
        None => Some(chosen()),
        Some(i) => Generator::ALL.get(i as usize).copied(),
    }
}

pub fn most_of(which: u32) -> Result<u32, String> {
    let generator = numbered(which).ok_or_else(|| format!("no generator {which}"))?;
    if crate::slfg::live() && generator == Generator::Dlss {
        return crate::slfg::most().map_or_else(|| offered_by(Generator::Dlss), Ok);
    }
    offered_by(generator)
}

pub fn makes(which: u32, count: u32) -> bool {
    let Some(generator) = numbered(which) else { return false };
    count != 0 && most_of(which).is_ok_and(|most| within(generator, count, most) == count)
}

pub fn most_offered() -> u32 {
    if crate::slfg::live() {
        return crate::slfg::most().or_else(|| offered_by(Generator::Dlss).ok()).unwrap_or(1);
    }
    if chosen() == Generator::Xess && can(Generator::Xess) {
        crate::xefg::look();
    }
    offered().map_or(0, |(_, most)| most)
}

pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=5)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

pub fn status() -> String {
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    if let Some(said) = crate::slfg::status() {
        return said;
    }
    if crate::xefg::stuck() {
        return leila_core::i18n::text("status.fg_restart").to_owned();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return leila_core::i18n::format("status.not_there", &[&why]),
    };
    if !crate::dlss::on() {
        return leila_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    let count = within(generator, asked, most);
    let mut said = if generator == Generator::Xess {
        crate::xefg::status()
    } else if (running(), generated_each()) != (Some(generator), count) {
        leila_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else {
        match generator {
            Generator::Dlss => leila_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)]),
            Generator::Fsr => leila_core::i18n::format("status.fg_fsr_active", &[&count, &(count + 1), &fsr_version()]),
            Generator::Mvfg => leila_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)]),
            Generator::Ditto => leila_core::i18n::format("status.fg_ditto_active", &[&count, &(count + 1)]),
            Generator::Xess => crate::xefg::status(),
        }
    };
    if generator == Generator::Fsr && asked != 1 && crate::fsrmulti::on() {
        said.push(' ');
        said.push_str(leila_core::i18n::text(if crate::fsrmulti::out() {
            "status.fg_fsr_multi_out"
        } else if count == asked {
            "status.fg_fsr_multi"
        } else {
            "status.fg_fsr_two_or_four"
        }));
    } else if asked > most {
        said.push(' ');
        said.push_str(&leila_core::i18n::format("status.fg_most", &[&(most + 1)]));
    }
    if generator == Generator::Fsr && ASKED_GENERATOR.load(Relaxed) == 5 {
        said.push(' ');
        said.push_str(crate::xefg::why_fsr());
    }
    if generator == Generator::Dlss
        && let Some(note) = crate::mfg::status_note()
    {
        said.push(' ');
        said.push_str(&note);
    }
    said
}

fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

fn asked() -> u32 {
    ASKED.load(Relaxed)
}

fn wanted() -> (Generator, u32) {
    let generator = chosen();
    match offered_by(generator) {
        Ok(most) if can(generator) => (generator, within(generator, asked(), most)),
        _ => (generator, 0),
    }
}

fn within(generator: Generator, asked: u32, most: u32) -> u32 {
    if generator == Generator::Fsr { crate::fsrmulti::count(asked, most) } else { asked.min(most) }
}

fn by_hand((generator, count): (Generator, u32)) -> (Generator, u32) {
    (generator, if generator == Generator::Xess { 0 } else { count })
}

pub(crate) fn asked_of_xess() -> u32 {
    match wanted() {
        (Generator::Xess, count) => count,
        _ => 0,
    }
}

pub(crate) fn asked_of_others() -> u32 {
    by_hand(wanted()).1
}

pub(crate) fn give_up_xess(why: &str) {
    give_up(Generator::Xess, format_args!("{why}"), || None);
}

static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

pub fn running() -> Option<Generator> {
    let running = Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed));
    crate::queues::private_use(running.is_some());
    running
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

#[derive(Clone, Copy)]
pub(crate) struct TitleFrameInputs {
    camera: Option<Camera>,
}

thread_local! {
    static TITLE_FRAME_INPUTS: std::cell::Cell<Option<TitleFrameInputs>> = const { std::cell::Cell::new(None) };
}

impl TitleFrameInputs {
    pub(crate) fn capture() -> Self {
        Self { camera: title_camera() }
    }

    pub(crate) fn replay<T>(self, run: impl FnOnce() -> T) -> T {
        let before = TITLE_FRAME_INPUTS.replace(Some(self));
        let result = run();
        TITLE_FRAME_INPUTS.set(before);
        result
    }
}

pub(crate) fn title_camera() -> Option<Camera> {
    match TITLE_FRAME_INPUTS.get() {
        Some(inputs) => inputs.camera,
        None => CAMERA_SOURCE.get().and_then(|read| read()),
    }
}

pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let _ = OFFERED[generator.index()].get_or_init(|| match generator {
            Generator::Dlss => available_dlss(),
            Generator::Fsr => available_fsr(),
            Generator::Mvfg => available_mvfg(),
            Generator::Ditto => available_ditto(),
            Generator::Xess => available_xess(),
        });
        let found = offered_by(generator);
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg | Generator::Ditto | Generator::Xess => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

fn available_dlss() -> Result<u32, String> {
    let ngx = crate::dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    let result = unsafe { (ngx.capability)(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let map = Map { params: caps, layout: ngx.layout };
    let available = map.get_i32(c"FrameGeneration.Available");
    let old_driver = map.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (map.get_u32(c"FrameGeneration.MinDriverVersionMajor"), map.get_u32(c"FrameGeneration.MinDriverVersionMinor"));
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax");
    unsafe { (ngx.destroy)(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err(format!("frame generation needs a newer driver (at least {:?}.{:?})", driver.0, driver.1));
    }
    if available != Some(1) {
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {}; the model nvngx_dlssg.dll is looked for in {})",
            init_result_text(init_result),
            models_place(crate::dlss::model_folder().is_some())
        ));
    }
    if let Some(note) = count_note(most, crate::dlss::model_folder().is_some(), dlssg_version) {
        tracing::info!("{note}");
    }
    crate::mfg::try_unlock_loaded_providers();
    Ok(most.unwrap_or(1).clamp(1, MOST_GENERATED))
}

fn models_place(folder_named: bool) -> &'static str {
    let named = folder_named;
    if named {
        "the model folder LEILA_DLSS_PATH"
    } else {
        "leila.exe's folder, as LEILA_DLSS_PATH names no model folder"
    }
}

fn count_note(
    most: Option<u32>,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    most.is_none().then(|| {
        format!(
            "frame generation by DLSS: NGX reports no maximum number of generated frames \
             (DLSSG.MultiFrameCountMax), so at most 1 is generated to each frame of the title (2x)\n  3x and 4x may \
             need a newer nvngx_dlssg.dll in {}; {}",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

pub(crate) fn file_version(file: &[u8]) -> Option<[u16; 4]> {
    let start = [0xFEEF_04BD_u32.to_le_bytes(), 0x0001_0000_u32.to_le_bytes()].concat();
    let at = file.windows(start.len()).position(|w| w == start)?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?));
    let (most, least) = (u32_at(at + 8)?, u32_at(at + 12)?);
    Some([
        (most >> 16) as u16,
        most as u16,
        (least >> 16) as u16,
        least as u16,
    ])
}

fn format_version(version: [u16; 4]) -> String {
    format!("{}.{}.{}.{}", version[0], version[1], version[2], version[3])
}

#[cfg_attr(test, derive(Clone))]
struct LoadedDll {
    path: String,
    version: [u16; 4],
}

pub(crate) fn loaded_dll_path_and_version(name: &str) -> Option<(std::ffi::OsString, [u16; 4])> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut module = std::ptr::null_mut();
    if unsafe { GetModuleHandleExW(0, wide.as_ptr(), &mut module) } == 0 || module.is_null() {
        return None;
    }
    let mut path = [0u16; 1024];
    let length =
        unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
    unsafe { FreeLibrary(module) };
    let path = path
        .get(..length)
        .filter(|p| !p.is_empty() && p.len() < 1024)?;
    let os_path = std::ffi::OsString::from_wide(path);
    let version = file_version(&std::fs::read(&os_path).ok()?)?;
    Some((os_path, version))
}

fn loaded_dll_info(name: &str) -> Option<LoadedDll> {
    let (os_path, version) = loaded_dll_path_and_version(name)?;
    Some(LoadedDll {
        path: os_path.to_string_lossy().into_owned(),
        version,
    })
}

fn version_mismatch(sr_ver: [u16; 4], fg_ver: [u16; 4]) -> bool {
    sr_ver != fg_ver
}

fn version_mismatch_warning(
    sr: &LoadedDll,
    fg: &LoadedDll,
    model_folder: Option<&str>,
    on_wine: bool,
) -> Option<String> {
    if !version_mismatch(sr.version, fg.version) {
        return None;
    }
    let place = match model_folder {
        Some(folder) => format!("the DLSS model folder ({folder}) or leila.exe's folder"),
        None => "leila.exe's folder (or a folder named by LEILA_DLSS_PATH)".to_owned(),
    };
    let wine_note = if on_wine {
        "; under Wine/Proton, the host NVIDIA driver's Wine copy of nvngx_dlssg.dll can shadow or mismatch a bundled nvngx_dlss.dll"
    } else {
        ""
    };
    Some(format!(
        "DLSS frame generation: nvngx_dlss.dll ({sr_ver} at {sr_path}) and nvngx_dlssg.dll \
         ({fg_ver} at {fg_path}) have mismatched versions; mismatched DLSS / DLSS-G DLLs can \
         fail evaluation with 0xbad00005 (InvalidParameter); place a matching pair in {place} \
         (NGX searches leila.exe's folder before the model folder; if 0xbad00005 recurs after \
         restarting, re-check the loaded paths reported here{wine_note})",
        sr_ver = format_version(sr.version),
        sr_path = sr.path,
        fg_ver = format_version(fg.version),
        fg_path = fg.path,
    ))
}

struct VersionMismatchCheck {
    done: bool,
    sr: Option<LoadedDll>,
    fg: Option<LoadedDll>,
}

impl VersionMismatchCheck {
    const fn new() -> Self {
        Self {
            done: false,
            sr: None,
            fg: None,
        }
    }

    fn evaluate<F, M>(
        &mut self,
        mut lookup: F,
        model_folder: M,
        on_wine: bool,
    ) -> Option<([u16; 4], [u16; 4], String)>
    where
        F: FnMut(&str) -> Option<LoadedDll>,
        M: FnOnce() -> Option<String>,
    {
        if self.done {
            return None;
        }
        if self.sr.is_none() {
            self.sr = lookup("nvngx_dlss.dll");
        }
        if self.fg.is_none() {
            self.fg = lookup("nvngx_dlssg.dll");
        }
        let (Some(sr), Some(fg)) = (&self.sr, &self.fg) else {
            return None;
        };
        self.done = true;
        let sr_ver = sr.version;
        let fg_ver = fg.version;
        let folder = model_folder();
        let message = version_mismatch_warning(sr, fg, folder.as_deref(), on_wine);
        self.sr = None;
        self.fg = None;
        message.map(|msg| (sr_ver, fg_ver, msg))
    }
}

fn warn_if_dlss_version_mismatch() {
    static CHECKED: AtomicBool = AtomicBool::new(false);
    static STATE: Mutex<VersionMismatchCheck> = Mutex::new(VersionMismatchCheck::new());
    if CHECKED.load(Acquire) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let warning = state.evaluate(loaded_dll_info, crate::dlss::model_folder, crate::host::on_wine());
    if state.done {
        CHECKED.store(true, Release);
    }
    drop(state);
    if let Some((sr_ver, fg_ver, message)) = warning {
        tracing::warn!(
            sr_version = %format_version(sr_ver),
            fg_version = %format_version(fg_ver),
            "{message}"
        );
    }
}

fn dlssg_version_said(loaded: Option<[u16; 4]>, in_folder: Option<[u16; 4]>) -> String {
    match (loaded, in_folder) {
        (Some(version), _) => {
            format!("the nvngx_dlssg.dll loaded is version {}", format_version(version))
        }
        (None, Some(version)) => format!(
            "the nvngx_dlssg.dll in the model folder is version {}; NGX may have loaded another",
            format_version(version)
        ),
        (None, None) => {
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known".to_owned()
        }
    }
}

fn dlssg_version() -> String {
    const FILE: &str = "nvngx_dlssg.dll";
    let in_folder = || {
        let folder = crate::dlss::model_folder()?;
        file_version(&std::fs::read(std::path::Path::new(&folder).join(FILE)).ok()?)
    };
    let loaded = loaded_dll_path_and_version(FILE).map(|(_, version)| version);
    let in_folder = if loaded.is_none() { in_folder() } else { None };
    dlssg_version_said(loaded, in_folder)
}

#[cfg(test)]
mod dlssg_version_tests {
    use super::{
        LoadedDll, NO_UPSCALER, VersionMismatchCheck, count_note, dlssg_version,
        dlssg_version_said, file_version, format_version, models_place, no_upscaler,
        version_mismatch, version_mismatch_warning,
    };

    fn fixed(structure: u32, version: [u16; 4]) -> Vec<u8> {
        let [major, minor, build, revision] = version.map(u32::from);
        [
            0xFEEF_04BD,
            structure,
            (major << 16) | minor,
            (build << 16) | revision,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect()
    }

    #[test]
    fn a_generator_not_prepared_says_why_its_runtime_is_not_there() {
        let said = no_upscaler(Some("no fsr/amd_fidelityfx_loader_dx12.dll"));
        assert!(said.starts_with("its runtime is not there (no fsr/amd_fidelityfx_loader_dx12.dll)"), "{said}");
        assert_eq!(no_upscaler(None), NO_UPSCALER);
    }

    #[test]
    fn a_file_version_is_read_from_the_version_resource() {
        let mut file = vec![0x4D, 0x5A, 0x90, 0x00, 0x03];
        file.extend(fixed(0x0001_0000, [310, 2, 1, 0]));
        file.extend([0u8; 16]);
        assert_eq!(file_version(&file), Some([310, 2, 1, 0]));
    }

    #[test]
    fn the_signature_in_code_before_the_resource_is_passed_over() {
        let mut file = fixed(0x00D8_850F, [442, 0, 18432, 0]);
        file.extend([0xCC; 3]);
        file.extend(fixed(0x0001_0000, [310, 9, 16, 0]));
        assert_eq!(file_version(&file), Some([310, 9, 16, 0]));
    }

    #[test]
    fn a_file_without_a_version_resource_has_no_version() {
        assert_eq!(file_version(b"MZ, and nothing of a version"), None);
        assert_eq!(file_version(&fixed(0x00D8_850F, [442, 0, 18432, 0])), None);
        assert_eq!(
            file_version(&fixed(0x0001_0000, [310, 2, 1, 0])[..12]),
            None
        );
        assert_eq!(file_version(&[]), None);
    }

    #[test]
    fn the_loaded_file_is_the_one_whose_version_is_said_to_be_in_use() {
        let said = dlssg_version_said(Some([310, 2, 1, 0]), Some([310, 9, 16, 0]));
        assert_eq!(said, "the nvngx_dlssg.dll loaded is version 310.2.1.0");
    }

    #[test]
    fn the_folders_file_is_not_said_to_be_the_one_in_use() {
        let said = dlssg_version_said(None, Some([310, 9, 16, 0]));
        assert_eq!(
            said,
            "the nvngx_dlssg.dll in the model folder is version 310.9.16.0; NGX may have loaded another"
        );
    }

    #[test]
    fn no_file_found_is_said_so() {
        let said = dlssg_version_said(None, None);
        assert_eq!(
            said,
            "no nvngx_dlssg.dll is loaded by that name or in the model folder: its version is not known"
        );
    }

    #[test]
    fn something_is_said_of_this_process() {
        let said = dlssg_version();
        assert!(said.contains("nvngx_dlssg.dll"), "{said}");
    }

    #[test]
    fn a_missing_most_count_is_noted_with_the_models_version() {
        let note = count_note(None, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("a note");
        assert!(
            note.contains("at most 1 is generated to each frame of the title (2x)"),
            "{note}"
        );
        assert!(note.starts_with("frame generation by DLSS: "), "{note}");
        assert!(note.contains("DLSSG.MultiFrameCountMax"), "{note}");
        assert!(
            note.contains("3x and 4x may need a newer nvngx_dlssg.dll"),
            "{note}"
        );
        assert!(
            note.ends_with(
                "in the model folder LEILA_DLSS_PATH; the nvngx_dlssg.dll loaded is version 310.2.1.0"
            ),
            "{note}"
        );
    }

    #[test]
    fn without_a_model_folder_the_note_names_the_programs_own() {
        let note =
            count_note(None, false, || "its version is not known".to_owned()).expect("a note");
        assert!(
            note.ends_with(
                "nvngx_dlssg.dll in leila.exe's folder, as LEILA_DLSS_PATH names no model folder; its version is not known"
            ),
            "{note}"
        );
        assert!(!note.contains("the model folder LEILA_DLSS_PATH"), "{note}");
    }

    #[test]
    fn the_models_place_is_the_folder_named_or_the_programs_own() {
        assert_eq!(models_place(true), "the model folder LEILA_DLSS_PATH");
        assert_eq!(
            models_place(false),
            "leila.exe's folder, as LEILA_DLSS_PATH names no model folder"
        );
    }

    #[test]
    fn a_most_count_ngx_reports_is_not_noted_and_no_file_is_read() {
        for most in [1, 3] {
            assert_eq!(
                count_note(Some(most), true, || panic!("the version was asked for")),
                None
            );
            assert_eq!(
                count_note(Some(most), false, || panic!("the version was asked for")),
                None
            );
        }
    }

    #[test]
    fn format_version_joins_all_four_parts() {
        assert_eq!(format_version([310, 9, 16, 0]), "310.9.16.0");
        assert_eq!(format_version([310, 2, 1, 0]), "310.2.1.0");
        assert_eq!(format_version([3, 7, 20, 4]), "3.7.20.4");
    }

    #[test]
    fn matching_dlss_versions_are_not_mismatched() {
        assert!(!version_mismatch([310, 9, 16, 0], [310, 9, 16, 0]));
        assert!(!version_mismatch([3, 7, 20, 4], [3, 7, 20, 4]));
    }

    #[test]
    fn differing_dlss_and_dlssg_versions_are_mismatched() {
        assert!(version_mismatch([310, 9, 16, 0], [310, 2, 1, 0]));
        assert!(version_mismatch([310, 9, 16, 0], [310, 9, 15, 0]));
        assert!(version_mismatch([310, 9, 16, 0], [310, 9, 16, 1]));
        assert!(version_mismatch([3, 7, 20, 0], [310, 2, 1, 0]));
    }

    #[test]
    fn version_mismatch_warning_names_both_paths_versions_and_remediation() {
        let sr = LoadedDll {
            path: r"Z:\leila\dlss\nvngx_dlss.dll".to_owned(),
            version: [310, 9, 16, 0],
        };
        let fg_old = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };
        let fg_same = LoadedDll {
            path: r"Z:\leila\dlss\nvngx_dlssg.dll".to_owned(),
            version: [310, 9, 16, 0],
        };

        assert_eq!(
            version_mismatch_warning(&sr, &fg_same, Some(r"Z:\leila\dlss"), true),
            None
        );

        let warned_wine = version_mismatch_warning(&sr, &fg_old, Some(r"Z:\leila\dlss"), true)
            .expect("mismatch warning on Wine");
        assert!(warned_wine.contains("310.9.16.0"), "{warned_wine}");
        assert!(warned_wine.contains("310.2.1.0"), "{warned_wine}");
        assert!(warned_wine.contains(&sr.path), "{warned_wine}");
        assert!(warned_wine.contains(&fg_old.path), "{warned_wine}");
        assert!(warned_wine.contains("0xbad00005"), "{warned_wine}");
        assert!(warned_wine.contains(r"Z:\leila\dlss"), "{warned_wine}");
        assert!(warned_wine.contains("Wine/Proton"), "{warned_wine}");

        let warned_win = version_mismatch_warning(&sr, &fg_old, None, false)
            .expect("mismatch warning on native Windows");
        assert!(warned_win.contains("leila.exe's folder"), "{warned_win}");
        assert!(warned_win.contains("LEILA_DLSS_PATH"), "{warned_win}");
        assert!(!warned_win.contains("Wine/Proton"), "{warned_win}");
    }

    #[test]
    fn mismatch_check_caches_present_dll_across_retries_until_companion_loads() {
        use std::cell::Cell;

        let sr = LoadedDll {
            path: r"Z:\leila\dlss\nvngx_dlss.dll".to_owned(),
            version: [310, 9, 16, 0],
        };
        let fg = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };

        let mut check = VersionMismatchCheck::new();
        let sr_lookups = Cell::new(0usize);
        let fg_lookups = Cell::new(0usize);
        let fg_loaded = Cell::new(false);

        let lookup = |name: &str| match name {
            "nvngx_dlss.dll" => {
                sr_lookups.set(sr_lookups.get() + 1);
                Some(sr.clone())
            }
            "nvngx_dlssg.dll" => {
                fg_lookups.set(fg_lookups.get() + 1);
                fg_loaded.get().then(|| fg.clone())
            }
            other => panic!("unexpected module query: {other}"),
        };

        assert!(check.evaluate(lookup, || panic!("folder queried early"), true).is_none());
        assert!(check.evaluate(lookup, || panic!("folder queried early"), true).is_none());
        assert!(!check.done);
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 2);

        fg_loaded.set(true);
        let (sr_ver, fg_ver, msg) = check
            .evaluate(lookup, || Some(r"Z:\leila\dlss".to_owned()), true)
            .expect("mismatch warning once both DLLs are loaded");
        assert_eq!(sr_ver, [310, 9, 16, 0]);
        assert_eq!(fg_ver, [310, 2, 1, 0]);
        assert!(msg.contains("310.9.16.0") && msg.contains("310.2.1.0"), "{msg}");
        assert!(check.done);
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 3);

        assert!(check.evaluate(lookup, || panic!("folder queried after done"), true).is_none());
        assert_eq!(sr_lookups.get(), 1);
        assert_eq!(fg_lookups.get(), 3);
    }

    #[test]
    fn mismatch_check_does_not_reread_fg_dll_when_sr_is_never_loaded() {
        let fg = LoadedDll {
            path: r"C:\windows\system32\nvngx_dlssg.dll".to_owned(),
            version: [310, 2, 1, 0],
        };

        let mut check = VersionMismatchCheck::new();
        let mut sr_lookups = 0usize;
        let mut fg_lookups = 0usize;

        for _ in 0..8 {
            let res = check.evaluate(
                |name| match name {
                    "nvngx_dlss.dll" => {
                        sr_lookups += 1;
                        None
                    }
                    "nvngx_dlssg.dll" => {
                        fg_lookups += 1;
                        Some(fg.clone())
                    }
                    other => panic!("unexpected module query: {other}"),
                },
                || panic!("folder queried while SR absent"),
                false,
            );
            assert!(res.is_none());
        }

        assert_eq!(sr_lookups, 8);
        assert_eq!(fg_lookups, 1);
        assert!(!check.done);
    }
}

fn available_mvfg() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    Ok(crate::mvfg::MOST)
}

fn available_fsr() -> Result<u32, String> {
    let amd = crate::ffx::Library::Amd;
    crate::ffx::prepare(amd).map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> =
        crate::ffx::versions(amd, crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

fn available_ditto() -> Result<u32, String> {
    crate::ffx::prepare(crate::ffx::Library::Ditto).map_err(|why| format!("DittoSR is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    if crate::fsrfg::ditto_multi() {
        Ok(crate::fsrfg::most(crate::ffx::Library::Ditto))
    } else {
        Ok(FSR_MOST)
    }
}

fn available_xess() -> Result<u32, String> {
    crate::xefg::found()?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    if ASKED_GENERATOR.load(Relaxed) == 5 && asked() != 0 {
        crate::xefg::prepare()?;
    }
    Ok(crate::xefg::most())
}

pub(crate) struct Dispatched {
    pub depth: This,
    pub vectors: This,
    pub depth_state: u32,
    pub vectors_state: u32,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub jitter: [f32; 2],
    pub reset: bool,
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    made_for: [(u64, u32, i32); 2],
    subrect_ok: [bool; 2],
}

struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
}

struct CopySets {
    sets: Vec<Arc<InputCopies>>,
    next: usize,
}

static COPIES: Mutex<CopySets> = Mutex::new(CopySets { sets: Vec::new(), next: 0 });

fn copy_sets_asked() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let raw = std::env::var("LEILA_FG_COPY_SETS").ok();
        let n = copy_sets_from(raw.as_deref());
        if raw.as_deref().is_some_and(|v| !v.trim().is_empty()) && n == 1 && raw.as_deref().map(str::trim) != Some("1") {
            tracing::warn!(value = ?raw, "LEILA_FG_COPY_SETS takes 1 to 8; 1 is used");
        }
        if n > 1 {
            tracing::info!(sets = n, "frame generation: the frame's input copies are taken in turn (LEILA_FG_COPY_SETS)");
        }
        n
    })
}

fn copy_sets_from(value: Option<&str>) -> usize {
    let Some(text) = value.map(str::trim).filter(|t| !t.is_empty()) else { return 1 };
    match text.parse::<usize>() {
        Ok(n) if (1..=8).contains(&n) => n,
        _ => 1,
    }
}

fn next_copy_index(len: usize, next: &mut usize, limit: usize) -> usize {
    let at = *next % limit.max(1);
    *next = (at + 1) % limit.max(1);
    debug_assert!(at < len);
    at
}

impl Inputs {
    fn touch(&self, own: &mut OwnTouch) {
        own.private_read(&self.copies.depth);
        own.private_read(&self.copies.vectors);
    }
}

struct Recording {
    inputs: Option<Inputs>,
    shot: Option<crate::frame_warp::Shot>,
    warp_depth: Option<crate::latewarp::Depth>,
    title: usize,
}

static PENDING: Mutex<Vec<(usize, Recording)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

static GENERATED: [AtomicU64; Generator::COUNT] = [const { AtomicU64::new(0) }; Generator::COUNT];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
static FAILED: [AtomicU64; Generator::COUNT] = [const { AtomicU64::new(0) }; Generator::COUNT];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static NOT_CALM: AtomicU64 = AtomicU64::new(0);

fn calm(frame: Option<(&Inputs, Option<&View>)>) -> bool {
    static CALM: Mutex<Option<crate::fgwake::Calm>> = Mutex::new(None);
    if !crate::fgwake::calm_start() {
        return true;
    }
    let look = frame.filter(|(inputs, _)| !inputs.reset).map(|(_, view)| {
        view.map_or(([0.0; 3], [0.0, 1.0, 0.0]), |view| {
            let [_, _, forward, position] = view.axes();
            (position, forward)
        })
    });
    let mut calm = held(&CALM);
    let calm = calm.get_or_insert_default();
    let before = calm.settled();
    let now = calm.frame(look, Instant::now());
    if now && !before {
        tracing::info!(
            "frame generation: the scene is whole, pictures are generated; {} frames as they are for it so far",
            NOT_CALM.load(Relaxed)
        );
    }
    if !now && look.is_some() {
        NOT_CALM.fetch_add(1, Relaxed);
    }
    now
}
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
static FEATURES: [AtomicU64; Generator::COUNT] = [const { AtomicU64::new(0) }; Generator::COUNT];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| {
            crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t);
            crate::residency::set_resource(&host.device, t, crate::residency::Priority::Critical);
        }),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let limit = copy_sets_asked();
    let mut slot = held(&COPIES);
    if slot.sets.first().is_some_and(|c| c.made_for != [depth_key, vectors_key]) {
        slot.sets.clear();
        slot.next = 0;
    }
    if slot.sets.len() >= limit {
        let at = next_copy_index(slot.sets.len(), &mut slot.next, limit);
        return Some(slot.sets[at].clone());
    }
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let subrect_ok = [subrect_can_copy(&depth_desc), subrect_can_copy(&vectors_desc)];
    let made = Arc::new(InputCopies {
        depth: texture(&like(depth_desc), INPUT_REST)?,
        vectors: texture(&like(vectors_desc), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
        subrect_ok,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    slot.sets.push(made.clone());
    slot.next = slot.sets.len() % limit.max(1);
    Some(made)
}

fn subrect_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_FG_SUBRECT_COPY").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame generation: depth and motion vector copies record the frame's subrect only (LEILA_FG_SUBRECT_COPY=1)");
        }
        on
    })
}

fn subrect_can_copy(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1
        && !matches!(
            desc.Format,
            DXGI_FORMAT_D24_UNORM_S8_UINT
                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
                | DXGI_FORMAT_R24G8_TYPELESS
                | DXGI_FORMAT_R32G8X24_TYPELESS
        )
}

fn subrect_box(region: [u32; 2], full: (u64, u32)) -> Option<D3D12_BOX> {
    let width = u64::from(region[0]).min(full.0);
    let height = region[1].min(full.1);
    if width == 0 || height == 0 || (width == full.0 && height == full.1) {
        return None;
    }
    Some(D3D12_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: width.min(u32::MAX as u64) as u32,
        bottom: height,
        back: 1,
    })
}

fn copy_texture(list: &ID3D12GraphicsCommandList, dst: &ID3D12Resource, src: &ID3D12Resource, region: Option<&D3D12_BOX>) {
    let Some(region) = region else {
        unsafe { list.CopyResource(dst, src) };
        return;
    };
    let location = |resource: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    unsafe { list.CopyTextureRegion(&location(dst), 0, 0, 0, &location(src), Some(region)) };
}

pub(crate) const CARD_INPUTS: &str = "layer: frame generation's copies of depth and motion vectors";

pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) -> bool {
    crate::ray_regen::upscaler_named(d);
    let remember_warp = || crate::frame_warp::enabled()
        && remember(list, title_list, None, title_camera(), d);
    if generated_each() == 0 && !(crate::slfg::live() && asked() != 0) && !crate::xefg::latency() {
        return remember_warp();
    }
    let _zone = leila_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth_copy), Some(vectors_copy)) =
        (crate::resource::host_copy(d.depth), crate::resource::host_copy(d.vectors))
    else {
        return remember_warp();
    };
    let (depth, vectors) = (&depth_copy.texture, &vectors_copy.texture);
    let Some(copies) = input_copies(depth, vectors) else { return remember_warp() };
    list.private_use(&copies.depth, true);
    list.private_use(&copies.vectors, true);
    let generator = running();
    let vectors_size = if d.vectors_at_output { d.upscale } else { d.render };
    let subrect = subrect_copy()
        && !crate::slfg::live()
        && !crate::xefg::live()
        && matches!(generator, Some(Generator::Dlss | Generator::Mvfg));
    let depth_used = if matches!(generator, Some(Generator::Mvfg)) { vectors_size } else { d.render };
    let box_of = |index: usize, used: [u32; 2]| -> Option<D3D12_BOX> {
        if !subrect || !copies.subrect_ok[index] {
            return None;
        }
        let (width, height, _) = copies.made_for[index];
        subrect_box(used, (width, height))
    };
    let (depth_box, vectors_box) = (box_of(0, depth_used), box_of(1, vectors_size));
    if depth_box.is_some() || vectors_box.is_some() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                depth = format_args!(
                    "{}x{} of {}x{}",
                    depth_used[0], depth_used[1], copies.made_for[0].0, copies.made_for[0].1
                ),
                motion_vectors = format_args!(
                    "{}x{} of {}x{}",
                    vectors_size[0], vectors_size[1], copies.made_for[1].0, copies.made_for[1].1
                ),
                "frame generation: the copies record the frame's subrect only"
            );
        }
    }
    const COPY_SOURCE: u32 = 0x800;
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    let depth_use = if depth_copy.rest().is_some() { COPY_SOURCE } else { NON_PIXEL_SHADER_RESOURCE };
    let vectors_use = if vectors_copy.rest().is_some() { COPY_SOURCE } else { NON_PIXEL_SHADER_RESOURCE };
    list.uses(d.depth, &depth_copy, depth_use);
    list.uses(d.vectors, &vectors_copy, vectors_use);
    crate::cardzones::own(list, CARD_INPUTS);
    let fallback_for = |title_res: This, ffx_state: u32| -> u32 {
        let legacy = crate::fsr::legacy_state(ffx_state);
        let title_layout = if ffx_state == 0 {
            crate::barriers::LAYOUT_SHADER_RESOURCE
        } else {
            crate::barriers::state_layout(legacy)
        };
        crate::barriers::made_in(title_layout, crate::resource::depth_and_unordered(title_res))
    };
    let (mut to_copy, mut back_from_copy) = crate::barriers::bracket_in_list(
        list,
        &depth_copy,
        fallback_for(d.depth, d.depth_state),
        crate::barriers::ACCESS_COPY_SOURCE,
    );
    let (v_to, v_back) = crate::barriers::bracket_in_list(
        list,
        &vectors_copy,
        fallback_for(d.vectors, d.vectors_state),
        crate::barriers::ACCESS_COPY_SOURCE,
    );
    to_copy.extend(v_to);
    back_from_copy.extend(v_back);
    unsafe {
        crate::barriers::record_textures(&list.list, &to_copy);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        copy_texture(&list.list, &copies.depth, depth, depth_box.as_ref());
        copy_texture(&list.list, &copies.vectors, vectors, vectors_box.as_ref());
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
        crate::barriers::record_textures(&list.list, &back_from_copy);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size,
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: title_camera(),
    };
    let camera = inputs.camera;
    remember(list, title_list, Some(inputs), camera, d)
}

fn warp_depth_wanted(wants_nvidia: bool, strength: f32, shot: bool, reset: bool) -> bool {
    wants_nvidia && strength > 0.0 && shot && !reset
}

fn remember(list: &HostList, title_list: This, inputs: Option<Inputs>, camera: Option<Camera>, d: &Dispatched) -> bool {
    let (shot, warp_depth) = if crate::frame_warp::enabled() {
        camera.and_then(|c| View::of_dispatch(&c, d.planes, d.fov, d.depth_inverted)).map(|view| {
            let shot = crate::frame_warp::capture(view.axes(), view.fov, view.aspect, d.reset);
            let depth = if warp_depth_wanted(
                crate::frame_warp::wants_nvidia(),
                crate::frame_warp::strength(),
                shot.is_some(),
                d.reset,
            ) {
                crate::latewarp::capture_depth(list, d.depth, crate::latewarp::Geometry {
                    render: d.render,
                    upscale: d.upscale,
                    to_clip: single(&view.to_clip),
                    inverted: d.depth_inverted,
                    upscaler_jitter: d.jitter,
                })
            } else {
                None
            };
            (shot, depth)
        }).unwrap_or_default()
    } else {
        (None, None)
    };
    if crate::frame_warp::wants_nvidia() && shot.is_none() {
        crate::latewarp::NO_CAMERA.mark();
    }
    let used_compute = warp_depth.as_ref().is_some_and(crate::latewarp::Depth::uses_compute);
    let key = crate::list::submitted_as(title_list) as usize;
    let mut pending = held(&PENDING);
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, Recording { inputs, shot, warp_depth, title: title_list as usize }));
    PENDING_ANY.store(true, Relaxed);
    used_compute
}

fn take_pending<T>(pending: &mut Vec<(usize, T)>, list: usize) -> Option<T> {
    let index = pending.iter().position(|(key, _)| *key == list)?;
    Some(pending.remove(index).1)
}

pub(crate) fn discard_recording(list: This) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    discard_pending(&mut pending, list as usize, |recording| recording.title);
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

fn discard_pending<T>(pending: &mut Vec<(usize, T)>, key: usize, title: impl Fn(&T) -> usize) -> bool {
    let before = pending.len();
    pending.retain(|(stored, recording)| *stored != key && title(recording) != key);
    before != pending.len()
}

pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(recording) = take_pending(&mut pending, list as usize) {
            if crate::frame_warp::enabled() {
                crate::frame_warp::submitted(recording.shot, recording.warp_depth);
            }
            let Some(mut inputs) = recording.inputs else { continue };
            let mut submitted = held(&SUBMITTED);
            inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

#[cfg(test)]
#[test]
fn warp_depth_is_not_captured_for_reset_or_disabled_frames() {
    assert!(warp_depth_wanted(true, 1.0, true, false));
    assert!(!warp_depth_wanted(true, 1.0, true, true));
    assert!(!warp_depth_wanted(true, 0.0, true, false));
    assert!(!warp_depth_wanted(false, 1.0, true, false));
    assert!(!warp_depth_wanted(true, 1.0, false, false));
}

#[cfg(test)]
#[test]
fn a_discarded_recording_has_no_inputs_when_its_list_is_reused() {
    let mut pending = vec![(1, "discarded recording"), (2, "another list")];
    assert_eq!(take_pending(&mut pending, 1), Some("discarded recording"));
    assert_eq!(take_pending(&mut pending, 1), None);
    assert_eq!(take_pending(&mut pending, 2), Some("another list"));
}

#[cfg(test)]
#[test]
fn a_discarded_title_list_drops_its_recording_by_key_or_by_title_list() {
    let mut pending = vec![(100, 10), (20, 11), (30, 30)];
    assert!(discard_pending(&mut pending, 10, |title| *title));
    assert_eq!(pending, vec![(20, 11), (30, 30)]);
    assert!(discard_pending(&mut pending, 20, |title| *title));
    assert_eq!(pending, vec![(30, 30)]);
    assert!(discard_pending(&mut pending, 30, |title| *title));
    assert!(pending.is_empty());
    assert!(!discard_pending(&mut pending, 30, |title| *title));
}

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

#[derive(Clone, Copy)]
struct View {
    to_world: M4,
    from_world: M4,
    to_clip: M4,
    from_clip: M4,
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl View {
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        View::of_dispatch(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    fn of_dispatch(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
    zones: crate::cardzones::OwnerLanded,
}

struct Beside {
    queue: ID3D12CommandQueue,
    ready: ID3D12Fence,
    lists: Vec<OwnList>,
    off: bool,
}

impl Beside {
    fn new(host: &Host) -> Option<Beside> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() };
        let made = unsafe {
            (|| -> windows::core::Result<Beside> {
                Ok(Beside {
                    queue: host.device.CreateCommandQueue(&desc)?,
                    ready: host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                    lists: Vec::new(),
                    off: false,
                })
            })()
        };
        made.inspect_err(|e| tracing::warn!(error = %e, "frame generation: no compute queue; on the graphics queue")).ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Apart {
    No,
    Present,
    Compute,
}

fn apart(split: bool, compute: bool) -> Apart {
    match (split, compute) {
        (false, _) => Apart::No,
        (true, true) => Apart::Compute,
        (true, false) => Apart::Present,
    }
}

#[cfg(test)]
#[test]
fn the_generation_goes_apart_only_with_inputs_of_its_own() {
    assert_eq!(apart(false, true), Apart::No);
    assert_eq!(apart(true, true), Apart::Compute);
    assert_eq!(apart(true, false), Apart::Present);
    assert!(!queued());
    assert_eq!(picture_rest(), PICTURE_REST);
}

const CARD_KEPT: &str = "layer: frame generation's copies of the title's picture";
const CARD_SHOWN: &str = "layer: frame generation's pictures into the window";
const CARD_SMALL_PLANE: &str = "layer: frame generation's interface plane made smaller";

fn ran_in_order(sent: impl Iterator<Item = u64>, finished: u64) -> Vec<usize> {
    let mut ran: Vec<(u64, usize)> = sent
        .enumerate()
        .filter(|&(_, sent)| sent != 0 && sent <= finished)
        .map(|(place, sent)| (sent, place))
        .collect();
    ran.sort_unstable();
    ran.into_iter().map(|(_, place)| place).collect()
}

struct Pictures {
    kept: ID3D12Resource,
    scene: OnceLock<Option<ID3D12Resource>>,
    guides: OnceLock<Option<[ID3D12Resource; 2]>>,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    over_for: Vec<(u64, u32, i32)>,
    over_small: Vec<Option<[u32; 2]>>,
}

impl Pictures {
    fn touch(&self, own: &mut OwnTouch, write: bool) {
        let mut each = |resource: &ID3D12Resource| {
            if write {
                own.private_write(resource);
            } else {
                own.private_read(resource);
            }
        };
        each(&self.kept);
        if let Some(Some(scene)) = self.scene.get() {
            each(scene);
        }
        for resource in &self.generated {
            each(resource);
        }
        for (resource, _) in &self.over {
            each(resource);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    picture: (u32, u32, i32),
    render: [u32; 2],
    flags: u32,
    outer: bool,
}

struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(crate::fsrfg::Context, Option<Box<Mutex<crate::fsrmulti::Outer>>>),
    Mvfg(crate::mvfg::Context),
}

struct NgxFeature {
    handle: usize,
    params: usize,
}

impl Drop for NgxFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

impl Shown {
    fn fraction(self, generated: usize) -> f32 {
        match self {
            Self::Generated(i) => (i + 1) as f32 / (generated + 1) as f32,
            Self::Kept => 1.0,
        }
    }
}

#[test]
fn warp_tracks_the_actual_picture_even_after_drops() {
    for generated in 1..=MOST_GENERATED as usize {
        assert_eq!(Shown::Kept.fraction(generated), 1.0);
        for i in 0..generated {
            let t = Shown::Generated(i).fraction(generated);
            assert!((t * (generated + 1) as f32 - (i + 1) as f32).abs() < 1e-6);
        }
    }
}

fn take_due(waiting: &mut VecDeque<(Instant, Shown)>, now: Instant) -> Option<(Shown, u64)> {
    let mut skipped = 0;
    while let Some(&(at, shown)) = waiting.front() {
        if at > now { break; }
        waiting.pop_front();
        if shown == Shown::Kept || waiting.front().is_none_or(|&(next, _)| next > now) {
            return Some((shown, skipped));
        }
        skipped += 1;
    }
    None
}

fn anchor_deadlines(waiting: &mut VecDeque<(Instant, Shown)>, start: Instant, shift: Duration, even: bool) {
    let n = waiting.len() as u32;
    if n >= 3 && !even {
        let last = waiting.back().unwrap().0;
        let first = (start + shift).min(last);
        let span = last.saturating_duration_since(first);
        for (i, (at, _)) in waiting.iter_mut().enumerate() {
            *at = first + span * (i as u32 + 1) / n;
        }
    } else {
        for (at, _) in waiting {
            *at += shift;
        }
    }
}

#[cfg(test)]
#[test]
fn four_x_anchor_preserves_the_title_deadline() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let times = |q: &VecDeque<(Instant, Shown)>| q.iter().map(|(at, _)| *at).collect::<Vec<_>>();
    let mut pending = VecDeque::from([
        (at(8), Shown::Generated(1)),
        (at(16), Shown::Generated(2)),
        (at(24), Shown::Kept),
    ]);
    anchor_deadlines(&mut pending, start, Duration::from_millis(6), false);
    assert_eq!(times(&pending), [at(12), at(18), at(24)]);

    let mut five_x = VecDeque::from([
        (at(10), Shown::Generated(1)),
        (at(20), Shown::Generated(2)),
        (at(30), Shown::Generated(3)),
        (at(40), Shown::Kept),
    ]);
    anchor_deadlines(&mut five_x, start, Duration::from_millis(8), false);
    assert_eq!(times(&five_x), [at(16), at(24), at(32), at(40)]);
    let mut six_x = VecDeque::from([
        (at(8), Shown::Generated(1)),
        (at(16), Shown::Generated(2)),
        (at(24), Shown::Generated(3)),
        (at(32), Shown::Generated(4)),
        (at(40), Shown::Kept),
    ]);
    anchor_deadlines(&mut six_x, start, Duration::from_millis(5), false);
    assert_eq!(times(&six_x), [at(12), at(19), at(26), at(33), at(40)]);

    let mut two_x = VecDeque::from([(at(16), Shown::Kept)]);
    anchor_deadlines(&mut two_x, start, Duration::from_millis(6), false);
    assert_eq!(times(&two_x), [at(22)]);
    let mut three_x = VecDeque::from([(at(10), Shown::Generated(1)), (at(20), Shown::Kept)]);
    anchor_deadlines(&mut three_x, start, Duration::from_millis(6), false);
    assert_eq!(times(&three_x), [at(16), at(26)]);

    let mut late = VecDeque::from([
        (at(8), Shown::Generated(1)),
        (at(16), Shown::Generated(2)),
        (at(24), Shown::Kept),
    ]);
    anchor_deadlines(&mut late, start, Duration::from_millis(30), false);
    assert_eq!(times(&late), [at(24), at(24), at(24)]);
    assert!(take_due(&mut late, at(24)) == Some((Shown::Kept, 2)));
    assert!(late.is_empty());
}

#[cfg(test)]
#[test]
fn every_count_is_shown_at_even_steps_with_even_steps_asked_for() {
    let (interval, took) = (Duration::from_millis(40), Duration::from_millis(5));
    let gaps = |each: u32, even: bool| {
        let start = Instant::now();
        let step = interval / (each + 1);
        let shift = made_shift(took, true, step, false).min(anchor_wait_cap(interval, each));
        let mut waiting: VecDeque<_> = (1..each).map(|k| (start + step * k, Shown::Generated(k as usize))).collect();
        waiting.push_back((start + step * each, Shown::Kept));
        anchor_deadlines(&mut waiting, start, shift, even);
        let mut at = vec![start + took];
        at.extend(waiting.iter().map(|(at, _)| *at));
        at.push(start + interval + took);
        at.windows(2).map(|w| (w[1] - w[0]).as_secs_f64() * 1000.0).collect::<Vec<_>>()
    };
    for each in 1..=5u32 {
        let step = 40.0 / f64::from(each + 1);
        assert!(gaps(each, true).iter().all(|g| (g - step).abs() < 0.01), "{}x", each + 1);
        let last = *gaps(each, false).last().unwrap();
        assert!(if each < 3 { (last - step).abs() < 0.01 } else { (last - step - 5.0).abs() < 0.01 }, "{}x: {last}", each + 1);
    }
}

#[cfg(test)]
#[test]
fn every_asked_count_reaches_its_generator() {
    for generator in Generator::ALL {
        for asked in 0..=MOST_GENERATED {
            for most in 1..=MOST_GENERATED {
                let got = within(generator, asked, most);
                match (generator, asked, most) {
                    (Generator::Fsr, 0, _) => assert_eq!(got, 0),
                    (Generator::Fsr, 3.., 3..) => assert_eq!(got, 3),
                    (Generator::Fsr, ..) => assert_eq!(got, 1),
                    _ => assert_eq!(got, asked.min(most)),
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn four_x_wake_past_the_cap_keeps_the_title_deadline() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let most = anchor_wait_cap(Duration::from_millis(32), 3);
    assert_eq!(most, Duration::from_millis(7));
    let took = Duration::from_millis(25);
    let mut pending = VecDeque::from([
        (at(8), Shown::Generated(1)),
        (at(16), Shown::Generated(2)),
        (at(24), Shown::Kept),
    ]);
    anchor_deadlines(&mut pending, start, took.min(most), false);
    assert_eq!(pending.back().map(|&(at, _)| at), Some(at(24)));
    assert!(take_due(&mut pending, start + took) == Some((Shown::Kept, 2)));
    assert!(pending.is_empty());
}

#[cfg(test)]
#[test]
fn late_pacer_skips_only_superseded_generated_pictures() {
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    let batch = || VecDeque::from([(at(8), Shown::Generated(1)), (at(16), Shown::Generated(2)), (at(24), Shown::Kept)]);
    let mut q = batch();
    assert!(take_due(&mut q, at(7)).is_none());
    for (ms, want) in [(8, Shown::Generated(1)), (16, Shown::Generated(2)), (24, Shown::Kept)] {
        assert!(take_due(&mut q, at(ms)) == Some((want, 0)));
    }
    let mut q = batch();
    assert!(take_due(&mut q, at(17)) == Some((Shown::Generated(2), 1)));
    assert!(take_due(&mut q, at(24)) == Some((Shown::Kept, 0)));
    let mut q = batch();
    assert!(take_due(&mut q, at(40)) == Some((Shown::Kept, 2)));
    assert!(q.is_empty());
}

#[cfg(test)]
mod half_step_pacing_tests {
    use super::{Shown, anchor_deadlines, anchor_wait_cap, made_shift};
    use std::collections::VecDeque;
    use std::time::{Duration, Instant};

    #[test]
    fn made_shift_keeps_the_title_picture_half_a_step_from_the_next_frame() {
        let ms = Duration::from_millis;
        assert_eq!(made_shift(ms(3), true, ms(16), true), ms(3));
        assert_eq!(made_shift(ms(7), true, ms(16), true), ms(7));
        assert_eq!(made_shift(ms(8), true, ms(16), true), Duration::ZERO);
        assert_eq!(made_shift(ms(15), true, ms(16), true), Duration::ZERO);
        assert_eq!(made_shift(ms(8), false, ms(16), true), Duration::ZERO);
        assert_eq!(made_shift(ms(15), true, ms(16), false), ms(15));
        assert_eq!(made_shift(ms(8), false, ms(16), false), ms(8));
    }

    #[test]
    fn half_step_keeps_kept_at_least_half_a_step_before_the_next_present() {
        let start = Instant::now();
        for interval in [16_667u64, 33_333, 66_667].map(Duration::from_micros) {
            for each in 1..=3u32 {
                let step = interval / (each + 1);
                let most = anchor_wait_cap(interval, each);
                for took in (0..=interval.as_micros() as u64).step_by(250).map(Duration::from_micros) {
                    for made in [false, true] {
                        let mut waiting: VecDeque<(Instant, Shown)> = VecDeque::new();
                        for k in 1..each {
                            waiting.push_back((start + step * k, Shown::Generated(k as usize)));
                        }
                        waiting.push_back((start + step * each, Shown::Kept));
                        let shift = made_shift(took, made, step, true).min(most);
                        anchor_deadlines(&mut waiting, start, shift, false);
                        let kept = waiting.back().unwrap().0;
                        assert!(
                            kept + step / 2 <= start + interval,
                            "interval={interval:?} each={each} took={took:?} made={made}: Kept {kept:?} less than half a step before the next present"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn without_half_step_a_deep_queue_can_crowd_the_next_present() {
        let start = Instant::now();
        let interval = Duration::from_micros(16_667);
        let each = 1u32;
        let step = interval / (each + 1);
        let most = anchor_wait_cap(interval, each);
        let took = Duration::from_millis(10);
        let mut waiting: VecDeque<(Instant, Shown)> = VecDeque::new();
        waiting.push_back((start + step * each, Shown::Kept));
        anchor_deadlines(&mut waiting, start, made_shift(took, true, step, false).min(most), false);
        assert!(waiting.back().unwrap().0 + step / 2 > start + interval);
    }
}

struct OnPresentQueue {
    fence: ID3D12Fence,
    sent: u64,
    owed: Owed,
    lists: Vec<OwnList>,
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    sets: [Option<Arc<Pictures>>; 2],
    read: [u64; 2],
    frame: u64,
    waiting: VecDeque<Waiting>,
    first_sent: Option<(u64, Instant)>,
    last_sent: Option<Instant>,
    made: Option<(u64, Instant)>,
}

struct Waiting {
    at: Option<Instant>,
    shown: Shown,
    pictures: Arc<Pictures>,
    set: usize,
    made_by: u64,
    frame: u64,
    place: u32,
    of: u32,
}

impl OnPresentQueue {
    fn new(host: &Host) -> Option<OnPresentQueue> {
        if crate::present_queue::fallback_forced() {
            return None;
        }
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(OnPresentQueue {
            fence,
            sent: 0,
            owed: Owed::default(),
            lists: Vec::new(),
            retiring: Vec::new(),
            sets: [None, None],
            read: [0, 0],
            frame: 0,
            waiting: VecDeque::new(),
            first_sent: None,
            last_sent: None,
            made: None,
        })
    }

    fn set(&self) -> usize {
        (self.frame % 2) as usize
    }

    fn settle_owed(&mut self) -> bool {
        let Some(present) = crate::present_queue::get() else { return !self.owed.0 };
        self.owed.settle(&mut self.sent, |value| unsafe { present.queue().Signal(&self.fence, value) })
    }
}

#[derive(Clone, Copy, Default)]
struct Owed(bool);

impl Owed {
    fn behind(self, sent: u64) -> u64 {
        sent + u64::from(self.0)
    }

    fn settle(&mut self, sent: &mut u64, signal: impl FnOnce(u64) -> windows::core::Result<()>) -> bool {
        if self.0 && signal(*sent + 1).is_ok() {
            *sent += 1;
            self.0 = false;
        }
        !self.0
    }

    fn signal_behind(&mut self, sent: &mut u64, signal: impl FnOnce(u64) -> windows::core::Result<()>) -> Tried {
        match signal(*sent + 1) {
            Ok(()) => {
                *sent += 1;
                Tried::Sent(*sent)
            }
            Err(e) => {
                self.0 = true;
                tracing::warn!(error = %e, "frame generation: no signal behind a list of ours; no other is sent on its queue until it has one");
                Tried::Unsignalled
            }
        }
    }
}

fn let_go_finished(retiring: &mut Vec<(u64, Box<dyn std::any::Any + Send>)>, finished: u64) {
    retiring.retain(|(value, _)| *value > finished);
}

fn kept_for_show(
    sent: bool,
    (last, owed): (u64, Owed),
    set: usize,
    read: &mut [u64; 2],
    retiring: &mut Vec<(u64, Box<dyn std::any::Any + Send>)>,
    things: impl IntoIterator<Item = Box<dyn std::any::Any + Send>>,
) {
    let behind = owed.behind(last);
    retiring.extend(things.into_iter().map(|thing| (behind, thing)));
    if sent || owed.0 {
        read[set] = behind;
    }
}

#[cfg(test)]
#[test]
fn a_show_list_whose_signal_fails_keeps_what_it_reads_and_its_set_past_the_fence_before() {
    use windows::Win32::Foundation::E_FAIL;
    let (mut sent, mut owed, mut read) = (7, Owed::default(), [3, 7]);
    let mut retiring: Vec<(u64, Box<dyn std::any::Any + Send>)> = Vec::new();
    let tried = owed.signal_behind(&mut sent, |value| {
        assert_eq!(value, 8);
        Err(E_FAIL.into())
    });
    assert_eq!(tried, Tried::Unsignalled);
    assert_eq!(sent, 7);
    kept_for_show(
        matches!(tried, Tried::Sent(_)),
        (sent, owed),
        0,
        &mut read,
        &mut retiring,
        [Box::new("picture") as Box<dyn std::any::Any + Send>, Box::new("panel")],
    );
    let_go_finished(&mut retiring, 7);
    assert_eq!(retiring.len(), 2);
    assert_eq!(read, [8, 7]);
    assert!(!has_run(7, sent, owed));
    assert!(!owed.settle(&mut sent, |_| Err(E_FAIL.into())));
    assert!(owed.settle(&mut sent, |value| {
        assert_eq!(value, 8);
        Ok(())
    }));
    assert_eq!(read[0], sent);
    let_go_finished(&mut retiring, 7);
    assert_eq!(retiring.len(), 2);
    let_go_finished(&mut retiring, 8);
    assert!(retiring.is_empty());
    let mut read = [3, 7];
    kept_for_show(false, (sent, Owed::default()), 0, &mut read, &mut Vec::new(), []);
    assert_eq!(read, [3, 7]);
}

#[cfg(test)]
#[test]
fn a_list_sent_without_its_signal_is_owed_one_until_it_is_sent() {
    use windows::Win32::Foundation::E_FAIL;
    let (mut owed, mut sent) = (Owed::default(), 4);
    assert_eq!(owed.behind(sent), 4);
    assert!(owed.settle(&mut sent, |_| panic!("no signal is owed")));
    owed = Owed(true);
    assert_eq!(owed.behind(sent), 5);
    assert!(!has_run(4, sent, owed));
    assert!(!owed.settle(&mut sent, |_| Err(E_FAIL.into())));
    assert_eq!((sent, owed.behind(sent)), (4, 5));
    assert!(owed.settle(&mut sent, |value| {
        assert_eq!(value, 5);
        Ok(())
    }));
    assert_eq!((sent, owed.behind(sent)), (5, 5));
    assert!(!has_run(4, sent, owed));
    assert!(has_run(5, sent, owed));
    assert!(has_run(u64::MAX, sent, Owed(true)));
}

fn has_run(completed: u64, sent: u64, owed: Owed) -> bool {
    completed == u64::MAX || (!owed.0 && completed >= sent)
}

fn wait_run(fence: &ID3D12Fence, sent: u64, owed: Owed, patience: Duration) -> bool {
    let until = Instant::now() + patience;
    loop {
        if has_run(unsafe { fence.GetCompletedValue() }, sent, owed) {
            return true;
        }
        if owed.0 || Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_micros(200));
    }
}

const RUN_WAIT: Duration = Duration::from_secs(2);

static UNFINISHED: Mutex<Vec<Presenting>> = Mutex::new(Vec::new());

fn earlier_ran(host: &Host) -> bool {
    let mut unfinished = held(&UNFINISHED);
    unfinished.retain_mut(|p| {
        let ran = p.ran(host, Duration::ZERO);
        if ran {
            p.land();
        }
        !ran
    });
    unfinished.is_empty()
}

enum Next {
    Idle,
    Again,
    At(Instant),
    Made(u64, u64),
}

fn queued() -> bool {
    crate::present_queue::get().is_some()
}

struct Presenting {
    on_queue: Option<OnPresentQueue>,
    ready: Option<ID3D12Fence>,
    generation: Vec<OwnList>,
    beside: Option<Beside>,
    last_on_present: bool,
    last_beside: bool,
    swap_chain: IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    sent: u64,
    owed: Owed,
    lists: Vec<OwnList>,
    pictures: Option<Arc<Pictures>>,
    warp: [Option<crate::frame_warp::PresentFrame>; 2],
    graphics_warp_used: bool,
    feature: Option<Arc<Feature>>,
    refused: Option<Made>,
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    waiting: VecDeque<(Instant, Shown)>,
    last: Option<Instant>,
    interval: Duration,
    earlier: Option<View>,
    anew: bool,
    step: Duration,
    failures: u32,
    anchor: Option<(u64, Instant)>,
}

unsafe impl Send for Presenting {}
unsafe impl Send for NgxFeature {}
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

static WAITING: Condvar = Condvar::new();

fn can_split_fsr(enabled: bool, guides: bool, hudless: bool, scene: bool) -> bool {
    enabled && guides && (!hudless || scene)
}

#[cfg(test)]
#[test]
fn offload_never_reads_an_unprotected_input_ring() {
    assert!(can_split_fsr(true, true, false, false));
    assert!(can_split_fsr(true, true, true, true));
    assert!(!can_split_fsr(false, true, true, true));
    assert!(!can_split_fsr(true, false, true, true));
    assert!(!can_split_fsr(true, true, true, false));
}

impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        let on_queue = crate::present_queue::get().and_then(|_| {
            let side = OnPresentQueue::new(host);
            if side.is_none() {
                tracing::warn!(
                    "frame generation: its pictures are put into the swap chain on the graphics queue, not on the present queue (no fence for it)"
                );
            }
            side
        });
        let ready = on_queue.as_ref().filter(|_| {
            let value = std::env::var("LEILA_FG_OFFLOAD").ok();
            on_present_from(value.as_deref(), || leila_core::switch::on("LEILA_FG_OFFLOAD"))
        }).and_then(|_| {
            unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()
        });
        let beside = on_queue.as_ref().filter(|_| beside_wanted()).and_then(|_| Beside::new(host));
        Some(Presenting {
            ready,
            generation: Vec::new(),
            beside,
            last_on_present: false,
            last_beside: false,
            on_queue,
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            owed: Owed::default(),
            lists: Vec::new(),
            pictures: None,
            warp: [const { None }; 2],
            graphics_warp_used: false,
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            anchor: None,
        })
    }

    fn land(&mut self) {
        if !crate::cardzones::times() {
            return;
        }
        let finished = unsafe { self.fence.GetCompletedValue() };
        for place in ran_in_order(self.lists.iter().map(|l| l.sent), finished) {
            self.lists[place].zones.landed();
        }
    }

    fn run(
        &mut self,
        host: &Host,
        name: &'static str,
        split: Apart,
        record: impl FnOnce(&ID3D12GraphicsCommandList, &crate::cardzones::OwnerLanded, Option<&ID3D12GraphicsCommandList>) -> OwnTouch,
    ) -> bool {
        if !self.settle_owed(host) {
            return false;
        }
        let finished = unsafe { self.fence.GetCompletedValue() };
        let_go_finished(&mut self.retiring, finished);
        self.land();
        let Some(index) = free_list(host, &mut self.lists, finished) else { return false };
        if self.last_on_present && finished < self.sent
            && crate::present_queue::Graphics::wait(host, &self.fence, self.sent).is_err()
        {
            return false;
        }
        let second = match split {
            Apart::No => None,
            Apart::Present => {
                let Some(i) = free_list(host, &mut self.generation, finished) else { return false };
                Some(i)
            }
            Apart::Compute => {
                let Some(beside) = self.beside.as_mut() else { return false };
                let kind = D3D12_COMMAND_LIST_TYPE_COMPUTE;
                let Some(i) = free_list_of(host, &mut beside.lists, finished, kind) else { return false };
                Some(i)
            }
        };
        let pool = match &self.beside {
            Some(beside) if split == Apart::Compute => &beside.lists,
            _ => &self.generation,
        };
        let own = &mut self.lists[index];
        let mut touch = OwnTouch::default();
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                own.zones.begin(&own.list, name);
                let tail = second.map(|i| &pool[i]);
                if let Some(tail) = tail {
                    tail.allocator.Reset()?;
                    tail.list.Reset(&tail.allocator, None)?;
                }
                touch = record(&own.list, &own.zones, tail.map(|l| &l.list));
                if let Some(tail) = tail {
                    tail.list.Close()?;
                }
                own.zones.close(host, &own.list);
                own.list.Close()
            })()
        };
        let legacy = !queued() && !self.graphics_warp_used;
        let submitted = recorded.map(|()| {
            self.last_on_present = false;
            self.last_beside = false;
            let value = self.sent + 1;
            let Some(i) = second else {
                return host.run_own_touch(&own.list, &self.fence, value, &touch);
            };
            if let (Apart::Compute, Some(beside)) = (split, &self.beside) {
                let closed = pool[i].list.cast::<ID3D12CommandList>()?;
                host.run_own_touch(&own.list, &beside.ready, value, &touch)?;
                unsafe {
                    beside.queue.Wait(&beside.ready, value)?;
                    beside.queue.ExecuteCommandLists(&[Some(closed)]);
                    self.last_on_present = true;
                    self.last_beside = true;
                    MADE_BESIDE.fetch_add(1, Relaxed);
                    return beside.queue.Signal(&self.fence, value);
                }
            }
            let ready = self.ready.as_ref().expect("split requires a handoff fence");
            let queue = crate::present_queue::get().expect("split requires the present queue").queue();
            let tail = &pool[i].list;
            let closed = tail.cast::<ID3D12CommandList>()?;
            host.run_own_touch(&own.list, ready, value, &touch)?;
            unsafe {
                if queue.Wait(ready, value).is_err() {
                    return host.run_own(tail, &self.fence, value);
                }
                queue.ExecuteCommandLists(&[Some(closed)]);
                self.last_on_present = true;
                queue.Signal(&self.fence, value)
            }
        });
        let tried = match submitted {
            Ok(Ok(())) => {
                self.sent += 1;
                Tried::Sent(self.sent)
            }
            Err(e) => {
                own.zones.not_sent();
                let (tried, owed) = failed_send(false);
                if owed {
                    self.owed = Owed(true);
                }
                tracing::warn!(error = %e, "frame generation: a list of ours was not recorded; it is dropped");
                tried
            }
            Ok(Err(e)) => {
                own.zones.not_sent();
                let (tried, owed) = failed_send(true);
                if owed {
                    self.owed = Owed(true);
                }
                tracing::warn!(error = %e, "frame generation: a list of ours has no signal behind it; no other is sent until it has one");
                tried
            }
        };
        if let Some(i) = second {
            match self.beside.as_mut() {
                Some(beside) if split == Apart::Compute => settle(&mut beside.lists, i, tried, |l| &mut l.sent),
                _ => settle(&mut self.generation, i, tried, |l| &mut l.sent),
            }
        }
        settle(&mut self.lists, index, tried, |l| &mut l.sent);
        if legacy && !matches!(tried, Tried::Sent(_)) {
            return false;
        }
        matches!(tried, Tried::Sent(_))
    }

    fn run_on_present_queue(&mut self, host: &Host, made_by: u64, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        let Some(present) = crate::present_queue::get() else { return false };
        let made_on = self.fence.clone();
        let Some(side) = self.on_queue.as_mut() else { return false };
        if !side.settle_owed() {
            return false;
        }
        let finished = unsafe { side.fence.GetCompletedValue() };
        let_go_finished(&mut side.retiring, finished);
        let Some(index) = free_list(host, &mut side.lists, finished) else { return false };
        let own = &mut side.lists[index];
        let queue = present.queue();
        let recorded = unsafe {
            (|| -> windows::core::Result<ID3D12CommandList> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()?;
                queue.Wait(&made_on, made_by)?;
                own.list.cast()
            })()
        };
        let tried = match recorded {
            Ok(closed) => {
                unsafe { queue.ExecuteCommandLists(&[Some(closed)]) };
                side.owed.signal_behind(&mut side.sent, |value| unsafe { queue.Signal(&side.fence, value) })
            }
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not run on the present queue; it is dropped");
                Tried::Unsent
            }
        };
        settle(&mut side.lists, index, tried, |l| &mut l.sent);
        matches!(tried, Tried::Sent(_))
    }

    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.owed.behind(self.sent), thing));
    }

    fn settle_owed(&mut self, host: &Host) -> bool {
        self.owed.settle(&mut self.sent, |value| {
            if let (true, Some(beside)) = (self.last_beside, &self.beside) {
                unsafe { beside.queue.Signal(&self.fence, value) }
            } else if self.last_on_present {
                unsafe { crate::present_queue::get().unwrap().queue().Signal(&self.fence, value) }
            } else {
                crate::present_queue::Graphics::signal(host, &self.fence, value)
            }
        })
    }

    fn show(&mut self, host: &Host, shown: Shown) {
        let Some(pictures) = self.pictures.clone() else { return };
        self.show_from(host, &pictures, shown, None);
    }

    fn show_from(&mut self, host: &Host, pictures: &Arc<Pictures>, shown: Shown, on_queue: Option<(u64, usize)>) {
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        let buffer = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(buffer) = buffer else { return };
        let staged = match (on_queue, crate::present_queue::get()) {
            (None, Some(own)) if self.on_queue.is_none() => {
                if !own.before_copy(host) {
                    return;
                }
                let Some(staging) = own.staging(&host.device, &buffer) else { return };
                Some(staging)
            }
            _ => None,
        };
        let back = staged.clone().unwrap_or_else(|| buffer.clone());
        let (size, format) = self.window;
        let warp = self.warp[on_queue.map_or(0, |(_, set)| set)].as_ref().and_then(|frame| {
            let (pose, mut draw, nvidia) = frame.prepare(&host.device, format, shown.fraction(pictures.generated.len()))?;
            if !nvidia && shown == Shown::Kept {
                draw.keep_hud(frame.hudless.as_ref(), None);
            } else if !nvidia && crate::frame_warp::still_interface() {
                draw.keep_hud(frame.hudless.as_ref(), Some(&pictures.kept));
            }
            Some((frame.clone(), pose, draw, nvidia))
        });
        let whole = warp.is_none() && [pictures.made_for.0, pictures.made_for.1] == size
            && !crate::planes::exposure_active()
            && crate::planes::aspect_viewport(size).is_none();
        self.graphics_warp_used |= warp.is_some() && on_queue.is_none();
        let mut panel = None;
        let mut latewarp = None;
        let mut record = |list: &ID3D12GraphicsCommandList| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        let viewed = DXGI_FORMAT(pictures.made_for.2);
                        let mut picture = source;
                        if let Some((frame, pose, _, true)) = &warp {
                            let hudless = if shown == Shown::Kept { frame.hudless.as_ref() } else { None };
                            latewarp = frame.depth.as_ref().and_then(|depth| crate::latewarp::record(
                                host, list, depth, pose, crate::latewarp::Picture {
                                    colour: source, format: viewed, rest: Some(picture_rest()),
                                    present_queue: on_queue.is_some(),
                                    separate_hud: !pictures.over.is_empty(), hudless,
                                },
                            ));
                            if let Some(output) = latewarp.as_ref().and_then(crate::latewarp::Evaluation::output) {
                                picture = output;
                            }
                        }
                        crate::planes::record(host, list, &back, size, format, picture, viewed, false, warp.as_ref().map(|(_, _, draw, _)| draw));
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true, None);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
            let mut own = OwnTouch::default();
            pictures.touch(&mut own, false);
            if let Some((frame, _, _, _)) = &warp {
                if let Some(depth) = &frame.depth {
                    depth.touch_read(&mut own);
                }
                if let Some(hudless) = &frame.hudless {
                    own.private_read(hudless);
                }
            }
            if let Some(run) = &latewarp {
                run.touch(&mut own);
            }
            own
        };
        let ran = match on_queue {
            None => self.run(host, CARD_SHOWN, Apart::No, |list, _, _| record(list)),
            Some((made_by, _)) => self.run_on_present_queue(host, made_by, |list| {
                let _ = record(list);
            }),
        };
        if ran {
            let generated = matches!(shown, Shown::Generated(_));
            if let Some(latewarp) = latewarp.as_mut() { latewarp.sent(generated); }
            if matches!(warp, Some((_, _, _, false))) { crate::frame_warp::drawn(generated); }
        }
        match (on_queue, self.on_queue.as_mut()) {
            (Some((_, set)), Some(side)) => {
                let things = panel
                    .map(|panel| Box::new(panel) as Box<dyn std::any::Any + Send>)
                    .into_iter()
                    .chain(warp.map(|(_, _, draw, _)| Box::new(draw) as Box<dyn std::any::Any + Send>))
                    .chain(latewarp.map(|run| Box::new(run) as Box<dyn std::any::Any + Send>))
                    .chain([Box::new(pictures.clone()) as Box<dyn std::any::Any + Send>]);
                kept_for_show(ran, (side.sent, side.owed), set, &mut side.read, &mut side.retiring, things);
                if ran {
                    side.last_sent = Some(Instant::now());
                }
            }
            _ => {
                if let Some((_, _, draw, _)) = warp {
                    self.retire(Box::new(draw));
                }
                if let Some(run) = latewarp {
                    self.retire(Box::new(run));
                }
                if let Some(panel) = panel {
                    self.retire(Box::new(panel));
                }
            }
        }
        if ran {
            self.present(host, staged.as_ref().map(|staging| (&buffer, staging)));
        }
    }

    fn let_go(&mut self, host: &Host, before: u64) {
        while let Some(side) = self.on_queue.as_mut()
            && side.waiting.front().is_some_and(|w| w.frame < before)
            && let Some(w) = side.waiting.pop_front()
        {
            match w.shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show_from(host, &w.pictures, Shown::Kept, Some((w.made_by, w.set)));
                }
            }
        }
    }

    fn next_on_queue(&mut self, host: &Host, now: Instant) -> Next {
        let interval = self.interval;
        let made_to = unsafe { self.fence.GetCompletedValue() };
        let Some(side) = self.on_queue.as_mut() else { return Next::Idle };
        let Some(front) = side.waiting.front() else { return Next::Idle };
        let half_step = interval / (2 * (front.of.max(1) + 1));
        let at = front.at.map(|at| side.last_sent.map_or(at, |last| at.max(last + half_step)));
        match at {
            Some(at) if at <= now => {
                let Some(w) = side.waiting.pop_front() else { return Next::Again };
                if w.place == 0 {
                    side.first_sent = Some((w.frame, Instant::now()));
                }
                if w.of != 0 {
                    crate::fgwake::shown(w.frame, (w.place, w.of), at, interval / (w.of + 1), now);
                }
                let _zone = leila_tracy::zone!("frame generation: show a waiting picture");
                self.show_from(host, &w.pictures, w.shown, Some((w.made_by, w.set)));
                Next::Again
            }
            Some(at) => Next::At(at),
            None if made_to < front.made_by => Next::Made(front.made_by, front.frame),
            None => {
                let frame = front.frame;
                let made = side.made.filter(|(f, _)| *f == frame).map_or(now, |(_, t)| t);
                let from = side.first_sent.filter(|(f, _)| *f == frame).map_or(made, |(_, t)| t.max(made));
                for w in side.waiting.iter_mut().filter(|w| w.frame == frame && w.at.is_none()) {
                    w.at = Some(from + interval.mul_f64(f64::from(w.place) / f64::from(w.of + 1)));
                }
                Next::Again
            }
        }
    }

    fn present(&self, host: &Host, staged: Option<(&ID3D12Resource, &ID3D12Resource)>) {
        let _zone = leila_tracy::zone!("frame generation: swap chain Present");
        let turn = crate::present_queue::get().map(|own| own.present());
        if self.on_queue.is_none()
            && let (Some(turn), Some((buffer, staging))) = (&turn, staged)
        {
            turn.copy_to_back(&host.device, host, buffer, staging);
        }
        let called = Instant::now();
        let shown = crate::host::presented(match &turn {
            Some(_) => unsafe { self.swap_chain.Present(0, crate::host::present_flags()) },
            None => host.present_swap_chain(&self.swap_chain),
        });
        crate::cardpace::shown(called.elapsed());
        if shown {
            PRESENTED.fetch_add(1, Relaxed);
        }
        if let Some(turn) = turn {
            turn.presented();
        }
    }

    fn catch_up(&mut self, host: &Host) {
        if self.on_queue.is_some() {
            self.let_go(host, u64::MAX);
            return;
        }
        self.anchor = None;
        while let Some((_, shown)) = self.waiting.pop_front() {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    LATE.fetch_add(1, Relaxed);
                    self.show(host, Shown::Kept);
                }
            }
        }
    }

    fn wait(&mut self, host: &Host) {
        self.settle_owed(host);
        let until = Instant::now() + Duration::from_secs(2);
        while unsafe { self.fence.GetCompletedValue() } < self.sent && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn ran(&mut self, host: &Host, patience: Duration) -> bool {
        let on_queue = self.on_queue.as_mut().is_none_or(|side| {
            side.settle_owed();
            wait_run(&side.fence, side.sent, side.owed, patience)
        });
        self.settle_owed(host);
        wait_run(&self.fence, self.sent, self.owed, patience) && on_queue
    }

    fn pictures_for(
        &mut self,
        host: &Host,
        size: [u32; 2],
        format: DXGI_FORMAT,
        count: usize,
        over: &[Over],
        inputs_like: Option<[(u64, u32, i32); 2]>,
    ) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        let window = self.window.0;
        let sizes: Vec<_> = over_descs
            .iter()
            .zip(over)
            .map(|(desc, plane)| crate::planes::small_plane(&host.device, desc, plane.1, window))
            .collect();
        let over_small: Vec<_> = sizes.iter().map(|size| size.ok()).collect();
        let set = self.on_queue.as_ref().map(OnPresentQueue::set);
        let current = match (set, &self.on_queue) {
            (Some(set), Some(side)) => side.sets[set].as_ref(),
            _ => self.pictures.as_ref(),
        };
        if let Some(p) = current.filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for && p.over_small == over_small)
            .filter(|p| match (inputs_like, p.guides.get()) {
                (Some(like), Some(Some(guides))) => guides.each_ref().map(|g| describe(g).1) == like,
                _ => true,
            })
        {
            return Some(p.clone());
        }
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
        let kept = texture(&desc, picture_rest())?;
        let generated = (0..count).map(|_| texture(&desc, picture_rest())).collect::<Option<Vec<_>>>()?;
        if crate::planes::small_planes() {
            tracing::info!(
                planes = ?over_for,
                output = ?window,
                kept = ?sizes,
                "frame generation: the interface planes over the picture, and the size each is kept in or why it is \
                 copied whole (LEILA_FG_SMALL_PLANE; said when its textures are made)"
            );
        }
        let over = over_descs
            .into_iter()
            .zip(over)
            .zip(&over_small)
            .map(|((mut desc, plane), small)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                if let Some([width, height]) = *small {
                    desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(width),
                        Height: height,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: plane.1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                        ..Default::default()
                    };
                }
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, scene: OnceLock::new(), guides: OnceLock::new(), made_for: key, over_for, over_small });
        match (set, self.on_queue.as_mut()) {
            (Some(set), Some(side)) => {
                if let Some(old) = side.sets[set].replace(made.clone()) {
                    side.retiring.push((side.owed.behind(side.sent), Box::new(old)));
                }
            }
            _ => {
                if let Some(old) = self.pictures.replace(made.clone()) {
                    self.retire(Box::new(old));
                }
            }
        }
        Some(made)
    }
}

fn free_list(host: &Host, lists: &mut Vec<OwnList>, finished: u64) -> Option<usize> {
    free_list_of(host, lists, finished, D3D12_COMMAND_LIST_TYPE_DIRECT)
}

fn free_list_of(
    host: &Host,
    lists: &mut Vec<OwnList>,
    finished: u64,
    kind: D3D12_COMMAND_LIST_TYPE,
) -> Option<usize> {
    free_or_new(lists, finished, |l| &mut l.sent, || {
        let made = unsafe {
            (|| -> windows::core::Result<OwnList> {
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(kind)?;
                let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &allocator, None)?;
                list.Close()?;
                Ok(OwnList { allocator, list, sent: 0, zones: Default::default() })
            })()
        };
        made.inspect_err(|e| tracing::warn!(error = %e, "frame generation: no host list")).ok()
    })
}

pub(crate) fn free_or_new<T>(
    lists: &mut Vec<T>,
    finished: u64,
    sent: impl Fn(&mut T) -> &mut u64,
    new: impl FnOnce() -> Option<T>,
) -> Option<usize> {
    if let Some(i) = lists.iter_mut().position(|l| *sent(l) <= finished) {
        return Some(i);
    }
    lists.push(new()?);
    Some(lists.len() - 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tried {
    Sent(u64),
    Unsent,
    Unsignalled,
}

fn failed_send(recorded: bool) -> (Tried, bool) {
    if recorded { (Tried::Unsignalled, true) } else { (Tried::Unsent, false) }
}

pub(crate) fn settle<T>(lists: &mut Vec<T>, index: usize, tried: Tried, sent: impl Fn(&mut T) -> &mut u64) {
    match tried {
        Tried::Sent(value) => *sent(&mut lists[index]) = value,
        Tried::Unsent => {
            lists.swap_remove(index);
        }
        Tried::Unsignalled => *sent(&mut lists[index]) = u64::MAX,
    }
}

#[cfg(test)]
#[test]
fn a_failed_send_drops_an_unsent_list_and_owes_the_signal_of_one_that_may_have_run() {
    assert_eq!(failed_send(false), (Tried::Unsent, false));
    assert_eq!(failed_send(true), (Tried::Unsignalled, true));
}

#[cfg(test)]
#[test]
fn a_list_whose_recording_failed_is_never_tried_again() {
    fn sent(l: &mut (u32, u64)) -> &mut u64 {
        &mut l.1
    }
    let mut made = 0;
    let mut new = || {
        made += 1;
        Some((made, 0))
    };
    let mut lists = Vec::new();
    let i = free_or_new(&mut lists, 0, sent, &mut new).unwrap();
    settle(&mut lists, i, Tried::Unsent, sent);
    assert!(lists.is_empty());
    let i = free_or_new(&mut lists, 0, sent, &mut new).unwrap();
    assert_eq!(lists[i], (2, 0));
    settle(&mut lists, i, Tried::Sent(1), sent);
    let i = free_or_new(&mut lists, 0, sent, &mut new).unwrap();
    assert_eq!(lists[i], (3, 0));
    settle(&mut lists, i, Tried::Unsignalled, sent);
    assert_eq!(free_or_new(&mut lists, 1, sent, || None), Some(0));
    settle(&mut lists, 0, Tried::Sent(2), sent);
    assert_eq!(free_or_new(&mut lists, 1, sent, || None), None);
    assert_eq!(lists, [(2, 2), (3, u64::MAX)]);
}

fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let _zone = leila_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let of = match made.generator {
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        generator @ (Generator::Fsr | Generator::Ditto) => match crate::fsrfg::Context::make(
            generator.library(),
            [picture.0, picture.1],
            DXGI_FORMAT(picture.2),
            render,
            made.flags,
        ) {
            Ok(context) if made.outer => {
                match crate::fsrmulti::Outer::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags) {
                    Ok(outer) => {
                        tracing::info!(card_memory_mb = outer.memory() / (1 << 20), "FSR frame generation: 4x, experimental");
                        Some(Of::Fsr(context, Some(Box::new(Mutex::new(outer)))))
                    }
                    Err(why) => {
                        crate::fsrmulti::give_up(&why);
                        None
                    }
                }
            }
            Ok(context) => Some(Of::Fsr(context, None)),
            Err(why) => {
                if made.outer {
                    crate::fsrmulti::give_up(&why);
                }
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "{} frame generation: {why}; the title's frames are presented as they are",
                    generator.name()
                );
                None
            }
        },
        Generator::Mvfg => match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => Some(Of::Mvfg(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    "MVFG frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
        Generator::Xess => None,
    };
    memory("right after the frame generation feature is made");
    crate::hitch::note("frame generation feature made", None);
    let of = of?;
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Fsr(context, _) => {
            if made.generator == Generator::Fsr {
                *held(&FSR_RUNS) = Some(context.provider.clone());
            }
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "{} frame generation: context made",
                made.generator.name()
            );
        }
        Of::Mvfg(context) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            card_memory_mb = context.memory / (1 << 20),
            generated_each = generated_each(),
            "MVFG frame generation: context made"
        ),
    }
    Some(Feature { of, made_for: made })
}

fn make_ngx(list: &ID3D12GraphicsCommandList, picture: (u32, u32, i32), render: [u32; 2]) -> Option<NgxFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = %result_text(result), "DLSS frame generation: no parameter map");
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", picture.0);
    map.set_u32(c"Height", picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", render[0]);
    map.set_u32(c"DLSSG.InternalHeight", render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    crate::mfg::try_unlock_loaded_providers();
    let mut handle = std::ptr::null_mut();
    let result = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    crate::mfg::try_unlock_loaded_providers();
    if !succeeded(result) || handle.is_null() {
        unsafe { (ngx.destroy)(params) };
        tracing::error!(
            result = %result_text(result),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        if refused_at_any_size(result) {
            give_up(
                Generator::Dlss,
                format_args!("NGX would not make the feature ({})", result_text(result)),
                || {
                    to_try(
                        Generator::Dlss,
                        crate::dlss::model_folder().is_some(),
                        dlssg_version,
                    )
                },
            );
        }
        return None;
    }
    Some(NgxFeature { handle: handle as usize, params: params as usize })
}

fn refused_at_any_size(result: u32) -> bool {
    matches!(result, 0xBAD0_0001 | 0xBAD0_0004)
}

struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: bool,
    count: u32,
    hudless: Option<&'a ID3D12Resource>,
}

#[derive(Debug, PartialEq)]
struct DlssgScalars {
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
}

fn dlssg_scalars(render: [u32; 2], jitter: [f32; 2], vectors_scale: [f32; 2], pixels: bool) -> DlssgScalars {
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let jitter = if pixels {
        jitter
    } else {
        let (width, height) = (render[0].max(1) as f32, render[1].max(1) as f32);
        [2.0 * jitter[0] / width, -2.0 * jitter[1] / height]
    };
    DlssgScalars { jitter, vectors_scale: vectors_scale.map(scale) }
}

fn jitter_in_pixels() -> bool {
    static PIXELS: OnceLock<bool> = OnceLock::new();
    *PIXELS.get_or_init(|| {
        let on = std::env::var("LEILA_DLSSG_JITTER_PIXELS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("DLSS frame generation: jitter in render pixels (LEILA_DLSSG_JITTER_PIXELS=1)");
        }
        on
    })
}

#[cfg(test)]
#[test]
fn dlssg_jitter_is_the_upscalers_in_render_pixels() {
    let s = dlssg_scalars([2000, 832], [0.5, -0.25], [0.0, 0.0], true);
    assert_eq!(s.jitter, [0.5, -0.25]);
    assert_eq!(s.vectors_scale, [1.0, 1.0]);
    let s = dlssg_scalars([1280, 720], [-0.125, 0.375], [-1280.0, 720.0], true);
    assert_eq!(s, DlssgScalars { jitter: [-0.125, 0.375], vectors_scale: [-1280.0, 720.0] });
}

#[cfg(test)]
#[test]
fn dlssg_jitter_stays_in_clip_space_without_the_switch() {
    let s = dlssg_scalars([2000, 832], [0.5, -0.25], [0.0, 3.0], false);
    assert_eq!(s.jitter, [2.0 * 0.5 / 2000.0, -2.0 * -0.25 / 832.0]);
    assert_eq!(s.vectors_scale, [1.0, 3.0]);
    assert_eq!(dlssg_scalars([0, 0], [0.5, 0.5], [1.0, 1.0], false).jitter, [1.0, -1.0]);
}

#[derive(Default)]
struct ScalarsLog {
    sizes: Option<([u32; 2], [u32; 2])>,
    since: u32,
}

impl ScalarsLog {
    const DETAILED: u32 = 16;

    fn note(&mut self, render: [u32; 2], output: [u32; 2]) -> tracing::Level {
        if self.sizes != Some((render, output)) {
            self.sizes = Some((render, output));
            self.since = 0;
            return tracing::Level::INFO;
        }
        self.since = self.since.saturating_add(1);
        if self.since < Self::DETAILED { tracing::Level::DEBUG } else { tracing::Level::TRACE }
    }
}

static SCALARS_LOG: Mutex<ScalarsLog> = Mutex::new(ScalarsLog { sizes: None, since: 0 });

fn log_scalars(inputs: &Inputs, output: [u32; 2], scalars: &DlssgScalars, index: u32) {
    let level = held(&SCALARS_LOG).note(inputs.render, output);
    macro_rules! say {
        ($lvl:ident, $msg:literal) => {
            tracing::$lvl!(
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                output = format_args!("{}x{}", output[0], output[1]),
                motion_vectors = format_args!("{}x{}", inputs.vectors_size[0], inputs.vectors_size[1]),
                upscaler_jitter = format_args!("{:?} {:?}", inputs.jitter[0], inputs.jitter[1]),
                upscaler_vectors_scale = format_args!("{:?} {:?}", inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter_offset = format_args!("{:?} {:?}", scalars.jitter[0], scalars.jitter[1]),
                mvec_scale = format_args!("{:?} {:?}", scalars.vectors_scale[0], scalars.vectors_scale[1]),
                index,
                $msg
            )
        };
    }
    match level {
        tracing::Level::INFO => say!(
            info,
            "DLSS frame generation: render or output size changed; the jitter and vector scale given to NGX"
        ),
        tracing::Level::DEBUG => {
            say!(debug, "DLSS frame generation: the jitter and vector scale given to NGX")
        }
        _ => say!(trace, "DLSS frame generation: the jitter and vector scale given to NGX"),
    }
}

#[cfg(test)]
#[test]
fn dlssg_scalars_logged_on_size_change() {
    use tracing::Level;
    let mut log = ScalarsLog::default();
    assert_eq!(log.note([1280, 720], [2560, 1440]), Level::INFO);
    for _ in 1..ScalarsLog::DETAILED {
        assert_eq!(log.note([1280, 720], [2560, 1440]), Level::DEBUG);
    }
    assert_eq!(log.note([1280, 720], [2560, 1440]), Level::TRACE);
    assert_eq!(log.note([1152, 648], [2560, 1440]), Level::INFO);
    assert_eq!(log.note([1152, 648], [2560, 1440]), Level::DEBUG);
    assert_eq!(log.note([1152, 648], [3440, 1440]), Level::INFO);
}

fn evaluate(list: &ID3D12GraphicsCommandList, e: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = crate::dlss::ngx() else { return 0xBAD0_0000 };
    let map = Map { params: e.feature.params as *mut Params, layout: ngx.layout };
    let (inputs, view) = (e.inputs, e.view);
    let to_clip = single(&view.to_clip);
    let from_clip = single(&view.from_clip);
    let identity = single(&[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
    let [right, up, forward, at] = view.axes();
    let _held = crate::dlss::lock();
    map.set_resource(c"DLSSG.Backbuffer", e.pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(
        c"DLSSG.HUDLess",
        e.hudless.map_or(std::ptr::null_mut(), |t| t.as_raw() as *mut c_void),
    );
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", e.pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", e.count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", e.clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", e.earlier_to_clip.as_ptr().cast());
    let scalars = dlssg_scalars(inputs.render, inputs.jitter, inputs.vectors_scale, jitter_in_pixels());
    map.set_f32(c"DLSSG.JitterOffsetX", scalars.jitter[0]);
    map.set_f32(c"DLSSG.JitterOffsetY", scalars.jitter[1]);
    map.set_f32(c"DLSSG.MvecScaleX", scalars.vectors_scale[0]);
    map.set_f32(c"DLSSG.MvecScaleY", scalars.vectors_scale[1]);
    log_scalars(inputs, [e.pictures.made_for.0, e.pictures.made_for.1], &scalars, index);
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            map.set_f32(name, value);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(
        c"DLSSG.ColorBuffersHDR",
        u32::from(color_buffers_hdr(e.pictures.made_for.2, crate::hdr::hdr_active())),
    );
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    map.set_u32(c"DLSSG.Reset", u32::from(e.reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    for (base, size, used) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(size[0], used[0]);
        map.set_u32(size[1], used[1]);
    }
    unsafe { (ngx.evaluate)(list.as_raw(), e.feature.handle as *const c_void, map.params, std::ptr::null()) }
}

fn color_buffers_hdr(format: i32, hdr_active: bool) -> bool {
    format == DXGI_FORMAT_R16G16B16A16_FLOAT.0
        || (format == DXGI_FORMAT_R10G10B10A2_UNORM.0 && hdr_active)
}

fn evaluation_failure(result: u32) -> String {
    format!("an evaluation returned {}", result_text(result))
}

#[cfg(test)]
#[test]
fn a_failed_evaluation_names_its_result() {
    assert!(
        evaluation_failure(0xBAD0_0005)
            .starts_with("an evaluation returned 0xbad00005 (InvalidParameter: ")
    );
}

pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

fn give_up(
    generator: Generator,
    why: std::fmt::Arguments,
    to_try: impl FnOnce() -> Option<String>,
) {
    let why = why.to_string();
    if GAVE_UP[generator.index()].set(why.clone()).is_ok() {
        let named = ASKED_GENERATOR.load(Relaxed) != 0;
        tracing::error!(
            "{}",
            give_up_line(generator, &why, named, to_try().as_deref())
        );
    }
}

fn give_up_line(generator: Generator, why: &str, named: bool, to_try: Option<&str>) -> String {
    let after = if generator == Generator::Xess {
        "FSR takes over where it can"
    } else if named {
        "the title's frames are presented as they are"
    } else {
        "the other generator takes over where it can"
    };
    let to_try = to_try.map_or(String::new(), |what| format!("\n  to try: {what}"));
    format!(
        "{} frame generation is off for the rest of the run: {why}; {after}{to_try}",
        generator.name()
    )
}

fn gives_up(failures: u32) -> bool {
    failures >= FAILURES_TO_GIVE_UP
}

fn failures_in_a_row(why: &str) -> String {
    format!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}")
}

fn to_try(
    generator: Generator,
    folder_named: bool,
    dlssg_version: impl FnOnce() -> String,
) -> Option<String> {
    (generator == Generator::Dlss).then(|| {
        format!(
            "another version of nvngx_dlssg.dll in {} ({}), or another generator: \
             LEILA_FRAME_GENERATOR=fsr, mvfg or ditto, or the layer's menu (with none named, FSR takes over where it \
             can)",
            models_place(folder_named),
            dlssg_version()
        )
    })
}

#[cfg(test)]
mod give_up_tests {
    use super::{
        FAILURES_TO_GIVE_UP, Generator, failures_in_a_row, give_up_line, gives_up,
        refused_at_any_size, result_text, to_try,
    };

    #[test]
    fn dlss_is_given_up_only_where_ngx_refuses_the_feature_at_any_size() {
        for (result, name) in [
            (0xBAD0_0001, "FeatureNotSupported"),
            (0xBAD0_0004, "FeatureNotFound"),
        ] {
            assert!(refused_at_any_size(result), "{name}");
            assert!(
                result_text(result).contains(&format!("({name}: ")),
                "{name}"
            );
        }
        for result in [0x1, 0xBAD0_0000, 0xBAD0_0005, 0xBAD0_000D, 0xBAD0_000E] {
            assert!(!refused_at_any_size(result), "{}", result_text(result));
        }
    }

    #[test]
    fn a_generator_is_given_up_at_the_eighth_failure_in_a_row() {
        assert_eq!(FAILURES_TO_GIVE_UP, 8);
        assert!((0..8).all(|failures| !gives_up(failures)));
        assert!(gives_up(8) && gives_up(9));
    }

    #[test]
    fn the_reason_names_the_count_and_the_last_failure() {
        let why =
            failures_in_a_row("an evaluation returned 0xbad00005 (InvalidParameter: a parameter)");
        assert_eq!(
            why,
            "8 generations failed in a row, the last: an evaluation returned 0xbad00005 (InvalidParameter: a parameter)"
        );
    }

    #[test]
    fn what_to_try_is_said_for_dlss_with_the_models_version_and_the_other_generators() {
        let said = to_try(Generator::Dlss, true, || {
            "the nvngx_dlssg.dll loaded is version 310.2.1.0".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in the model folder LEILA_DLSS_PATH (the nvngx_dlssg.dll loaded \
                 is version 310.2.1.0), or another generator"
            ),
            "{said}"
        );
        assert!(
            said.contains("with none named, FSR takes over where it can"),
            "{said}"
        );
        assert!(
            said.contains("LEILA_FRAME_GENERATOR=fsr, mvfg or ditto"),
            "{said}"
        );
    }

    #[test]
    fn without_a_model_folder_what_to_try_names_the_programs_own() {
        let said = to_try(Generator::Dlss, false, || {
            "its version is not known".to_owned()
        })
        .expect("advice");
        assert!(
            said.starts_with(
                "another version of nvngx_dlssg.dll in leila.exe's folder, as LEILA_DLSS_PATH names no model folder (its \
                 version is not known), or another generator"
            ),
            "{said}"
        );
    }

    #[test]
    fn nothing_to_try_is_said_for_the_other_generators_and_no_file_is_read() {
        for generator in [Generator::Fsr, Generator::Mvfg, Generator::Ditto, Generator::Xess] {
            assert_eq!(
                to_try(generator, true, || panic!("the version was asked for")),
                None,
                "{generator:?}"
            );
        }
    }

    #[test]
    fn the_line_says_the_generator_why_and_what_follows() {
        assert_eq!(
            give_up_line(Generator::Fsr, "no fence", false, None),
            "FSR frame generation is off for the rest of the run: no fence; the other generator takes over where it can"
        );
        assert_eq!(
            give_up_line(Generator::Dlss, "no fence", true, None),
            "DLSS frame generation is off for the rest of the run: no fence; the title's frames are presented as they are"
        );
        assert_eq!(
            give_up_line(Generator::Xess, "no context", true, None),
            "XeSS frame generation is off for the rest of the run: no context; FSR takes over where it can"
        );
    }

    #[test]
    fn what_to_try_is_on_a_second_indented_line() {
        let line = give_up_line(
            Generator::Dlss,
            "8 failed, the last: 0xbad00005",
            true,
            Some("another model"),
        );
        let lines: Vec<&str> = line.lines().collect();
        assert_eq!(lines.len(), 2, "{line}");
        assert!(
            lines[0].contains("0xbad00005") && lines[0].ends_with("presented as they are"),
            "{line}"
        );
        assert_eq!(lines[1], "  to try: another model");
    }
}

fn forget_inputs() {
    {
        let mut pending = held(&PENDING);
        pending.clear();
        PENDING_ANY.store(false, Relaxed);
    }
    *held(&SUBMITTED) = None;
    let mut copies = held(&COPIES);
    copies.sets.clear();
    copies.next = 0;
}

const SETTLE: Duration = Duration::from_millis(700);

fn settled(target: (Generator, u32)) -> (Generator, u32) {
    static NEXT: Mutex<Option<((Generator, u32), Instant)>> = Mutex::new(None);
    let current = (running().unwrap_or(target.0), generated_each());
    let failed = current.1 != 0 && !can(current.0);
    if failed || stays(&mut held(&NEXT), current, target, Instant::now()) { target } else { current }
}

fn stays<T: Copy + PartialEq>(
    next: &mut Option<((T, u32), Instant)>,
    current: (T, u32),
    target: (T, u32),
    now: Instant,
) -> bool {
    if target == current || (target.1 == 0 && current.1 == 0) {
        *next = None;
        return true;
    }
    match *next {
        Some((asked, since)) if asked == target => {
            let ready = now.duration_since(since) >= SETTLE;
            if ready {
                *next = None;
            }
            ready
        }
        _ => {
            *next = Some((target, now));
            false
        }
    }
}

#[cfg(test)]
#[test]
fn a_choice_is_taken_up_once_it_stays() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut next = None;
    assert!(stays(&mut next, ("fsr", 1), ("fsr", 1), at(0)));
    assert!(!stays(&mut next, ("fsr", 1), ("fsr", 3), at(0)));
    assert!(!stays(&mut next, ("fsr", 1), ("fsr", 0), at(500)));
    assert!(!stays(&mut next, ("fsr", 1), ("fsr", 3), at(1000)));
    assert!(!stays(&mut next, ("fsr", 1), ("fsr", 3), at(1600)));
    assert!(stays(&mut next, ("fsr", 1), ("fsr", 3), at(1700)));
    assert!(!stays(&mut next, ("fsr", 3), ("dlss", 3), at(1800)));
    assert!(stays(&mut next, ("fsr", 3), ("fsr", 3), at(1900)));
    assert!(!stays(&mut next, ("fsr", 3), ("dlss", 3), at(2600)));
}

fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        let mut check_finished = queued();
        if let Some(mut p) = presenting.take() {
            p.catch_up(host);
            check_finished |= p.graphics_warp_used;
            if !check_finished {
                p.wait(host);
                p.land();
            } else if p.ran(host, RUN_WAIT) {
                p.land();
            } else {
                tracing::warn!("frame generation: off before its lists have run; they are kept until they have");
                held(&UNFINISHED).push(p);
            }
        }
        if check_finished {
            earlier_ran(host);
        }
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        crate::reflex::set_shown_per_frame(1);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"), || None);
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                let _ = std::thread::Builder::new().name("leila-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    crate::reflex::set_shown_per_frame(wanted + 1);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

fn hold_for_generation<T: Clone>(shown: &T, over: impl IntoIterator<Item = T>) -> Vec<T> {
    std::iter::once(shown.clone()).chain(over).collect()
}

#[cfg(test)]
#[test]
fn the_generation_list_holds_the_title_textures_it_reads() {
    use std::sync::Arc;
    let shown = Arc::new("picture");
    let plane = Arc::new("interface plane");
    let held = hold_for_generation(&shown, [plane.clone()]);
    assert_eq!(held.len(), 2);
    assert_eq!(Arc::strong_count(&shown), 2, "the shown picture is held");
    assert_eq!(Arc::strong_count(&plane), 2, "the planes over it are held");
    drop((shown, plane));
    assert_eq!(*held[0], "picture");
    assert_eq!(*held[1], "interface plane");
    assert_eq!(hold_for_generation(&1u8, std::iter::empty::<u8>()).len(), 1);
}

pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    mut warp: Option<&mut crate::frame_warp::PresentFrame>,
) -> bool {
    let hudless = crate::hudless::presented(&shown.texture);
    if let Some(frame) = warp.as_deref_mut().filter(|_| over.is_empty()) {
        frame.hudless = hudless.clone();
    }
    let target = settled(by_hand(wanted()));
    if target.1 == 0 && generated_each() == 0 {
        return false;
    }
    let mut presenting = held(&PRESENTING);
    let _zone = leila_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    p.land();
    match p.on_queue.as_ref().map(|side| side.frame) {
        Some(last) => p.let_go(host, last),
        None => p.catch_up(host),
    }
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        let step = clamp_step(p.step);
        p.interval = (p.interval + step) / 2;
    }
    let inputs = held(&SUBMITTED).take();
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        if p.on_queue.is_some() {
            p.catch_up(host);
        }
        counter.fetch_add(1, Relaxed);
        p.anew = true;
        p.earlier = None;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else {
        calm(None);
        return aside(p, &NO_INPUTS);
    };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        calm(None);
        return aside(p, &NO_CAMERA);
    };
    if !calm(Some((&inputs, Some(&view)))) {
        return aside(p, &AtomicU64::new(0));
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: inputs.render,
        flags: match generator {
            Generator::Dlss | Generator::Mvfg | Generator::Xess => 0,
            Generator::Fsr | Generator::Ditto => {
                crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format)
            }
        },
        outer: generator == Generator::Fsr && each > 1,
    };
    if wanted.outer && !crate::fsrmulti::Outer::takes(inputs.vectors_jittered, inputs.vectors_at_output) {
        crate::fsrmulti::give_up("the title's motion vectors are not at the render size, or hold the jitter");
        return aside(p, failed);
    }
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    if p.on_queue.as_mut().is_some_and(|side| !side.settle_owed()) {
        return aside(p, failed);
    }
    let set = p.on_queue.as_mut().map(|side| {
        side.frame += 1;
        crate::fgwake::asked(side.frame, crate::reflex::tick_of(crate::reflex::presenting()), now);
        let set = side.set();
        if side.read[set] != 0 {
            host.graphics_waits_for(&side.fence, side.read[set]);
        }
        set
    });
    let compute = generator == Generator::Fsr && (!wanted.outer || crate::fsrmulti::beside()) && p.beside.as_ref().is_some_and(|b| !b.off) && beside_now();
    let offload = compute || (generator == Generator::Fsr && p.ready.is_some());
    let inputs_like = offload.then(|| [&inputs.copies.depth, &inputs.copies.vectors].map(|t| describe(t).1));
    let Some(pictures) = p.pictures_for(host, size, format, each as usize, over, inputs_like) else {
        give_up(
            generator,
            format_args!("no textures for the generated frames"),
            || None,
        );
        return aside(p, failed);
    };
    let reset = p.anew || inputs.reset || p.earlier.is_none();
    p.warp[set.unwrap_or(0)] = if reset { None } else { warp.as_deref().cloned() };
    let earlier = p.earlier.unwrap_or(view);
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    let mut made = None;
    let mut failure: Option<String> = None;
    let mut eval_invalid_param = false;
    let mut mvfg_retired = Vec::new();
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    let hudless = if over.is_empty() { hudless } else { None };
    let scene = hudless.as_ref().filter(|bare| {
        if !offload && p.warp[set.unwrap_or(0)].is_none() {
            return false;
        }
        let (_, key) = describe(bare);
        key == (u64::from(picture.0), picture.1, picture.2)
    }).and_then(|bare| {
        pictures.scene.get_or_init(|| {
            let (mut desc, _) = describe(bare);
            desc.Alignment = 0;
            desc.Flags = D3D12_RESOURCE_FLAG_NONE;
            texture(&desc, D3D12_RESOURCE_STATE_COPY_DEST)
        }).as_ref()
    });
    if let Some(frame) = p.warp[set.unwrap_or(0)].as_mut() {
        frame.hudless = scene.cloned();
    }
    let warp_depth = p.warp[set.unwrap_or(0)].as_ref().and_then(|frame| frame.depth.clone());
    let guides = offload.then(|| {
        let sources = [&inputs.copies.depth, &inputs.copies.vectors];
        let desc = sources.map(|src| describe(src).0);
        pictures.guides.get_or_init(|| Some([texture(&desc[0], INPUT_REST)?, texture(&desc[1], INPUT_REST)?]))
            .as_ref().filter(|copies| copies.iter().zip(desc).all(|(copy, d)| describe(copy).0 == d))
    }).flatten();
    let split = apart(can_split_fsr(offload, guides.is_some(), hudless.is_some(), scene.is_some()), compute);
    let ran = p.run(host, CARD_KEPT, split, |list, zones, tail| {
        if feature.is_none() {
            made = Some(make_feature(list, wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for (plane, small) in over.iter().zip(&pictures.over_small) {
                let reads = if small.is_some() {
                    crate::barriers::ACCESS_SHADER_RESOURCE
                } else {
                    crate::barriers::ACCESS_COPY_SOURCE
                };
                let (there, from) = crate::barriers::bracket(plane.0, reads);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, picture_rest(), D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            if let (Some(bare), Some(scene)) = (&hudless, scene) {
                list.ResourceBarrier(&[transition(bare, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyResource(scene, bare);
                list.ResourceBarrier(&[transition(bare, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            for (((ours, viewed), plane), small) in pictures.over.iter().zip(over).zip(&pictures.over_small) {
                if let Some(small) = *small {
                    zones.mark(list, CARD_SMALL_PLANE);
                    list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record_small(&host.device, list, &plane.0.texture, *viewed, ours, small);
                    list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_RENDER_TARGET, OVER_REST)]);
                    continue;
                }
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            let (list, depth, vectors, hudless) = if let Some(tail) = tail {
                if pictures.over_small.iter().any(Option::is_some) {
                    zones.mark(list, CARD_KEPT);
                }
                let [depth, vectors] = guides.expect("split requires both snapshots");
                for (src, dst) in [(&inputs.copies.depth, depth), (&inputs.copies.vectors, vectors)] {
                    list.ResourceBarrier(&[
                        transition(src, INPUT_REST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                        transition(dst, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                    ]);
                    list.CopyResource(dst, src);
                    list.ResourceBarrier(&[
                        transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE, INPUT_REST),
                        transition(dst, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                    ]);
                }
                list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_DEST, picture_rest())]);
                tail.ResourceBarrier(&[transition(&pictures.kept, picture_rest(), INPUT_REST)]);
                (tail, depth, vectors, scene)
            } else {
                list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST)]);
                (list, &inputs.copies.depth, &inputs.copies.vectors, hudless.as_ref())
            };
            if let Some(feature) = &feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, picture_rest(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                if let Some(hudless) = hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                if tail.is_none() { zones.mark(list, feature.made_for.generator.card_name()); }
                let left_out = crate::ablate::left_out(crate::flip::NO_FRAMEGEN);
                match &feature.of {
                    _ if left_out => {}
                    Of::Ngx(ngx) => {
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: &pictures,
                            inputs: &inputs,
                            view: &view,
                            clip_to_earlier: single(&view.clip_to_clip_of(&earlier)),
                            earlier_to_clip: single(&earlier.clip_to_clip_of(&view)),
                            reset,
                            count: each,
                            hudless,
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                eval_invalid_param = result == NGX_INVALID_PARAMETER;
                                failure = Some(evaluation_failure(result));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context, outer) => {
                        let bare = hudless.filter(|h| {
                            (outer.is_some() || context.library() == crate::ffx::Library::Ditto) && crate::mvfg::interface_ready() && {
                                let (a, b) = (h.GetDesc(), pictures.kept.GetDesc());
                                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
                            }
                        });
                        let [right, up, forward, position] = view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain,
                            depth,
                            vectors,
                            picture: bare.unwrap_or(&pictures.kept),
                            outputs: &pictures.generated,
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless,
                        };
                        failure = match outer {
                            Some(outer) => held(outer).generate(context, list, &frame, inputs.depth_inverted).err(),
                            None => context.generate(list, &frame).err(),
                        };
                        if let (None, Some(bare)) = (&failure, bare) {
                            let generated = &pictures.generated;
                            if let Err(why) = crate::mvfg::interface(list, &pictures.kept, bare, generated, size, format) {
                                static SAID: AtomicBool = AtomicBool::new(false);
                                if !SAID.swap(true, Relaxed) {
                                    tracing::warn!("{} frame generation: the interface not put back ({why})", generator.name());
                                }
                            }
                        }
                    }
                    Of::Mvfg(context) => {
                        let frame = crate::mvfg::Frame {
                            depth,
                            vectors,
                            picture: &pictures.kept,
                            outputs: &pictures.generated,
                            size,
                            format,
                            render: inputs.vectors_size,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                        };
                        match context.generate(list, &frame) {
                            Ok(retired) => mvfg_retired = retired,
                            Err(e) => failure = Some(e),
                        }
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, picture_rest()))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(hudless) = hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, picture_rest())]);
        }
        let mut own = OwnTouch::default();
        own.texture_read(shown);
        for plane in over {
            own.texture_read(plane.0);
        }
        inputs.touch(&mut own);
        pictures.touch(&mut own, true);
        if let Some(bare) = &hudless {
            own.private_read(bare);
        }
        if let Some(depth) = &warp_depth {
            depth.touch_read(&mut own);
        }
        own
    });
    let held = hold_for_generation(
        &shown.texture,
        over.iter().map(|plane| plane.0.texture.clone()),
    );
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone(), held)));
    if !mvfg_retired.is_empty() {
        p.retire(Box::new(mvfg_retired));
    }
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran && split == Apart::Compute
        && let Some(beside) = p.beside.as_mut()
    {
        beside.off = true;
        if let Some(old) = p.feature.take() {
            p.retire(Box::new(old));
        }
        p.anew = true;
        p.earlier = None;
        tracing::warn!("frame generation: a list for the compute queue did not run; on the graphics queue from now on");
        return aside(p, failed);
    }
    if !ran {
        give_up(
            generator,
            format_args!("a list of ours did not run"),
            || None,
        );
        return aside(p, failed);
    }
    if feature.is_none() || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if wanted.outer && let Some(why) = failure.take() {
            crate::fsrmulti::give_up(&why);
        }
        if let Some(why) = failure {
            if eval_invalid_param {
                warn_if_dlss_version_mismatch();
            }
            static SAID: [AtomicBool; Generator::COUNT] = [const { AtomicBool::new(false) }; Generator::COUNT];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if gives_up(p.failures) {
                give_up(
                    generator,
                    format_args!("{}", failures_in_a_row(&why)),
                    || {
                        to_try(
                            generator,
                            crate::dlss::model_folder().is_some(),
                            dlssg_version,
                        )
                    },
                );
            }
        }
        p.anew = true;
        p.earlier = None;
        if let (Some(set), Some(side)) = (set, p.on_queue.as_mut()) {
            let (made_by, frame) = (p.sent, side.frame);
            side.waiting.push_back(Waiting {
                at: Some(now),
                shown: Shown::Kept,
                pictures,
                set,
                made_by,
                frame,
                place: 0,
                of: 0,
            });
            drop(presenting);
            WAITING.notify_one();
            return true;
        }
        p.show(host, Shown::Kept);
        return true;
    }
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    crate::host::frames_generated();
    if let (Some(set), Some(side)) = (set, p.on_queue.as_mut()) {
        let (made_by, frame) = (p.sent, side.frame);
        for place in 0..=each {
            side.waiting.push_back(Waiting {
                at: (place == 0 && (p.warp[set].is_none() || !crate::frame_warp::warp_generated())).then_some(now),
                shown: if place == each { Shown::Kept } else { Shown::Generated(place as usize) },
                pictures: pictures.clone(),
                set,
                made_by,
                frame,
                place,
                of: each,
            });
        }
        drop(presenting);
        WAITING.notify_one();
        return true;
    }
    p.show(host, Shown::Generated(0));
    p.anchor = pace_from_made().then_some((p.sent, now));
    let step = p.interval / (each + 1);
    for k in 1..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize)));
    }
    p.waiting.push_back((now + step * each, Shown::Kept));
    drop(presenting);
    WAITING.notify_one();
    true
}

#[must_use]
pub(crate) fn before_resize(host: &Host) -> bool {
    if crate::frame_warp::enabled() {
        crate::frame_warp::clear();
    }
    let mut presenting = held(&PRESENTING);
    if !queued()
        && presenting.as_ref().is_none_or(|p| !p.graphics_warp_used)
        && earlier_ran(host)
    {
        let Some(p) = presenting.as_mut() else { return true };
        DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
        p.waiting.clear();
        p.anchor = None;
        p.anew = true;
        p.earlier = None;
        p.wait(host);
        return true;
    }
    let ours = presenting.as_mut().is_none_or(|p| {
        DROPPED.fetch_add(p.waiting.len() as u64, Relaxed);
        p.waiting.clear();
        if let Some(side) = p.on_queue.as_mut() {
            DROPPED.fetch_add(side.waiting.len() as u64, Relaxed);
            side.waiting.clear();
        }
        p.anchor = None;
        p.anew = true;
        p.earlier = None;
        p.ran(host, RUN_WAIT)
    });
    earlier_ran(host) && ours
}

pub(crate) fn flip_line(frames: f64) {
    if !crate::flip::switches(crate::flip::FG_COMPUTE) {
        return;
    }
    static LAST: Mutex<[u64; 4]> = Mutex::new([0; 4]);
    let now = [
        GENERATED[Generator::Fsr.index()].load(Relaxed),
        MADE_BESIDE.load(Relaxed),
        LATE.load(Relaxed),
        DROPPED.load(Relaxed),
    ];
    let last = std::mem::replace(&mut *held(&LAST), now);
    let of = |i: usize| now[i].saturating_sub(last[i]) as f64 / frames.max(1.0);
    tracing::info!(
        "generated pictures per frame (LEILA_FLIP): {:.3} by FSR, {:.3} of them on the compute queue; {:.3} of the \
         title's own shown late, {:.3} generated ones let go",
        of(0),
        of(1),
        of(2),
        of(3),
    );
}

fn pace_from_made() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_FG_PACE_MADE").map_or(true, |v| v.trim() != "0"))
}

fn pace_half_step() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FG_PACE_HALF_STEP");
        if on {
            tracing::info!(
                "frame generation: the pacer moves waiting pictures only when the first generated one was made within half a step (LEILA_FG_PACE_HALF_STEP)"
            );
        }
        on
    })
}

fn pace_even() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FG_EVEN_STEPS");
        if on {
            tracing::info!("frame generation: even steps between the pictures at 4x to 6x too (LEILA_FG_EVEN_STEPS)");
        }
        on
    })
}

fn made_shift(took: Duration, made: bool, step: Duration, half_step: bool) -> Duration {
    if !half_step {
        return took;
    }
    if made && took < step / 2 { took } else { Duration::ZERO }
}

fn clamp_step(step: Duration) -> Duration {
    step.clamp(Duration::from_millis(4), Duration::from_millis(160))
}

fn anchor_wait_cap(interval: Duration, each: u32) -> Duration {
    let slot = interval / (each.max(1) + 1);
    let margin = Duration::from_millis(1).min(slot / 4);
    slot.saturating_sub(margin)
}

fn wait_till<'a>(
    presenting: std::sync::MutexGuard<'a, Option<Presenting>>,
    at: Instant,
    waker: &crate::fgwake::Waker,
) -> std::sync::MutexGuard<'a, Option<Presenting>> {
    let left = at.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return presenting;
    }
    let fine = crate::fgwake::on() && waker.fine();
    if fine && left <= crate::fgwake::FINE {
        drop(presenting);
        waker.until(at);
        return held(&PRESENTING);
    }
    let left = if fine { left - crate::fgwake::FINE } else { left };
    WAITING.wait_timeout(presenting, left).unwrap_or_else(|e| e.into_inner()).0
}

fn pacer() {
    crate::host::frame_thread();
    let Some(host) = crate::host::host() else { return };
    let mut waker = crate::fgwake::Waker::new();
    let mut presenting = held(&PRESENTING);
    loop {
        if let Some(p) = presenting.as_mut() {
            p.land();
        }
        if let Some(p) = presenting.as_mut()
            && p.on_queue.is_some()
        {
            match p.next_on_queue(host, Instant::now()) {
                Next::Again => {}
                Next::Idle => {
                    presenting = WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner());
                }
                Next::At(at) => {
                    presenting = wait_till(presenting, at, &waker);
                }
                Next::Made(value, frame) => {
                    let fence = p.fence.clone();
                    if crate::fgwake::on() {
                        drop(presenting);
                        let waited = waker.made(&fence, value);
                        let made = unsafe { fence.GetCompletedValue() } >= value;
                        let seen = Instant::now();
                        presenting = held(&PRESENTING);
                        let same = presenting.as_ref().is_some_and(|p| p.fence == fence);
                        if !same {
                            waker.forget();
                        } else if made {
                            crate::fgwake::made(frame, seen);
                            if let Some(side) = presenting.as_mut().and_then(|p| p.on_queue.as_mut())
                                && side.made.is_none_or(|(f, _)| f != frame)
                            {
                                side.made = Some((frame, seen));
                            }
                        }
                        if waited || !same || made {
                            continue;
                        }
                    }
                    presenting = WAITING
                        .wait_timeout(presenting, Duration::from_micros(500))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                    let made = unsafe { fence.GetCompletedValue() } >= value;
                    let seen = Instant::now();
                    if made
                        && let Some(side) = presenting.as_mut().and_then(|p| p.on_queue.as_mut())
                        && side.made.is_none_or(|(f, _)| f != frame)
                    {
                        side.made = Some((frame, seen));
                        crate::fgwake::made(frame, seen);
                    }
                }
            }
            continue;
        }
        if let Some(p) = presenting.as_mut()
            && let Some((value, since)) = p.anchor
        {
            let made = unsafe { p.fence.GetCompletedValue() } >= value;
            let took = since.elapsed();
            let each = (p.waiting.len() as u32).max(generated_each()).max(1);
            let step = p.interval / (each + 1);
            let most = anchor_wait_cap(p.interval, each);
            let half = pace_half_step();
            if made || took >= most || (half && took >= step / 2) {
                p.anchor = None;
                let shift = made_shift(took, made, step, half).min(most);
                anchor_deadlines(&mut p.waiting, since, shift, pace_even());
            } else {
                presenting = WAITING
                    .wait_timeout(presenting, Duration::from_micros(500))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
        }
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _)| *at));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    wait_till(presenting, at, &waker)
                } else {
                    if let Some(p) = presenting.as_mut()
                        && let Some((shown, skipped)) = take_due(&mut p.waiting, now)
                    {
                        if skipped != 0 { DROPPED.fetch_add(skipped, Relaxed); }
                        let _zone = leila_tracy::zone!("frame generation: show a waiting picture");
                        p.show(host, shown);
                    }
                    presenting
                }
            }
        };
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg, ditto, _] = Generator::ALL.map(|g| g.index());
    for (name, index) in [("MVFG", mvfg), ("DittoSR", ditto)] {
        tracing::debug!(
            "  frame generation by {name}: per second {:.1} frames generated; per frame of the title {:.2} failed; \
             since the start {} contexts made",
            per_second(take(&GENERATED[index])),
            take(&FAILED[index]) / frames,
            FEATURES[index].load(Relaxed),
        );
    }
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} DLSS features and {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

pub(crate) fn asked_count() -> u32 {
    asked()
}

pub(crate) struct ForStreamline {
    pub depth: ID3D12Resource,
    pub vectors: ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    projection: StreamlineProjection,
    camera: Option<StreamlineCamera>,
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    reset: bool,
    depth_inverted: bool,
    vectors_jittered: bool,
    pub keep: Box<dyn std::any::Any + Send>,
}

#[derive(Clone, Copy)]
struct StreamlineCamera {
    view: View,
    earlier: Option<View>,
}

static SL_EARLIER: Mutex<Option<Option<View>>> = Mutex::new(None);

fn streamline_without_camera() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SLFG_NO_CAMERA");
        if on {
            tracing::info!("Streamline: the title's camera is not given to frame generation (LEILA_SLFG_NO_CAMERA)");
        }
        on
    })
}

fn streamline_camera(previous: Option<Option<View>>, now: Option<View>) -> (Option<StreamlineCamera>, bool) {
    let anew = previous.map(|earlier| earlier.is_some()) != Some(now.is_some());
    (now.map(|view| StreamlineCamera { view, earlier: previous.flatten() }), anew)
}

struct StreamlineCameraConstants {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    clip_to_prev_clip: [[f32; 4]; 4],
    prev_clip_to_clip: [[f32; 4]; 4],
    axes: [[f32; 3]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

impl StreamlineCameraConstants {
    fn of(camera: Option<&StreamlineCamera>, projection: &StreamlineProjection) -> Self {
        let fallback = Self {
            to_clip: projection.to_clip,
            from_clip: projection.from_clip,
            clip_to_prev_clip: IDENTITY,
            prev_clip_to_clip: IDENTITY,
            axes: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]],
            near: projection.near,
            far: projection.far,
            fov: projection.fov,
            aspect: projection.aspect,
        };
        let Some(camera) = camera else { return fallback };
        let view = &camera.view;
        let earlier = camera.earlier.as_ref().unwrap_or(view);
        let with_camera = Self {
            to_clip: single(&view.to_clip),
            from_clip: single(&view.from_clip),
            clip_to_prev_clip: single(&view.clip_to_clip_of(earlier)),
            prev_clip_to_clip: single(&earlier.clip_to_clip_of(view)),
            axes: view.axes(),
            near: view.near,
            far: view.far,
            fov: view.fov,
            aspect: view.aspect,
        };
        let finite = [with_camera.to_clip, with_camera.from_clip, with_camera.clip_to_prev_clip, with_camera.prev_clip_to_clip]
            .iter()
            .flatten()
            .flatten()
            .chain(with_camera.axes.iter().flatten())
            .all(|v| v.is_finite());
        if finite { with_camera } else { fallback }
    }
}

struct StreamlineProjection {
    to_clip: [[f32; 4]; 4],
    from_clip: [[f32; 4]; 4],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
}

impl StreamlineProjection {
    fn new(planes: [f32; 2], fov: f32, render: [u32; 2], depth_inverted: bool) -> Option<Self> {
        const FAR_LIMIT: f32 = 1e30;
        let near = planes[0].min(planes[1]);
        let far = planes[0].max(planes[1]);
        if planes.iter().any(|plane| plane.is_nan())
            || !(0.0 < near && near < far.min(FAR_LIMIT) && 0.01 < fov && fov < 3.1)
            || render.contains(&0)
        {
            return None;
        }
        let aspect = f64::from(render[0]) / f64::from(render[1]);
        let y = 1.0 / (f64::from(fov) * 0.5).tan();
        let x = y / aspect;
        let (n, f) = (f64::from(near), f64::from(far));
        let (a, b) = match (far >= FAR_LIMIT, depth_inverted) {
            (false, false) => (f / (f - n), -n * f / (f - n)),
            (false, true) => (-n / (f - n), n * f / (f - n)),
            (true, false) => (1.0, -n),
            (true, true) => (0.0, n),
        };
        let to_clip = single(&[[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]);
        let from_clip = single(&[[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]]);
        if !to_clip.iter().chain(&from_clip).flatten().all(|v| v.is_finite()) {
            return None;
        }
        Some(Self { to_clip, from_clip, near, far: far.min(FAR_LIMIT), fov, aspect: aspect as f32 })
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_maps_depth_and_inverts_clip_space() {
    let near = 0.2;
    for far in [900.0, f32::INFINITY, f32::MAX] {
        for inverted in [false, true] {
            let planes = if inverted { [far, near] } else { [near, far] };
            let projection = StreamlineProjection::new(planes, 1.0, [2560, 1080], inverted).unwrap();
            let m = projection.to_clip;
            let depth = |z: f32| m[2][2] + m[3][2] / z;
            let near_depth = if inverted { 1.0 } else { 0.0 };
            assert!((depth(near) - near_depth).abs() < 1e-6);
            assert!((depth(far) - (1.0 - near_depth)).abs() < 1e-6);
            assert!((m[1][1] / m[0][0] - 2560.0 / 1080.0).abs() < 1e-6);
            assert!(projection.far.is_finite());

            let to_double = |m: [[f32; 4]; 4]| m.map(|row| row.map(f64::from));
            let round_trip = mul(&to_double(m), &to_double(projection.from_clip));
            for (i, row) in round_trip.iter().enumerate() {
                for (j, value) in row.iter().enumerate() {
                    assert!((value - f64::from(i == j)).abs() < 1e-6);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn streamline_projection_rejects_invalid_inputs() {
    for planes in [[f32::NAN, 20.0], [1.0, f32::NAN], [1.0, 1.0], [0.0, 20.0], [f32::INFINITY; 2]] {
        assert!(StreamlineProjection::new(planes, 1.0, [1280, 720], true).is_none());
    }
    assert!(StreamlineProjection::new([1.0, 20.0], f32::INFINITY, [1280, 720], true).is_none());
    assert!(StreamlineProjection::new([1.0, 20.0], 1.0, [0, 720], true).is_none());
}

pub(crate) fn for_streamline(enabled: bool) -> Option<ForStreamline> {
    let frame = streamline_frame(enabled);
    if frame.is_none() {
        *held(&SL_EARLIER) = None;
    }
    frame
}

pub(crate) fn frame_waits() -> bool {
    held(&SUBMITTED).is_some()
}

pub(crate) fn calm_for_makers() -> bool {
    let waits = held(&SUBMITTED);
    let view = waits.as_ref().and_then(|inputs| View::of(inputs.camera.as_ref()?, inputs));
    calm(waits.as_ref().map(|inputs| (inputs, view.as_ref())))
}

fn streamline_frame(enabled: bool) -> Option<ForStreamline> {
    let inputs = held(&SUBMITTED).take()?;
    if !enabled {
        return None;
    }
    for (size, (width, height, _)) in [inputs.render, inputs.vectors_size].into_iter().zip(inputs.copies.made_for) {
        if size.contains(&0) || u64::from(size[0]) > width || size[1] > height {
            return None;
        }
    }
    if !inputs.jitter.iter().chain(&inputs.vectors_scale).all(|v| v.is_finite()) {
        return None;
    }
    let Some(projection) = StreamlineProjection::new(inputs.planes, inputs.fov, inputs.render, inputs.depth_inverted) else {
        NO_CAMERA.fetch_add(1, Relaxed);
        return None;
    };
    let view = if streamline_without_camera() { None } else { inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) };
    let (camera, anew) = streamline_camera(held(&SL_EARLIER).replace(view), view);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    Some(ForStreamline {
        depth: inputs.copies.depth.clone(),
        vectors: inputs.copies.vectors.clone(),
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        projection,
        camera,
        jitter: inputs.jitter,
        vectors_scale: inputs.vectors_scale,
        reset: inputs.reset || anew,
        depth_inverted: inputs.depth_inverted,
        vectors_jittered: inputs.vectors_jittered,
        keep: Box::new(inputs.copies.clone()),
    })
}

impl ForStreamline {
    pub(crate) fn has_camera(&self) -> bool {
        self.camera.is_some()
    }

    pub(crate) fn input_kind(&self) -> (bool, bool) {
        (self.depth_inverted, self.vectors_jittered)
    }

    pub(crate) fn for_xess(&self) -> Result<crate::xefg::Frame, crate::xefg::Missing> {
        if self.vectors_size != self.render {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    render = ?self.render,
                    motion_vectors = ?self.vectors_size,
                    "XeSS frame generation: depth and motion vectors are not of one size; such frames are presented as they are"
                );
            }
            return Err(crate::xefg::Missing::OneSize);
        }
        let Some(camera) = &self.camera else {
            NO_CAMERA.fetch_add(1, Relaxed);
            return Err(crate::xefg::Missing::Camera);
        };
        let (view, projection) = (single(&camera.view.from_world), single(&camera.view.to_clip));
        if !view.iter().chain(&projection).flatten().all(|v| v.is_finite()) {
            return Err(crate::xefg::Missing::Camera);
        }
        Ok(crate::xefg::Frame {
            depth: self.depth.clone(),
            vectors: self.vectors.clone(),
            size: self.render,
            view,
            projection,
            jitter: self.jitter,
            vectors_scale: self.vectors_scale,
            reset: self.reset,
        })
    }

    pub(crate) fn constants(&self, reset_history: bool) -> crate::slfg::abi::Constants {
        use crate::slfg::abi;
        let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
        let camera = StreamlineCameraConstants::of(self.camera.as_ref(), &self.projection);
        let [right, up, forward, at] = camera.axes;
        abi::Constants {
            base: abi::BaseStructure::new(abi::CONSTANTS, 2),
            camera_view_to_clip: camera.to_clip,
            clip_to_camera_view: camera.from_clip,
            clip_to_lens_clip: IDENTITY,
            clip_to_prev_clip: camera.clip_to_prev_clip,
            prev_clip_to_clip: camera.prev_clip_to_clip,
            jitter_offset: self.jitter,
            mvec_scale: [0, 1].map(|i| scale(self.vectors_scale[i]) / self.vectors_size[i] as f32),
            camera_pinhole_offset: [0.0, 0.0],
            camera_pos: at,
            camera_up: up,
            camera_right: right,
            camera_fwd: forward,
            camera_near: camera.near,
            camera_far: camera.far,
            camera_fov: camera.fov,
            camera_aspect_ratio: camera.aspect,
            motion_vectors_invalid_value: 0.0,
            depth_inverted: abi::boolean(self.depth_inverted),
            camera_motion_included: abi::TRUE,
            motion_vectors_3d: abi::FALSE,
            reset: abi::boolean(self.reset || reset_history),
            orthographic_projection: abi::FALSE,
            motion_vectors_dilated: abi::FALSE,
            motion_vectors_jittered: abi::boolean(self.vectors_jittered),
            min_relative_linear_depth_object_separation: 40.0,
        }
    }
}

#[cfg(test)]
mod streamline_camera_tests {
    use super::{Camera, IDENTITY, StreamlineCameraConstants, StreamlineProjection, View, streamline_camera};

    const NEAR: f32 = 0.2;
    const FAR: f32 = 900.0;
    const FOV_DEGREES: f32 = 60.0;

    fn view(at: [f32; 3], yaw: f32) -> View {
        let (s, c) = yaw.sin_cos();
        let camera = Camera {
            matrix: [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [at[0], at[1], at[2], 1.0]],
            near: NEAR,
            far: FAR,
            fov_degrees: FOV_DEGREES,
            aspect: 16.0 / 9.0,
        };
        View::of_dispatch(&camera, [FAR, NEAR], FOV_DEGREES.to_radians(), true).expect("a camera")
    }

    fn projection() -> StreamlineProjection {
        StreamlineProjection::new([FAR, NEAR], FOV_DEGREES.to_radians(), [1280, 720], true).unwrap()
    }

    fn seen(view: &View, point: [f64; 3]) -> [f64; 3] {
        let p = [point[0], point[1], point[2], 1.0];
        let through = |m: &[[f64; 4]; 4], v: [f64; 4]| [0, 1, 2, 3].map(|j| (0..4).map(|k| v[k] * m[k][j]).sum::<f64>());
        let clip = through(&view.to_clip, through(&view.from_world, p));
        [clip[0] / clip[3], clip[1] / clip[3], clip[2] / clip[3]]
    }

    fn through(m: &[[f32; 4]; 4], v: [f64; 3]) -> [f64; 3] {
        let p = [v[0], v[1], v[2], 1.0];
        let out = [0, 1, 2, 3].map(|j| (0..4).map(|k| p[k] * f64::from(m[k][j])).sum::<f64>());
        [out[0] / out[3], out[1] / out[3], out[2] / out[3]]
    }

    #[test]
    fn a_moving_camera_gives_streamline_the_transform_between_its_two_frames() {
        let (earlier, now) = (view([10.0, 2.0, 5.0], 0.10), view([10.6, 2.0, 4.1], 0.14));
        let (camera, anew) = streamline_camera(Some(Some(earlier)), Some(now));
        assert!(!anew);
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        assert_ne!(constants.clip_to_prev_clip, IDENTITY);
        let point = [12.0, 3.0, -20.0];
        let (was, is) = (seen(&earlier, point), seen(&now, point));
        assert!(is[0].abs() < 1.0 && is[1].abs() < 1.0 && (0.0..1.0).contains(&is[2]), "the point is in view: {is:?}");
        assert!((was[0] - is[0]).abs() > 0.01, "the point moved on screen");
        for (got, want) in through(&constants.clip_to_prev_clip, is).into_iter().zip(was) {
            assert!((got - want).abs() < 1e-3, "clip to earlier clip: {got} for {want}");
        }
        for (got, want) in through(&constants.prev_clip_to_clip, was).into_iter().zip(is) {
            assert!((got - want).abs() < 1e-3, "earlier clip to clip: {got} for {want}");
        }
        let [right, up, forward, at] = constants.axes;
        assert_eq!(at, [10.6, 2.0, 4.1]);
        assert_eq!(up, [0.0, 1.0, 0.0]);
        assert!((right[0] - 0.14f32.cos()).abs() < 1e-6 && (forward[2] + 0.14f32.cos()).abs() < 1e-6);
        assert_eq!(constants.to_clip[2][3], -1.0);
        assert_eq!((constants.near, constants.far), (NEAR, FAR));
    }

    #[test]
    fn a_camera_at_rest_gives_streamline_identities() {
        let now = view([1.0, 2.0, 3.0], 0.5);
        let (camera, anew) = streamline_camera(Some(Some(now)), Some(now));
        assert!(!anew);
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        for (row, identity) in constants.clip_to_prev_clip.iter().zip(IDENTITY) {
            for (got, want) in row.iter().zip(identity) {
                assert!((got - want).abs() < 1e-4, "{:?}", constants.clip_to_prev_clip);
            }
        }
    }

    #[test]
    fn streamline_history_starts_anew_when_the_camera_comes_or_goes() {
        let now = view([0.0, 0.0, 0.0], 0.0);
        let (camera, anew) = streamline_camera(None, Some(now));
        assert!(anew && camera.is_some_and(|c| c.earlier.is_none()));
        let constants = StreamlineCameraConstants::of(camera.as_ref(), &projection());
        assert_eq!(constants.clip_to_prev_clip, IDENTITY);
        assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        let (camera, anew) = streamline_camera(Some(None), Some(now));
        assert!(anew && camera.is_some_and(|c| c.earlier.is_none()));
        let (camera, anew) = streamline_camera(Some(Some(now)), None);
        assert!(anew && camera.is_none());
        let (camera, anew) = streamline_camera(Some(None), None);
        assert!(!anew && camera.is_none());
    }

    #[test]
    fn streamline_without_a_camera_gets_the_dispatch_projection_and_identities() {
        let projection = projection();
        let constants = StreamlineCameraConstants::of(None, &projection);
        assert_eq!(constants.clip_to_prev_clip, IDENTITY);
        assert_eq!(constants.prev_clip_to_clip, IDENTITY);
        assert_eq!(constants.to_clip, projection.to_clip);
        assert_eq!(constants.from_clip, projection.from_clip);
        assert_eq!(constants.axes, [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]]);
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::{Duration, anchor_wait_cap, clamp_step, made_shift};

    #[test]
    fn clamp_step_bounds_low_fps_and_spikes() {
        assert_eq!(clamp_step(Duration::from_millis(1)), Duration::from_millis(4));
        assert_eq!(clamp_step(Duration::from_micros(33_333)), Duration::from_micros(33_333));
        assert_eq!(clamp_step(Duration::from_micros(66_667)), Duration::from_micros(66_667));
        assert_eq!(clamp_step(Duration::from_millis(120)), Duration::from_millis(120));
        assert_eq!(clamp_step(Duration::from_millis(250)), Duration::from_millis(160));
    }

    #[test]
    fn anchor_wait_cap_keeps_kept_before_next_present() {
        for interval in [
            Duration::from_micros(16_667),
            Duration::from_micros(33_333),
            Duration::from_micros(66_667),
            Duration::from_millis(160),
        ] {
            for each in 1..=3 {
                let step = interval / (each + 1);
                let cap = anchor_wait_cap(interval, each);
                let kept_at = step * each + cap;
                assert!(
                    kept_at < interval,
                    "each={each} interval={interval:?}: kept_at={kept_at:?} must stay < interval"
                );
                assert!(cap > Duration::ZERO, "each={each} interval={interval:?}: cap must be positive");
            }
        }
        assert_eq!(anchor_wait_cap(Duration::from_millis(66), 1), Duration::from_millis(32));
        assert_eq!(anchor_wait_cap(Duration::from_millis(34), 1), Duration::from_millis(16));
        assert_eq!(anchor_wait_cap(Duration::from_millis(64), 3), Duration::from_millis(15));
    }

    #[test]
    fn made_shift_keeps_the_title_picture_half_a_step_from_the_next_frame() {
        let ms = Duration::from_millis;
        assert_eq!(made_shift(ms(3), true, ms(16), true), ms(3));
        assert_eq!(made_shift(ms(7), true, ms(16), true), ms(7));
        assert_eq!(made_shift(ms(8), true, ms(16), true), Duration::ZERO);
        assert_eq!(made_shift(ms(15), true, ms(16), true), Duration::ZERO);
        assert_eq!(made_shift(ms(8), false, ms(16), true), Duration::ZERO);
        for interval in [16_667u64, 33_333, 66_667].map(Duration::from_micros) {
            for each in 1..=5u32 {
                let step = interval / (each + 1);
                for took in (0..=interval.as_micros() as u64).step_by(250).map(Duration::from_micros) {
                    for made in [false, true] {
                        let kept = step * each + made_shift(took, made, step, true);
                        assert!(
                            kept + step / 2 <= interval,
                            "each={each} interval={interval:?} took={took:?}: kept={kept:?}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod card_time_tests {
    use super::{CARD_KEPT, CARD_SHOWN, CARD_SMALL_PLANE, Generator, color_buffers_hdr, ran_in_order};
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
    };

    #[test]
    fn each_generator_and_each_list_of_ours_has_a_card_name_of_its_own() {
        let mut names: Vec<&str> = Generator::ALL.iter().map(|g| g.card_name()).collect();
        names.extend([CARD_KEPT, CARD_SHOWN, CARD_SMALL_PLANE]);
        let wanted = [
            "layer: DLSS frame generation",
            "layer: FSR frame generation",
            "layer: MVFG frame generation",
            "layer: DittoSR frame generation",
            "layer: XeSS frame generation",
            "layer: frame generation's copies of the title's picture",
            "layer: frame generation's pictures into the window",
            "layer: frame generation's interface plane made smaller",
        ];
        assert_eq!(names, wanted);
    }

    #[test]
    fn input_copy_sets_are_parsed_and_taken_in_turn() {
        use super::{copy_sets_from, next_copy_index};
        assert_eq!(copy_sets_from(None), 1);
        assert_eq!(copy_sets_from(Some("")), 1);
        assert_eq!(copy_sets_from(Some(" 1 ")), 1);
        assert_eq!(copy_sets_from(Some("4")), 4);
        assert_eq!(copy_sets_from(Some("8")), 8);
        assert_eq!(copy_sets_from(Some("0")), 1);
        assert_eq!(copy_sets_from(Some("9")), 1);
        assert_eq!(copy_sets_from(Some("many")), 1);
        let mut next = 0usize;
        let four: Vec<usize> = (0..9).map(|_| next_copy_index(4, &mut next, 4)).collect();
        assert_eq!(four, [0, 1, 2, 3, 0, 1, 2, 3, 0]);
        let mut one = 0usize;
        let single: Vec<usize> = (0..4).map(|_| next_copy_index(1, &mut one, 1)).collect();
        assert_eq!(single, [0, 0, 0, 0]);
    }

    #[test]
    fn lists_that_have_run_land_in_the_order_they_ran() {
        let sent = [5, 0, 3, 7, 4];
        assert_eq!(ran_in_order(sent.into_iter(), 6), [2, 4, 0]);
        assert_eq!(ran_in_order(sent.into_iter(), 7), [2, 4, 0, 3]);
        assert_eq!(ran_in_order(sent.into_iter(), 2), [0usize; 0]);
    }

    #[test]
    fn ten_bit_hdr10_buffers_are_flagged_as_hdr() {
        let half = DXGI_FORMAT_R16G16B16A16_FLOAT.0;
        let ten_bit = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R10G10B10A2_UNORM.0;
        assert!(color_buffers_hdr(half, false));
        assert!(color_buffers_hdr(ten_bit, true));
        assert!(!color_buffers_hdr(ten_bit, false));
        assert!(!color_buffers_hdr(DXGI_FORMAT_R8G8B8A8_UNORM.0, true));
    }
}

#[cfg(test)]
mod subrect_copy_tests {
    use super::{subrect_box, subrect_can_copy};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BOX, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC,
    };

    fn boxed(b: D3D12_BOX) -> (u32, u32, u32, u32, u32, u32) {
        (b.left, b.top, b.front, b.right, b.bottom, b.back)
    }

    #[test]
    fn a_subrect_smaller_than_the_texture_is_copied_and_equal_or_larger_copies_whole() {
        let full = (3840, 2160);
        assert_eq!(boxed(subrect_box([2293, 960], full).expect("a subrect")), (0, 0, 0, 2293, 960, 1));
        assert!(subrect_box([3840, 2160], full).is_none());
        assert!(subrect_box([5120, 2160], full).is_none());
        assert!(subrect_box([0, 960], full).is_none());
        assert!(subrect_box([2293, 0], full).is_none());
        assert_eq!(boxed(subrect_box([5120, 960], full).expect("a subrect")), (0, 0, 0, 3840, 960, 1));
        assert_eq!(boxed(subrect_box([2293, 1], full).expect("a subrect")), (0, 0, 0, 2293, 1, 1));
    }

    #[test]
    fn only_a_plain_single_plane_2d_texture_copies_a_subrect() {
        let plain = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 3840,
            Height: 2160,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32_TYPELESS,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(subrect_can_copy(&plain));
        let others = [
            D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_D24_UNORM_S8_UINT, ..plain },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..plain },
            D3D12_RESOURCE_DESC { MipLevels: 2, ..plain },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..plain },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, ..plain },
        ];
        for (i, desc) in others.iter().enumerate() {
            assert!(!subrect_can_copy(desc), "case {i}");
        }
    }
}

#[cfg(test)]
#[test]
fn fsr_takes_the_place_of_xess_only_when_xess_cannot_run_and_fsr_can() {
    assert!(!fsr_instead(false, false, true));
    assert!(fsr_instead(true, false, true) && fsr_instead(false, true, true));
    assert!(!fsr_instead(true, true, false));
}

#[cfg(test)]
#[test]
fn a_generator_is_offered_by_its_number_only_once_it_is_known_to_be_there() {
    for which in [0, 1, 2, 3, 4, 5, 6] {
        assert!(!offers(which), "{which}");
    }
    assert!(Generator::ALL.iter().enumerate().all(|(i, g)| g.index() == i));
}

#[cfg(test)]
#[test]
fn only_xess_is_never_generated_by_hand() {
    for generator in Generator::ALL {
        let count = if generator == Generator::Xess { 0 } else { 2 };
        assert_eq!(by_hand((generator, 2)), (generator, count));
        assert_eq!(by_hand((generator, 0)), (generator, 0));
    }
}
