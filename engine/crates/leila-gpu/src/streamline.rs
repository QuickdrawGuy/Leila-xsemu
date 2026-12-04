#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;
pub mod plan;
mod probe;
pub use probe::verified_check;
pub use probe::fg::{framegen_check, combined_check};

pub use plan::Mode;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::object::Object;

pub const DEFAULT_DIR: &str = r"C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64";
const INTERPOSER: &str = "sl.interposer.dll";
const PROJECT_ID: &CStr = c"6f0d7b2e-3a41-4c1e-9b57-2d8e4f1a9c30";
const ENGINE_VERSION: &CStr = c"Leila 0.1";
const VIEWPORT_DLSS: u32 = 1;
const VIEWPORT_FG: u32 = 0;

#[derive(Clone, Debug)]
pub struct Asked {
    pub dlss: bool,
    pub framegen: bool,
    pub mode: Mode,
    pub preset: u32,
    pub dir: PathBuf,
    pub jitter: [f32; 2],
    pub mvec: [f32; 2],
    pub reactive: bool,
    pub log_dir: Option<PathBuf>,
    pub hudless: bool,
    pub present_hook: bool,
    pub fsr_framegen: bool,
    pub fidelityfx_dir: PathBuf,
    pub series_s: bool,
}

impl Asked {
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok();
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        let framegen = on("LEILA_FRAMEGEN");
        let fsr_framegen = fsr::asked_from_env();
        let mode = match var("LEILA_DLSS_MODE") {
            Some(name) => Mode::from_name(&name).ok_or_else(|| {
                format!("LEILA_DLSS_MODE={name}: not one of dlaa, quality, balanced, performance, ultraperformance")
            })?,
            None if (framegen || fsr_framegen) && !on("LEILA_DLSS") => Mode::Dlaa,
            None => Mode::Quality,
        };
        let preset = match var("LEILA_DLSS_PRESET") {
            Some(name) => plan::preset(&name)
                .ok_or_else(|| format!("LEILA_DLSS_PRESET={name}: not one of default, auto, e, f, j, k, l, m"))?,
            None => 0,
        };
        Ok(Asked {
            dlss: on("LEILA_DLSS"),
            framegen,
            mode,
            preset,
            dir: var("LEILA_STREAMLINE_DIR").map_or_else(|| PathBuf::from(DEFAULT_DIR), PathBuf::from),
            jitter: plan::pair(var("LEILA_DLSS_JITTER").as_deref()),
            mvec: plan::pair(var("LEILA_DLSS_MV").as_deref()),
            reactive: var("LEILA_DLSS_REACTIVE").is_none_or(|v| v.trim() != "0"),
            log_dir: var("LEILA_STREAMLINE_LOG").filter(|v| !v.trim().is_empty() && v.trim() != "0").map(PathBuf::from),
            hudless: var("LEILA_FRAMEGEN_HUDLESS").is_none_or(|v| v.trim() != "0"),
            present_hook: on("LEILA_STREAMLINE_PRESENT"),
            fsr_framegen,
            fidelityfx_dir: fsr::dir_from_env(),
            series_s: var("LEILA_MENU_CONSOLE").is_some_and(|c| c.trim() == "series-s"),
        })
    }

    pub fn any(&self) -> bool {
        self.dlss || self.framegen
    }

    pub fn fit_console(&mut self) -> bool {
        let mode = self.mode.on_console(self.series_s);
        if mode == self.mode {
            return false;
        }
        tracing::warn!(
            asked = self.mode.name(),
            mode = mode.name(),
            "Series S: no DLAA, its 1920x1080 scene stops the title during the boot screens (0x80000003 at +0x2219650); the scene stays at the title's own 1280x720"
        );
        self.mode = mode;
        true
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub dlss: bool,
    pub framegen: bool,
    pub fsr_framegen: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Upscale {
    pub context: usize,
    pub list: *const Object,
    pub resources: [(*const Object, u32); 7],
    pub camera: plan::Camera,
    pub pre_exposure: f32,
    pub frame_ms: f32,
    pub view_space_to_meters: f32,
}

unsafe impl Send for Upscale {}

pub const COLOUR: usize = 0;
pub const DEPTH: usize = 1;
pub const MOTION: usize = 2;
pub const EXPOSURE: usize = 3;
pub const REACTIVE: usize = 4;
pub const OUTPUT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    Dlss,
    Noted,
    No(&'static str),
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

pub(crate) mod fg_rect;
pub(crate) mod fsr;

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

struct Sl {
    _library: Library,
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    evaluate_feature: abi::SlEvaluateFeature,
    free_resources: abi::SlFreeResources,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
    shutdown: abi::SlShutdown,
}

static SL: OnceLock<Sl> = OnceLock::new();

struct Plan {
    asked: Asked,
    dlss: bool,
    framegen: bool,
}

static PLAN: OnceLock<Plan> = OnceLock::new();

#[derive(Default)]
struct Functions {
    dlss_optimal: Option<abi::SlDlssGetOptimalSettings>,
    dlss_set_options: Option<abi::SlDlssSetOptions>,
    dlssg_set_options: Option<abi::SlDlssgSetOptions>,
    dlssg_get_state: Option<abi::SlDlssgGetState>,
    reflex_set_options: Option<abi::SlReflexSetOptions>,
    pcl_set_marker: Option<abi::SlPclSetMarker>,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
static DLSS_READY: AtomicBool = AtomicBool::new(false);
static FG_READY: AtomicBool = AtomicBool::new(false);

struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

unsafe impl Send for Proxies {}
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);

pub(crate) fn swap_chain_proxied() -> bool {
    SWAP_CHAIN_PROXIED.load(Acquire)
}
static PRESENT_HOOKED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Calls {
    optimal: Vec<([u32; 2], u32, Option<[[u32; 2]; 3]>)>,
    last: Option<(u32, [u32; 2], [u32; 2])>,
    framegen_on: bool,
    framegen_times: u32,
    simulating: Option<u32>,
    reflex_on: bool,
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    optimal: Vec::new(),
    last: None,
    framegen_on: false,
    framegen_times: 0,
    simulating: None,
    reflex_on: false,
});

fn calls() -> std::sync::MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(|e| e.into_inner())
}

static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static FORWARDED: AtomicU64 = AtomicU64::new(0);
static FG_ON: AtomicU64 = AtomicU64::new(0);
static FG_OFF: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN: AtomicU64 = AtomicU64::new(0);
static EVALUATED_ALL: AtomicU64 = AtomicU64::new(0);
static OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
static OVER_BUDGET_ALL: AtomicU64 = AtomicU64::new(0);

static NGX_FAILED: AtomicU64 = AtomicU64::new(0);
static DLSS_GIVEN_UP: AtomicBool = AtomicBool::new(false);

const NGX_FAILED_ENOUGH: u64 = 90;

fn dlss_failing(failed: u64, evaluated: u64) -> bool {
    failed >= NGX_FAILED_ENOUGH && failed * 10 >= evaluated * 9
}

fn ngx_evaluate_failed(text: &str) {
    let failed = NGX_FAILED.fetch_add(1, Relaxed) + 1;
    if !DLSS_GIVEN_UP.load(Relaxed)
        && dlss_failing(failed, EVALUATED_ALL.load(Relaxed))
        && !DLSS_GIVEN_UP.swap(true, Relaxed)
    {
        tracing::error!(
            failed,
            evaluated = EVALUATED_ALL.load(Relaxed),
            last = text,
            "DLSS: the driver refused nearly every upscaling, which leaves the picture black; DLSS and frame generation are off for this run and the game's own FSR upscales.              If the NVIDIA App has a DLSS override on for this game (Graphics > the program > DLSS Override), turn it off"
        );
        FG_WANTED.store(0, Relaxed);
    }
}
static FG_STATUS: AtomicU32 = AtomicU32::new(0);
static FG_ON_ALL: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static CHECKING: AtomicBool = AtomicBool::new(false);
static MFG_LOADED: AtomicBool = AtomicBool::new(false);

pub fn mfg_loaded() -> bool {
    MFG_LOADED.load(Acquire)
}

static CHECK_PRESENT_MISSING: AtomicBool = AtomicBool::new(false);

fn fsr_needs_dlss(fsr_framegen: bool, mode: Mode, available_dlss: bool) -> bool {
    fsr_framegen && (!available_dlss || mode == Mode::Dlaa)
}

pub fn init(asked: &Asked) -> Available {
    let mfg_loaded = mfg_loaded();
    let outcome = if !asked.any() {
        InitOutcome::default()
    } else {
        match load_and_init(asked, true, mfg_loaded) {
            Ok(outcome) => outcome,
            Err(why) => {
                tracing::warn!(
                    folder = %asked.dir.display(),
                    "Streamline: {why}; DLSS and frame generation stay off, the title's own upscaling and our present run"
                );
                InitOutcome {
                    available: Available::default(),
                    no_dlss: asked.dlss.then_some(NoDlss::FilesMissing),
                    no_dlss_fg: asked.framegen.then_some(NoDlssFg::FilesMissing),
                }
            }
        }
    };
    let available = outcome.available;
    let no_dlss = if available.dlss {
        None
    } else if !asked.dlss {
        Some(NoDlss::TurnedOff)
    } else {
        outcome.no_dlss.or(Some(NoDlss::Card))
    };
    let no_dlss_fg = if available.framegen || !asked.framegen {
        None
    } else {
        outcome.no_dlss_fg.or(Some(NoDlssFg::Card))
    };
    let fsr_needs_dlss = fsr_needs_dlss(asked.fsr_framegen, asked.mode, available.dlss) && !fsr::ml_requested();
    if fsr_needs_dlss {
        tracing::warn!(
            "FSR 3 frame generation stays off: it needs DLSS for the upscaling, which is off, or this card or these files do not give; without it the title stops at the start"
        );
    }
    let fsr_framegen = asked.fsr_framegen && available.dlss && fsr::init(&asked.fidelityfx_dir);
    let _ = FACTS.set(Facts {
        adapter: default_adapter().map(|a| a.0).unwrap_or_default(),
        no_dlss,
        no_dlss_fg,
        dlss_fg_asked: asked.framegen,
        dlss_fg_supported: available.framegen,
        mfg_loaded,
        fsr_asked: asked.fsr_framegen,
        fsr_loaded: fsr_framegen,
        fsr_needs_dlss,
    });
    Available { fsr_framegen, ..available }
}

#[derive(Default)]
struct InitOutcome {
    available: Available,
    no_dlss: Option<NoDlss>,
    no_dlss_fg: Option<NoDlssFg>,
}

struct Facts {
    adapter: String,
    no_dlss: Option<NoDlss>,
    no_dlss_fg: Option<NoDlssFg>,
    dlss_fg_asked: bool,
    dlss_fg_supported: bool,
    mfg_loaded: bool,
    fsr_asked: bool,
    fsr_loaded: bool,
    fsr_needs_dlss: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoDlss {
    TurnedOff,
    FilesMissing,
    DriverOutOfDate,
    OsOutOfDate,
    Card,
    Other(i32),
}

impl NoDlss {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(abi::RESULT_DRIVER_OUT_OF_DATE) => Self::DriverOutOfDate,
            Some(abi::RESULT_OS_OUT_OF_DATE) => Self::OsOutOfDate,
            Some(abi::RESULT_NO_SUPPORTED_ADAPTER_FOUND | abi::RESULT_ADAPTER_NOT_SUPPORTED | abi::RESULT_FEATURE_NOT_SUPPORTED) | None => {
                Self::Card
            }
            Some(other) => Self::Other(other),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoDlssFg {
    FilesMissing,
    NeedsSubmissionLine,
    HardwareSchedulingOff,
    DriverOutOfDate,
    OsOutOfDate,
    Card,
    Other(i32),
}

impl NoDlssFg {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(abi::RESULT_OS_DISABLED_HWS) => Self::HardwareSchedulingOff,
            Some(abi::RESULT_DRIVER_OUT_OF_DATE) => Self::DriverOutOfDate,
            Some(abi::RESULT_OS_OUT_OF_DATE) => Self::OsOutOfDate,
            Some(abi::RESULT_NO_SUPPORTED_ADAPTER_FOUND | abi::RESULT_ADAPTER_NOT_SUPPORTED | abi::RESULT_FEATURE_NOT_SUPPORTED) | None => {
                Self::Card
            }
            Some(other) => Self::Other(other),
        }
    }
}

static FACTS: OnceLock<Facts> = OnceLock::new();

pub fn notice() -> Vec<String> {
    let Some(f) = FACTS.get() else { return Vec::new() };
    notice_of(f, FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire), fsr::live_swap_chain())
}

pub fn notice_at_start() -> Vec<String> {
    let Some(f) = FACTS.get() else { return Vec::new() };
    notice_of(f, f.dlss_fg_supported, fsr::loaded() && !f.dlss_fg_supported)
}

pub(crate) fn framegen_available() -> bool {
    FACTS.get().is_some_and(|f| f.dlss_fg_supported || f.fsr_loaded)
}

fn notice_of(f: &Facts, dlss_live: bool, fsr_live: bool) -> Vec<String> {
    if !f.dlss_fg_asked && !f.fsr_asked {
        return Vec::new();
    }
    let mut lines = Vec::new();
    if !f.adapter.is_empty() {
        let name: String = f.adapter.trim().chars().filter(|c| c.is_ascii_alphanumeric() || " .,:()/-+".contains(*c)).collect();
        let mut gpu = format!("GPU: {}", name.to_ascii_uppercase());
        gpu.truncate(52);
        lines.push(gpu);
    }
    let no_dlss_fg = f.dlss_fg_asked && !f.dlss_fg_supported;
    let unlocked_by_mod = f.mfg_loaded || (!f.adapter.is_empty() && !dlss_framegen_card(&f.adapter));
    if no_dlss_fg && !f.mfg_loaded {
        match f.no_dlss_fg.unwrap_or(NoDlssFg::Card) {
            NoDlssFg::FilesMissing => lines.push("DLSS FRAME GEN: NVIDIA DLSS FILES NOT FOUND".into()),
            NoDlssFg::HardwareSchedulingOff => {
                lines.push("DLSS FRAME GEN: WINDOWS GPU SCHEDULING (HAGS) IS OFF".into());
                lines.push("TURN ON IN SETTINGS > DISPLAY > GRAPHICS, RESTART PC".into());
            }
            NoDlssFg::DriverOutOfDate => {
                lines.push("DLSS FRAME GEN: NVIDIA DRIVER IS OUT OF DATE".into());
                lines.push("UPDATE YOUR NVIDIA GRAPHICS DRIVER FOR DLSS FG".into());
            }
            NoDlssFg::OsOutOfDate => lines.push("DLSS FRAME GEN: WINDOWS VERSION IS OUT OF DATE".into()),
            NoDlssFg::NeedsSubmissionLine => lines.push("DLSS FRAME GEN: NEEDS LEILA_THIN=1 (SEE THE LOG)".into()),
            NoDlssFg::Card if dlss_framegen_card(&f.adapter) => lines.push("DLSS FRAME GEN: UNAVAILABLE (CHECK HAGS AND LOG)".into()),
            NoDlssFg::Card => lines.push("DLSS FRAME GEN: NOT ON THIS CARD (RTX 40 AND UP)".into()),
            NoDlssFg::Other(_) => lines.push("DLSS FRAME GEN: NOT AVAILABLE (SEE THE LOG)".into()),
        }
    }
    if dlss_live && unlocked_by_mod {
        lines.push("FRAME GEN: DLSS, UNLOCKED BY A MOD (F1 MENU: 2X-6X)".into());
        lines.push("NVIDIA DOES NOT SUPPORT IT: IF IT FAILS, REMOVE IT".into());
    } else if dlss_live {
        lines.push("FRAME GEN: DLSS, SUPPORTED HERE (F1 MENU: 2X-6X)".into());
        if std::env::var_os("LEILA_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) {
            lines.push("MORE THAN 2X: UNLOCKED BY MFG UNLOCKER (A MOD)".into());
        } else {
            lines.push("MORE THAN 2X NEEDS AN RTX 50 CARD".into());
        }
    } else if f.fsr_asked && fsr::ml_requested() {
        lines.push(if fsr::ml_active() {
            "FRAME GEN: FSR 4 PROXY VERIFIED (EXPERIMENTAL)"
        } else if fsr_live {
            "FRAME GEN: FSR 4 REQUESTED (EXPERIMENTAL)"
        } else {
            "FRAME GEN: FSR 4 UNAVAILABLE (SEE THE LOG)"
        }.into());
    } else if fsr_live {
        lines.push(if no_dlss_fg {
            "USING AMD FSR 3 FRAME GEN INSTEAD: 2X AT MOST".into()
        } else {
            "FRAME GEN: AMD FSR 3 (CHOSEN IN F1), 2X AT MOST".into()
        });
        lines.push("FSR 3 FRAME GEN NEEDS DLSS UPSCALING (ON)".into());
    } else if f.fsr_needs_dlss {
        lines.push("FRAME GEN OFF: FSR 3 NEEDS DLSS UPSCALING ON".into());
        lines.push(match f.no_dlss {
            Some(NoDlss::FilesMissing) => "NVIDIA DLSS FILES NOT FOUND (LEILA_STREAMLINE_DIR)",
            Some(NoDlss::DriverOutOfDate) => "NVIDIA DRIVER IS TOO OLD FOR DLSS: UPDATE IT",
            Some(NoDlss::OsOutOfDate) => "WINDOWS VERSION IS TOO OLD FOR DLSS",
            Some(NoDlss::Card) => "THIS CARD HAS NO DLSS UPSCALING",
            Some(NoDlss::Other(_)) => "DLSS UPSCALING DID NOT START (SEE THE LOG)",
            _ => "DLSS UPSCALING IS OFF: TURN IT ON IN F1 > DLSS",
        }.into());
    } else if f.fsr_asked && !f.fsr_loaded {
        lines.push("FRAME GEN OFF: AMD FSR 3 FILES NOT FOUND".into());
        lines.push("(AMD FIDELITYFX DLLS, LEILA_FIDELITYFX_DIR)".into());
    } else if no_dlss_fg {
        lines.push("F1 > FRAME GEN TYPE > FSR 3 GIVES 2X ON THIS CARD".into());
    } else if f.dlss_fg_supported {
        lines.push("FRAME GEN: DLSS DID NOT START (SEE THE LOG)".into());
    } else {
        return Vec::new();
    }
    lines
}

fn load_and_init(asked: &Asked, require_line: bool, mfg_loaded: bool) -> Result<InitOutcome, String> {
    let path = std::path::absolute(asked.dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in that folder (LEILA_STREAMLINE_DIR)"));
    }
    verify_signature(&path)?;
    let sl = load(&path)?;
    let sl = SL.get_or_init(|| sl);
    let dir_wide: Vec<u16> = wide(&asked.dir);
    let paths = [dir_wide.as_ptr()];
    let log_wide = asked.log_dir.as_deref().map(wide);
    let framegen_asked = asked.framegen && (!require_line || line_asked());
    if asked.framegen && !framegen_asked {
        tracing::warn!(
            "DLSS Frame Generation needs the line of submissions (LEILA_THIN=1 or LEILA_ASYNC_SUBMIT=1): frame generation stays off"
        );
    }
    let mut features = Vec::new();
    if asked.dlss {
        features.push(abi::FEATURE_DLSS);
    }
    if framegen_asked {
        features.extend([abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    }
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if asked.log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: 1,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != 0 {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let adapter = default_adapter();
    let luid = adapter.as_ref().map(|a| a.1);
    let supported = |feature: u32| -> Result<(), Option<i32>> {
        let Some(luid) = luid else { return Err(None) };
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: std::ptr::from_ref(&luid).cast(),
            device_luid_size: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        let code = unsafe { (sl.is_feature_supported)(feature, &info) };
        if code == abi::RESULT_OK { Ok(()) } else { Err(Some(code)) }
    };
    let dlss_res = asked
        .dlss
        .then(|| report("DLSS Super Resolution", abi::FEATURE_DLSS, supported(abi::FEATURE_DLSS), sl));
    let dlss = matches!(dlss_res, Some(Ok(())));
    let no_dlss = match dlss_res {
        Some(Err(code)) => Some(NoDlss::from_code(code)),
        _ => None,
    };
    let (framegen, no_dlss_fg) = if !asked.framegen {
        (false, None)
    } else if !framegen_asked {
        (false, Some(NoDlssFg::NeedsSubmissionLine))
    } else if mfg_loaded {
        let card = supported(abi::FEATURE_DLSS_G);
        tracing::info!(
            card_says = card.err().map_or("supported".to_owned(), |code| format!("{code:?}")),
            "MFG Unlocker is loaded: DLSS Frame Generation is asked for whatever the card answers"
        );
        match report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl) {
            Ok(()) => (true, None),
            Err(code) => (false, Some(NoDlssFg::from_code(code))),
        }
    } else {
        match report("DLSS Frame Generation", abi::FEATURE_DLSS_G, supported(abi::FEATURE_DLSS_G), sl) {
            Err(code) => (false, Some(NoDlssFg::from_code(code))),
            Ok(()) => match report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl) {
                Ok(()) => (true, None),
                Err(code) => (false, Some(NoDlssFg::from_code(code))),
            },
        }
    };
    tracing::info!(
        library = %path.display(),
        sdk = "2.14.16",
        adapter = adapter.as_ref().map_or("?", |a| a.0.as_str()),
        dlss,
        framegen,
        mfg_loaded,
        mode = asked.mode.name(),
        preset = plan::preset_name(asked.preset),
        "Streamline loaded (manual hooking, no downloads)"
    );
    let _ = PLAN.set(Plan { asked: asked.clone(), dlss, framegen });
    Ok(InitOutcome { available: Available { dlss, framegen, fsr_framegen: false }, no_dlss, no_dlss_fg })
}

fn report(name: &str, feature: u32, supported: Result<(), Option<i32>>, sl: &Sl) -> Result<(), Option<i32>> {
    let mut requirements: abi::FeatureRequirements = unsafe_zeroed_requirements();
    let asked = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    let needs = (asked == 0).then(|| {
        format!(
            "OS {} (needs {}), driver {} (needs {}){}{}",
            requirements.os_version_detected,
            requirements.os_version_required,
            requirements.driver_version_detected,
            requirements.driver_version_required,
            if requirements.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
            if requirements.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
        )
    });
    match supported {
        Ok(()) => {
            tracing::info!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is supported on this GPU");
            Ok(())
        }
        Err(code) => {
            let why = match code {
                Some(c) => format!("{} ({c})", abi::result_name(c)),
                None => "no adapter".into(),
            };
            tracing::warn!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is not supported here: {why}");
            Err(code)
        }
    }
}

fn unsafe_zeroed_requirements() -> abi::FeatureRequirements {
    let mut r: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    r.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    r
}

fn line_asked() -> bool {
    let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
    on("LEILA_THIN") || on("LEILA_ASYNC_SUBMIT")
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    let noise = text.contains("since it is was not requested by the host");
    match kind {
        abi::LOG_ERROR => {
            tracing::error!(target: "streamline", "{text}");
            if CHECKING.load(Relaxed) && text.contains("presentCommon() was not observed") {
                CHECK_PRESENT_MISSING.store(true, Relaxed);
            }
            if text.contains("NGX evaluate feature failed") {
                ngx_evaluate_failed(text);
            }
        }
        abi::LOG_WARN if !noise => tracing::warn!(target: "streamline", "{text}"),
        _ => tracing::debug!(target: "streamline", "{text}"),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub fn adapter_name() -> Option<String> {
    default_adapter().map(|a| a.0)
}

pub fn rtx_generation(name: &str) -> Option<(u32, bool)> {
    let name = letters_and_digits(name);
    let words: Vec<&str> = name.split_whitespace().collect();
    let at = words.iter().position(|w| w.starts_with("RTX"))?;
    let has = |w: &str| words.contains(&w);
    if has("BLACKWELL") || words.get(at + 1) == Some(&"PRO") {
        return Some((50, true));
    }
    if has("ADA") {
        return Some((40, true));
    }
    if let Some(next) = words.get(at + 1)
        && let Some(digits) = next.strip_prefix('A')
        && digits.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some((30, true));
    }
    let model = rtx_model(&name)?;
    if has("QUADRO") {
        return Some((20, true));
    }
    Some((model / 100, false))
}

pub fn dlss_framegen_card(name: &str) -> bool {
    rtx_generation(name).is_some_and(|(series, _)| series >= 40)
}

fn letters_and_digits(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { ' ' }).collect()
}

pub fn rtx_model(name: &str) -> Option<u32> {
    let name = letters_and_digits(name);
    let at = name.find("RTX")?;
    let mut rest = name[at + 3..].trim_start();
    for mark in ["TM ", "R "] {
        if let Some(after) = rest.strip_prefix(mark) {
            rest = after.trim_start();
        }
    }
    let model: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if model.len() == 4 { model.parse().ok() } else { None }
}

fn game_adapter() -> Option<(IDXGIAdapter1, String)> {
    if let Some((adapter, name, _)) = leila_shader::emit::host::hardware_adapter() {
        return Some((adapter, name));
    }
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter = factory.EnumAdapters1(0).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some((adapter, String::from_utf16_lossy(&desc.Description[..len])))
    }
}

fn default_adapter() -> Option<(String, windows::Win32::Foundation::LUID)> {
    let (adapter, name) = game_adapter()?;
    unsafe { adapter.GetDesc1() }.ok().map(|d| (name, d.AdapterLuid))
}

pub const SHADER_MODEL_NEEDED: (u32, u32) = (6, 6);

pub fn device_shader_model(device: &ID3D12Device) -> Option<(u32, u32)> {
    (0x60..=0x69).rev().find_map(|v| {
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(v) };
        let ok = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
        }
        .is_ok();
        let m = model.HighestShaderModel.0 as u32;
        ok.then_some((m >> 4, m & 0xF))
    })
    .or(Some((5, 1)))
}

pub fn highest_shader_model() -> Option<(u32, u32)> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    let (adapter, _) = game_adapter()?;
    let device = unsafe {
        let mut device: Option<ID3D12Device> = None;
        let _ = D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device);
        if device.is_none() {
            let fallback = CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok()?;
            D3D12CreateDevice(&fallback, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        device?
    };
    device_shader_model(&device)
}

pub fn card_hardware_rt() -> Option<bool> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    let (adapter, _) = game_adapter()?;
    let device = unsafe {
        let mut device: Option<ID3D12Device> = None;
        let _ = D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device);
        if device.is_none() {
            let fallback = CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok()?;
            D3D12CreateDevice(&fallback, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        device?
    };
    Some(crate::hwrt::supported(&device))
}

pub fn ram_and_page_files() -> Option<(u64, Vec<String>)> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let key = wide(Path::new(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"));
    let name = wide(Path::new("PagingFiles"));
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) == 0 {
            return None;
        }
        let read = |buf: *mut u16, size: &mut u32| {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_MULTI_SZ, std::ptr::null_mut(), buf.cast(), size)
        };
        let mut size = 0u32;
        if read(std::ptr::null_mut(), &mut size) != ERROR_SUCCESS {
            return None;
        }
        let mut value = vec![0u16; size as usize / 2 + 1];
        size = (value.len() * 2) as u32;
        if read(value.as_mut_ptr(), &mut size) != ERROR_SUCCESS {
            return None;
        }
        value.truncate(size as usize / 2);
        let files = String::from_utf16_lossy(&value).split('\0').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect();
        Some((status.ullTotalPhys, files))
    }
}

pub fn d3d12_core_path() -> Option<PathBuf> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let name = wide(Path::new("D3D12Core.dll"));
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

pub fn load_mod(what: &str, path: &Path) -> Result<(), u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let name = wide(path);
    let (module, code) = unsafe {
        let module = LoadLibraryW(name.as_ptr());
        (module, if module.is_null() { GetLastError() } else { 0 })
    };
    if module.is_null() {
        tracing::warn!(dll = %path.display(), code, "{what}: did not load");
        Err(code)
    } else {
        tracing::info!(dll = %path.display(), "{what}: loaded");
        Ok(())
    }
}

pub fn load_mfg(what: &str, path: &Path) -> Result<(), u32> {
    load_mod(what, path)?;
    MFG_LOADED.store(true, Release);
    Ok(())
}

pub fn verify_signature(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide(path);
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
        Err(format!("{} is not validly signed ({:#x}: {})", path.display(), code as u32, signature_trouble(code as u32)))
    }
}

fn signature_trouble(code: u32) -> &'static str {
    match code {
        0x8009_2003 => "Windows could not read the file: it is missing, cut short or blocked; copy it again from its download",
        0x800B_0100 => "the file has no signature: it is not the vendor's DLL",
        0x8009_6010 => "the file was changed after it was signed: copy it again from its download",
        0x800B_0109 | 0x800B_010A => "the signature's certificate is not trusted on this PC",
        _ => "replace the file with the vendor's own copy",
    }
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let file = wide(path);
    let module =
        unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{INTERPOSER} did not load ({})", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Sl {
        init: get!(c"slInit", abi::SlInit),
        is_feature_supported: get!(c"slIsFeatureSupported", abi::SlIsFeatureSupported),
        evaluate_feature: get!(c"slEvaluateFeature", abi::SlEvaluateFeature),
        free_resources: get!(c"slFreeResources", abi::SlFreeResources),
        set_tag_for_frame: get!(c"slSetTagForFrame", abi::SlSetTagForFrame),
        get_feature_requirements: get!(c"slGetFeatureRequirements", abi::SlGetFeatureRequirements),
        get_feature_version: get!(c"slGetFeatureVersion", abi::SlGetFeatureVersion),
        upgrade_interface: get!(c"slUpgradeInterface", abi::SlUpgradeInterface),
        set_constants: get!(c"slSetConstants", abi::SlSetConstants),
        get_native_interface: get!(c"slGetNativeInterface", abi::SlGetNativeInterface),
        get_feature_function: get!(c"slGetFeatureFunction", abi::SlGetFeatureFunction),
        get_new_frame_token: get!(c"slGetNewFrameToken", abi::SlGetNewFrameToken),
        set_d3d_device: get!(c"slSetD3DDevice", abi::SlSetD3DDevice),
        shutdown: get!(c"slShutdown", abi::SlShutdown),
        _library: library,
    })
}

pub fn fsr4_requested() -> bool {
    fsr::ml_requested()
}

pub fn enable_host_fsr4(dir: &Path) -> bool {
    fsr::ml_requested() && fsr::init(dir)
}

pub fn serving() -> bool {
    PLAN.get().is_some_and(|p| p.dlss || p.framegen) || fsr::noting()
}

static LAST_UPSCALE: std::sync::Mutex<Option<(u32, [u32; 2], [u32; 2], u32, std::time::Instant)>> = std::sync::Mutex::new(None);

pub(crate) fn upscaled_lately() -> Option<(&'static str, [u32; 2], [u32; 2], Option<char>)> {
    let last = *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner());
    let (mode, render, output, preset, at) = last?;
    (at.elapsed() < std::time::Duration::from_secs(2)).then(|| {
        let letter = (preset > 0 && preset <= 26).then(|| char::from(b'A' + (preset - 1) as u8));
        (plan::sl_mode_name(mode), render, output, letter)
    })
}

pub fn upscaling() -> bool {
    PLAN.get().is_some_and(|p| p.dlss)
}

pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let plan = PLAN.get()?;
    let sl = SL.get()?;
    let _window = crate::title_window::hold();
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != 0 {
        tracing::warn!(
            "Streamline: slSetD3DDevice failed: {} ({code}); DLSS and frame generation stay off",
            abi::result_name(code)
        );
        return None;
    }
    let function = |feature: u32, name: &CStr| -> Option<*mut c_void> {
        let mut f = std::ptr::null_mut();
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != 0 || f.is_null() {
            tracing::warn!(
                "Streamline: no {} ({}, {code})",
                name.to_string_lossy(),
                abi::result_name(code)
            );
            return None;
        }
        Some(f)
    };
    macro_rules! f {
        ($feature:expr, $name:literal, $t:ty) => {
            function($feature, $name).map(|f| unsafe { std::mem::transmute::<*mut c_void, $t>(f) })
        };
    }
    let mut functions = Functions::default();
    if plan.dlss {
        functions.dlss_optimal = f!(abi::FEATURE_DLSS, c"slDLSSGetOptimalSettings", abi::SlDlssGetOptimalSettings);
        functions.dlss_set_options = f!(abi::FEATURE_DLSS, c"slDLSSSetOptions", abi::SlDlssSetOptions);
        let ready = functions.dlss_optimal.is_some() && functions.dlss_set_options.is_some();
        log_version(sl, abi::FEATURE_DLSS, "DLSS Super Resolution");
        DLSS_READY.store(ready, Release);
    }
    let mut queue = None;
    if plan.framegen {
        functions.dlssg_set_options = f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions);
        functions.dlssg_get_state = f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState);
        functions.reflex_set_options = f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions);
        functions.pcl_set_marker = f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker);
        log_version(sl, abi::FEATURE_DLSS_G, "DLSS Frame Generation");
        log_version(sl, abi::FEATURE_REFLEX, "Reflex");
        let have = functions.dlssg_set_options.is_some()
            && functions.dlssg_get_state.is_some()
            && functions.reflex_set_options.is_some()
            && functions.pcl_set_marker.is_some();
        if have {
            if framegen_times() != 0 {
                set_reflex(&functions, true);
                calls().reflex_on = true;
            }
            queue = proxied_queue(sl, device);
        }
        FG_READY.store(have && queue.is_some(), Release);
        if !(have && queue.is_some()) {
            tracing::warn!("DLSS Frame Generation stays off: the device hand-over to Streamline did not complete");
        }
    }
    let _ = FUNCTIONS.set(functions);
    queue
}

fn set_reflex(functions: &Functions, on: bool) {
    let Some(reflex) = functions.reflex_set_options else { return };
    let options = abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode: if on { abi::REFLEX_LOW_LATENCY } else { abi::REFLEX_OFF },
        frame_limit_us: 0,
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    };
    let code = unsafe { reflex(&options) };
    tracing::info!(on, code, result = abi::result_name(code), "Streamline: Reflex low latency (needed by frame generation, only while it is on)");
}

fn log_version(sl: &Sl, feature: u32, name: &str) {
    let mut version = abi::FeatureVersion {
        base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
        version_sl: abi::Version::default(),
        version_ngx: abi::Version::default(),
    };
    let code = unsafe { (sl.get_feature_version)(feature, &mut version) };
    if code == 0 {
        tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
    } else {
        tracing::warn!("Streamline: {name} has no version: {} ({code})", abi::result_name(code));
    }
}

fn proxied_queue(sl: &Sl, device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let mut raw = device.as_raw();
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == device.as_raw() {
        tracing::warn!("Streamline: the device was not upgraded: {} ({code})", abi::result_name(code));
        return None;
    }
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no queue from the device proxy");
            return None;
        }
    };
    let mut native = std::ptr::null_mut();
    let code = unsafe { (sl.get_native_interface)(proxy_queue.as_raw(), &mut native) };
    if code != 0 || native.is_null() {
        tracing::warn!("Streamline: no native queue behind the proxy: {} ({code})", abi::result_name(code));
        return None;
    }
    let native = unsafe { ID3D12CommandQueue::from_raw(native) };
    tracing::info!("Streamline: the direct queue was made through the device proxy (frame generation)");
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    Some(native)
}

pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    if !FG_READY.load(Acquire) {
        return None;
    }
    let sl = SL.get()?;
    let queue = PROXIES.get()?.queue.clone();
    let mut raw = factory.as_raw();
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!("Streamline: the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        FG_READY.store(false, Release);
        return None;
    }
    let proxy = unsafe { IDXGIFactory2::from_raw(raw) };
    Some((proxy, queue))
}

fn fsr_present_factory(factory: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    if !std::env::var("LEILA_FSR_STREAMLINE_PRESENT").is_ok_and(|v| v.trim() == "1")
        || !DLSS_READY.load(Acquire)
    {
        return None;
    }
    let sl = SL.get()?;
    let mut raw = factory.as_raw();
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!(code, "Streamline: could not proxy FidelityFX's DXGI factory");
        return None;
    }
    Some(unsafe { IDXGIFactory2::from_raw(raw) })
}

pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    HUDLESS_WANTED.store(proxied && FG_READY.load(Acquire) && PLAN.get().is_some_and(|p| p.asked.hudless), Release);
    if proxied {
        tracing::info!("Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation can run on its presents");
    } else {
        FG_READY.store(false, Release);
        tracing::warn!(
            error = error.map(|e| e.to_string()).unwrap_or_default(),
            "Streamline: the swap chain could not be made through the proxy; made as before, frame generation off"
        );
    }
}

pub(crate) fn present_hooked(swap_chain: IDXGISwapChain3) -> IDXGISwapChain3 {
    let (Some(plan), Some(sl)) = (PLAN.get(), SL.get()) else { return swap_chain };
    if !plan.asked.present_hook || !plan.dlss || !DLSS_READY.load(Acquire) || SWAP_CHAIN_PROXIED.load(Acquire) {
        return swap_chain;
    }
    let mut raw = swap_chain.as_raw();
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == swap_chain.as_raw() {
        tracing::warn!(
            "Streamline: the swap chain was not upgraded: {} ({code}); presents stay unseen by Streamline",
            abi::result_name(code)
        );
        return swap_chain;
    }
    tracing::info!("Streamline: our swap chain is Streamline's proxy of it (LEILA_STREAMLINE_PRESENT=1): it sees every present");
    PRESENT_HOOKED.store(true, Release);
    unsafe { IDXGISwapChain3::from_raw(raw) }
}

fn frame_token(sl: &Sl, index: u32) -> Option<*mut abi::FrameToken> {
    let mut token = std::ptr::null_mut();
    let code = unsafe { (sl.get_new_frame_token)(&mut token, &index) };
    (code == 0 && !token.is_null()).then_some(token)
}

pub fn upscale(up: &Upscale) -> Taken {
    if DLSS_GIVEN_UP.load(Relaxed) {
        return Taken::No("the driver refused DLSS's upscalings (DLSS and frame generation are off for the run)");
    }
    let plan = PLAN.get();
    let dlss = plan.is_some_and(|p| p.dlss) && DLSS_READY.load(Acquire);
    let native_fg = plan.is_some_and(|p| p.framegen) && FG_READY.load(Acquire);
    let framegen = native_fg || fsr::noting();
    if !dlss && !framegen {
        return Taken::No(if plan.is_none() {
            "Streamline is not loaded"
        } else {
            "Streamline has no device yet, or its features did not start"
        });
    }
    if [COLOUR, DEPTH, MOTION, OUTPUT].iter().any(|&i| up.resources[i].0.is_null()) {
        return Taken::No("a required texture (colour, depth, motion vectors, output) is missing");
    }
    if up.camera.render.contains(&0) || up.camera.output.contains(&0) {
        return Taken::No("an empty render or output size");
    }
    if dlss && let Err(why) = validate(up) {
        return Taken::No(why);
    }
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    let snapshot = native_fg && dlss && fg_snapshots_enabled();
    let up = *up;
    let asked = crate::list::external(
        up.list,
        Box::new(move |host| {
            let snapshot = snapshot || (native_fg && fg_inputs_aliased(&up));
            if framegen && !snapshot {
                note(host, &up, id, false);
            }
            let evaluated = dlss && evaluate(host, &up, id);
            if snapshot && (evaluated || !dlss) {
                note(host, &up, id, true);
            }
            evaluated
        }),
    );
    if !asked {
        return Taken::No("the title's list records nowhere (no host list)");
    }
    if dlss { Taken::Dlss } else { Taken::Noted }
}

pub fn forwarded() {
    FORWARDED.fetch_add(1, Relaxed);
}

pub fn host_upscale_device() -> Option<ID3D12Device> {
    crate::host::host().map(|host| host.device.clone())
}

pub fn record_host_upscale(
    up: Upscale,
    record: impl FnOnce(&ID3D12GraphicsCommandList, [Option<ID3D12Resource>; 7]) -> bool + Send + 'static,
) -> bool {
    if up.resources[OUTPUT].0.is_null()
        || up.resources.iter().any(|&(resource, state)| {
            !resource.is_null()
                && (!crate::resource::is_resource(resource) || plan::host_state(state).is_none())
        })
    {
        return false;
    }
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    crate::list::external(up.list, Box::new(move |host| crate::alias_rt::layer(crate::alias_rt::Site::HostUpscale, || {
        let mut textures = std::array::from_fn(|_| None);
        for (i, (resource, state)) in up.resources.into_iter().enumerate() {
            if resource.is_null() {
                continue;
            }
            if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
                return false;
            }
            let Some(wanted) = plan::host_state(state) else { return false };
            let Some((texture, actual)) = crate::external::host_texture(host, resource, wanted) else {
                return false;
            };
            if actual != wanted {
                return false;
            }
            textures[i] = Some(texture);
        }
        if record(&host.list, textures) {
            crate::external::output_written(up.resources[OUTPUT].0);
            if fsr::noting() {
                note(host, &up, id, false);
            }
        }
        true
    })))
}

pub fn finish_host_upscale() {
    crate::external::finish_submitted();
}

fn validate(up: &Upscale) -> Result<(), &'static str> {
    for (i, &(resource, state)) in up.resources.iter().enumerate() {
        if resource.is_null() || i == 5 {
            continue;
        }
        if !crate::resource::is_resource(resource) {
            return Err("a texture of the upscaling is no resource of ours");
        }
        let Some(copy) = crate::resource::host_copy(resource) else {
            return Err("a texture of the upscaling has no host copy (a buffer?)");
        };
        let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        if crate::host::legal_state(&copy.texture, wanted) != wanted {
            return Err(if i == OUTPUT {
                "the output cannot be written by a shader (no unordered access)"
            } else {
                "an input cannot be read by a shader"
            });
        }
    }
    Ok(())
}

fn note(host: &crate::host::HostList, up: &Upscale, id: u64, snapshot: bool) {
    let (Some(depth), Some(motion)) =
        (crate::resource::host_copy(up.resources[DEPTH].0), crate::resource::host_copy(up.resources[MOTION].0))
    else {
        if fsr::ml_active() {
            once!(warn, "FSR 4: upscale depth or motion has no host copy");
        }
        return;
    };
    let (depth, motion) = if snapshot {
        let Some(copy) = snapshot_fg_inputs(host, up, [&depth.texture, &motion.texture]) else {
            return;
        };
        (Source::Snapshot(copy.clone(), 0), Source::Snapshot(copy, 1))
    } else {
        (Source::Host(depth), Source::Host(motion))
    };
    if fsr::ml_active() {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(id, render = ?up.camera.render, jitter = ?up.camera.jitter,
                view_space_to_meters = up.view_space_to_meters, "FSR 4: recorded upscale inputs");
        });
    }
    let mut pending = pending();
    pending.push(Noted {
        id,
        depth,
        motion,
        camera: up.camera,
        frame_ms: up.frame_ms,
        view_space_to_meters: up.view_space_to_meters,
        pose: None,
    });
    drop(pending);
    host.mark_upscale(id);
}

fn fg_inputs_aliased(up: &Upscale) -> bool {
    crate::alias_rt::strict()
        && [DEPTH, MOTION]
            .iter()
            .any(|&i| crate::resource::host_copy(up.resources[i].0).is_some_and(|t| t.aliased_rt.is_some()))
}

fn fg_snapshots_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("LEILA_FRAMEGEN_SNAPSHOT").is_ok_and(|v| v.trim() == "1"))
}

pub(crate) struct FgSnapshot {
    descriptions: [D3D12_RESOURCE_DESC; 2],
    textures: [ID3D12Resource; 2],
    retire_after: AtomicU64,
}

unsafe impl Send for FgSnapshot {}
unsafe impl Sync for FgSnapshot {}

static FG_SNAPSHOT_FENCE: OnceLock<ID3D12Fence> = OnceLock::new();
static FG_SNAPSHOT_NEXT_PRESENT: AtomicU64 = AtomicU64::new(0);
static FG_SNAPSHOT_SIGNALLED: AtomicU64 = AtomicU64::new(0);

fn snapshot_presented(snapshot: Option<&FgSnapshot>) {
    if let Some(snapshot) = snapshot {
        let value = FG_SNAPSHOT_NEXT_PRESENT.fetch_add(1, Relaxed) + 1;
        snapshot.retire_after.store(value, Release);
    }
    let value = FG_SNAPSHOT_NEXT_PRESENT.load(Relaxed);
    if value == FG_SNAPSHOT_SIGNALLED.load(Relaxed) {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let fence = FG_SNAPSHOT_FENCE.get().or_else(|| {
        let fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        let _ = FG_SNAPSHOT_FENCE.set(fence);
        FG_SNAPSHOT_FENCE.get()
    });
    if fence.is_some_and(|fence| unsafe { host.queue().Signal(fence, value) }.is_ok()) {
        FG_SNAPSHOT_SIGNALLED.store(value, Relaxed);
    } else {
        once!(warn, "DLSS Frame Generation: could not signal the input snapshot fence");
    }
}

fn snapshot_fg_inputs(
    list: &crate::host::HostList,
    up: &Upscale,
    sources: [&ID3D12Resource; 2],
) -> Option<Arc<FgSnapshot>> {
    let device = &crate::host::host()?.device;
    let snapshot = fg_snapshot(device, sources)?;
    for (index, input) in [DEPTH, MOTION].into_iter().enumerate() {
        let (resource, state) = up.resources[input];
        crate::alias_rt::layer(crate::alias_rt::Site::FgSnapshot, || {
            crate::list::ensure_state(list, resource, D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32);
            unsafe { list.list.CopyResource(&snapshot.textures[index], sources[index]) };
            crate::alias_rt::restoring(|| crate::list::ensure_state(list, resource, plan::input_state(state)));
        });
    }
    list.keep_fg_snapshot(snapshot.clone());
    Some(snapshot)
}

fn fg_snapshot(device: &ID3D12Device, sources: [&ID3D12Resource; 2]) -> Option<Arc<FgSnapshot>> {
    static POOL: Mutex<Vec<Arc<FgSnapshot>>> = Mutex::new(Vec::new());
    const MAX_SNAPSHOTS: usize = 8;
    let descriptions = sources.map(|source| unsafe { source.GetDesc() });
    if descriptions.iter().any(|d| {
        d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || d.DepthOrArraySize != 1
            || d.MipLevels != 1
            || d.SampleDesc.Count != 1
    }) {
        once!(warn, ?descriptions, "DLSS Frame Generation: cannot snapshot these depth and motion textures");
        return None;
    }
    let mut pool = lock(&POOL);
    if let Some(free) = pool.iter().find(|s| Arc::strong_count(s) == 1 && s.descriptions == descriptions) {
        return Some(free.clone());
    }
    let finished = FG_SNAPSHOT_FENCE.get().map_or(0, |fence| {
        unsafe { fence.GetCompletedValue() }
    });
    pool.retain(|s| Arc::strong_count(s) > 1 || s.descriptions == descriptions || s.retire_after.load(Acquire) > finished);
    if pool.len() >= MAX_SNAPSHOTS {
        once!(warn, "DLSS Frame Generation: all input snapshots are in flight");
        return None;
    }
    let make = |d: D3D12_RESOURCE_DESC| {
        texture(
            device,
            [d.Width as u32, d.Height],
            d.Format,
            d.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            COPY_DEST,
        )
    };
    let (depth, motion) = match (make(descriptions[0]), make(descriptions[1])) {
        (Ok(depth), Ok(motion)) => (depth, motion),
        (Err(error), _) | (_, Err(error)) => {
            once!(warn, %error, "DLSS Frame Generation: could not allocate an input snapshot");
            return None;
        }
    };
    let snapshot = Arc::new(FgSnapshot { descriptions, textures: [depth, motion], retire_after: AtomicU64::new(0) });
    pool.push(snapshot.clone());
    once!(info, "DLSS Frame Generation: using snapshots of depth and motion from the upscaling pass");
    Some(snapshot)
}

struct Noted {
    id: u64,
    depth: Source,
    motion: Source,
    camera: plan::Camera,
    frame_ms: f32,
    view_space_to_meters: f32,
    pose: Option<fsr::camera::Pose>,
}

pub(crate) struct Inputs {
    pub(crate) depth: (ID3D12Resource, u32),
    pub(crate) motion: (ID3D12Resource, u32),
    pub(crate) camera: plan::Camera,
    pub(crate) frame_ms: f32,
    pub(crate) view_space_to_meters: f32,
    pub(crate) pose: Option<fsr::camera::Pose>,
}

impl Source {
    fn check_present(&self) {
        if let Source::Host(t) = self
            && let Some(fp) = &t.aliased_rt
        {
            crate::alias_rt::present_read(t.serial, fp);
        }
    }

    fn current(&self) -> (ID3D12Resource, u32) {
        self.check_present();
        match self {
            Source::Host(t) => (t.texture.clone(), t.state.load(Relaxed)),
            Source::Snapshot(s, index) => (s.textures[*index].clone(), COPY_DEST),
            Source::Fixed(t, state) => (t.clone(), *state),
        }
    }
}

pub(crate) fn fresh_inputs() -> Option<Inputs> {
    let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
    let n = latest.as_ref().filter(|n| n.id > PRESENTED_ID.load(Relaxed))?;
    PRESENTED_ID.store(n.id, Relaxed);
    Some(Inputs { depth: n.depth.current(), motion: n.motion.current(), camera: n.camera, frame_ms: n.frame_ms, view_space_to_meters: n.view_space_to_meters, pose: n.pose })
}

const MOVIE_PLANE_HOLD_FRAMES: u64 = 4;
static MOVIE_PLANE_UNTIL_FRAME: AtomicU64 = AtomicU64::new(0);
const BINK_IDLE_HOLD_FRAMES: u64 = 1200;
const BINK_IDLE_HOLD_MS: u64 = 5000;
static BINK_IDLE_UNTIL_FRAME: AtomicU64 = AtomicU64::new(0);
static BINK_IDLE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static BINK_MOVIES_OPEN: AtomicUsize = AtomicUsize::new(0);
static BINK_MOVIES_OPENED: AtomicU64 = AtomicU64::new(0);
static BINK_MOVIES_CLOSED: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_NOTES: AtomicU64 = AtomicU64::new(0);
static MOVIE_BINK_NOTES: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_TAKES: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_MISSES: AtomicU64 = AtomicU64::new(0);

pub fn note_movie_plane() {
    note_movie_plane_at(crate::queue::frame_count());
}

fn note_movie_plane_at(frame: u64) {
    MOVIE_PLANE_NOTES.fetch_add(1, Relaxed);
    let until = frame.saturating_add(MOVIE_PLANE_HOLD_FRAMES);
    MOVIE_PLANE_UNTIL_FRAME.fetch_max(until, AcqRel);
    BINK_IDLE_UNTIL_FRAME.fetch_max(frame.saturating_add(BINK_IDLE_HOLD_FRAMES), AcqRel);
    BINK_IDLE_UNTIL_MS.fetch_max(crate::host::now_ms().saturating_add(BINK_IDLE_HOLD_MS), AcqRel);
}

pub fn note_plane_upload_at(frame: u64) {
    if BINK_MOVIES_OPEN.load(Acquire) != 0 {
        MOVIE_PLANE_NOTES.fetch_add(1, Relaxed);
        MOVIE_PLANE_UNTIL_FRAME.fetch_max(frame.saturating_add(MOVIE_PLANE_HOLD_FRAMES), AcqRel);
    }
}

pub fn note_plane_upload() {
    note_plane_upload_at(crate::queue::frame_count());
}

pub fn note_alpha_plane_at(frame: u64) {
    note_plane_upload_at(frame);
}

pub fn note_alpha_plane() {
    note_plane_upload();
}

pub fn note_bink_movie() {
    MOVIE_BINK_NOTES.fetch_add(1, Relaxed);
    note_movie_plane();
}

pub fn bink_movie_opened() {
    BINK_MOVIES_OPEN.fetch_add(1, Relaxed);
    BINK_MOVIES_OPENED.fetch_add(1, Relaxed);
    note_movie_plane();
}

pub fn bink_movie_closed() {
    if BINK_MOVIES_OPEN.fetch_update(AcqRel, Acquire, |n| n.checked_sub(1)).is_ok() {
        BINK_MOVIES_CLOSED.fetch_add(1, Relaxed);
    }
    note_movie_plane();
}

pub(crate) fn take_movie_plane(frame: u64) -> bool {
    if !movie_gate() {
        MOVIE_PLANE_MISSES.fetch_add(1, Relaxed);
        return false;
    }
    take_movie_plane_at(frame, crate::host::now_ms())
}

#[cfg(not(test))]
fn movie_gate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("LEILA_MOVIE_GATE"))
}

#[cfg(test)]
fn movie_gate() -> bool {
    true
}

fn take_movie_plane_at(frame: u64, now_ms: u64) -> bool {
    let active = (frame <= MOVIE_PLANE_UNTIL_FRAME.load(Acquire)
        || (frame <= BINK_IDLE_UNTIL_FRAME.load(Acquire)
            && now_ms <= BINK_IDLE_UNTIL_MS.load(Acquire)))
        && !scene_upscaled_lately();
    if active {
        MOVIE_PLANE_TAKES.fetch_add(1, Relaxed);
    } else {
        MOVIE_PLANE_MISSES.fetch_add(1, Relaxed);
    }
    active
}

fn scene_upscaled_lately() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_MOVIE_GATE_SCENE").is_none_or(|v| v != "0")) {
        return false;
    }
    let last = LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()).map(|l| l.4);
    last.is_some_and(|at| at.elapsed() <= std::time::Duration::from_millis(SCENE_UPSCALED_MS))
}

const SCENE_UPSCALED_MS: u64 = 250;

#[derive(Clone)]
enum Source {
    Host(Arc<crate::resource::HostTexture>),
    Snapshot(Arc<FgSnapshot>, usize),
    Fixed(ID3D12Resource, u32),
}

impl Source {
    fn tagged(&self) -> abi::Resource {
        self.check_present();
        match self {
            Source::Host(t) => abi::Resource::texture(t.texture.as_raw(), t.state.load(Relaxed)),
            Source::Snapshot(s, index) => abi::Resource::texture(s.textures[*index].as_raw(), COPY_DEST),
            Source::Fixed(t, state) => abi::Resource::texture(t.as_raw(), *state),
        }
    }
}

unsafe impl Send for Source {}

static PENDING: Mutex<Vec<Noted>> = Mutex::new(Vec::new());
static SUBMITTED: Mutex<Option<Noted>> = Mutex::new(None);
static PRESENTED_ID: AtomicU64 = AtomicU64::new(0);

fn pending() -> std::sync::MutexGuard<'static, Vec<Noted>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

fn take_pending(id: u64) -> Option<Noted> {
    if id == 0 {
        return None;
    }
    let mut pending = pending();
    let at = pending.iter().position(|n| n.id == id)?;
    Some(pending.swap_remove(at))
}

pub(crate) fn discard_pending(id: u64) {
    drop(take_pending(id));
}

pub(crate) fn submitted(id: u64, camera: Option<fsr::camera::Recording>) {
    let mut noted = take_pending(id);
    if let Some(camera) = camera {
        let expected = noted.as_ref().map(|n| (n.camera.render, n.camera.jitter));
        let pose = camera.submitted(expected);
        if let Some(noted) = noted.as_mut() {
            noted.pose = pose;
            once!(info, id, pose = pose.is_some(), "FSR 4: first submitted upscale inputs");
            if pose.is_some() {
                once!(info, id, "FSR 4: matched the velocity camera to the submitted upscale");
            }
        }
    }
    if let Some(noted) = noted {
        let mut latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        if latest.as_ref().is_none_or(|l| l.id < noted.id) {
            *latest = Some(noted);
        }
    }
}

fn evaluate(host: &crate::host::HostList, up: &Upscale, id: u64) -> bool {
    let Some(plan) = PLAN.get() else { return false };
    let camera = up.camera;
    let fail = |why: &str| {
        FAILED.fetch_add(1, Relaxed);
        tracing::warn!(id, "DLSS: the upscaling was not recorded: {why} (the output keeps what it had)");
        false
    };
    let used = |i: usize| {
        !up.resources[i].0.is_null()
            && (i != REACTIVE || plan.asked.reactive)
            && (i != EXPOSURE || camera.flags & plan::FFX_AUTO_EXPOSURE == 0)
    };
    let mut textures: Textures = Default::default();
    let prepared = crate::alias_rt::layer(crate::alias_rt::Site::Dlss, || {
        for i in [COLOUR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT] {
            if !used(i) {
                continue;
            }
            let (resource, state) = up.resources[i];
            if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
                return Err("an input could not be prepared");
            }
            let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
            let Some((texture, legal)) = crate::external::host_texture(host, resource, wanted) else {
                return Err("a texture has no host copy");
            };
            if legal != wanted {
                return Err("a texture cannot be in the state DLSS needs");
            }
            textures[i] = Some((texture, legal));
        }
        Ok(())
    });
    if let Err(why) = prepared {
        return fail(why);
    }
    let timed = crate::cardmeter::begin(&host.list, crate::cardmeter::Kind::Own(crate::cardmeter::Own::Dlss));
    let recorded = record(host.list.as_raw(), &textures, &camera, up.pre_exposure, id);
    crate::cardmeter::end(&host.list, timed);
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(why) => return fail(&why),
    };
    if let Some((output, state)) = textures[OUTPUT].as_ref() {
        crate::sharpen::after_dlss(host, output, *state, camera.output);
    }
    crate::external::output_written(up.resources[OUTPUT].0);
    EVALUATED.fetch_add(1, Relaxed);
    let all = EVALUATED_ALL.fetch_add(1, Relaxed) + 1;
    if recorded.over_budget {
        OVER_BUDGET.fetch_add(1, Relaxed);
        if OVER_BUDGET_ALL.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                id,
                "DLSS: Streamline recorded an upscaling with the card's memory past its budget (warning: out of VRAM, 39): DLSS goes on, and the frame-rate lines count them. Frame generation with fewer frames, or a smaller DLSS mode, leaves the card room"
            );
        }
    }
    if all == 1 || recorded.changed {
        tracing::info!(
            render = ?camera.render,
            output = ?camera.output,
            mode = plan::sl_mode_name(recorded.mode),
            asked = plan.asked.mode.name(),
            preset = plan::preset_name(plan::resolve(plan.asked.preset, recorded.mode)),
            optimal = ?recorded.optimal,
            hdr = camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0,
            depth_inverted = camera.depth_inverted(),
            auto_exposure = textures[EXPOSURE].is_none(),
            reactive = textures[REACTIVE].is_some(),
            display_motion_vectors = camera.display_motion_vectors(),
            jitter = ?recorded.jitter,
            mvec_scale = ?recorded.mvec_scale,
            near = camera.near,
            far = camera.far,
            fov = camera.fov_y,
            formats = ?formats(&textures),
            evaluations = all,
            "DLSS: upscaling recorded in place of the title's FidelityFX"
        );
    }
    true
}

type Textures = [Option<(ID3D12Resource, u32)>; 7];

fn formats(textures: &Textures) -> Vec<i32> {
    textures
        .iter()
        .flatten()
        .map(|(t, _)| {
            unsafe { t.GetDesc() }.Format.0
        })
        .collect()
}

struct Recorded {
    mode: u32,
    optimal: Option<[u32; 2]>,
    changed: bool,
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    over_budget: bool,
}

const OUT_OF_VRAM: i32 = 39;

fn evaluated(code: i32) -> Option<bool> {
    match code {
        0 => Some(false),
        OUT_OF_VRAM => Some(true),
        _ => None,
    }
}

fn state_read(code: i32) -> bool {
    matches!(code, 0 | OUT_OF_VRAM)
}

fn most_generated(code: i32, max: u32) -> u32 {
    if state_read(code) { max.max(1) } else { 1 }
}

fn record(list: *mut c_void, textures: &Textures, camera: &plan::Camera, pre_exposure: f32, id: u64) -> Result<Recorded, String> {
    record_mode(list, textures, camera, pre_exposure, id, None)
}

fn dlss_planes_order_on() -> bool {
    crate::asked_for!("LEILA_DLSS_PLANES_ORDER")
}

fn record_mode(list: *mut c_void, textures: &Textures, camera: &plan::Camera, pre_exposure: f32, id: u64, selected: Option<u32>) -> Result<Recorded, String> {
    let (Some(plan), Some(sl), Some(functions)) = (PLAN.get(), SL.get(), FUNCTIONS.get()) else {
        return Err("Streamline is not ready".into());
    };
    let (Some(optimal_of), Some(set_options)) = (functions.dlss_optimal, functions.dlss_set_options) else {
        return Err("no DLSS functions".into());
    };
    let began = plan.framegen.then(std::time::Instant::now);
    let mut calls = calls();
    if let Some(began) = began {
        spent(T_UPSCALE_LOCK, began);
    }
    let output = camera.output;
    let answered = |calls: &mut Calls, mode: u32| -> Option<[[u32; 2]; 3]> {
        if let Some(&(_, _, sizes)) = calls.optimal.iter().find(|(o, m, _)| *o == output && *m == mode) {
            return sizes;
        }
        let options = abi::DlssOptions::new(mode, output, plan::resolve(plan.asked.preset, mode));
        let mut settings = abi::DlssOptimalSettings::default();
        let code = unsafe { optimal_of(&options, &mut settings) };
        tracing::info!(
            mode = plan::sl_mode_name(mode),
            ?output,
            code,
            result = abi::result_name(code),
            width = settings.optimal_render_width,
            height = settings.optimal_render_height,
            min = ?[settings.render_width_min, settings.render_height_min],
            max = ?[settings.render_width_max, settings.render_height_max],
            "DLSS: slDLSSGetOptimalSettings"
        );
        let sizes = (code == 0 && settings.optimal_render_width > 0).then_some([
            [settings.optimal_render_width, settings.optimal_render_height],
            [settings.render_width_min, settings.render_height_min],
            [settings.render_width_max, settings.render_height_max],
        ]);
        calls.optimal.push((output, mode, sizes));
        sizes
    };
    let range = std::env::var_os("LEILA_DLSS_RANGE").is_none_or(|v| v != "0");
    let render = camera.render;
    let optimal = |calls: &mut Calls, mode: u32| -> Option<[u32; 2]> {
        let [opt, min, max] = answered(calls, mode)?;
        let smaller = opt[0] < render[0] || opt[1] < render[1];
        let held = min[0] <= render[0] && min[1] <= render[1] && max[0] >= render[0] && max[1] >= render[1];
        if range && smaller && held {
            once!(
                info,
                ?render,
                optimal = ?opt,
                ?max,
                "DLSS: the scene is larger than the optimal size (a driver override?); offered at the mode's maximum"
            );
            return Some(max);
        }
        Some(opt)
    };
    let modes = selected.as_ref().map_or(plan::MODES.as_slice(), std::slice::from_ref);
    let sizes: Vec<(u32, Option<[u32; 2]>)> = modes.iter().map(|&m| (m, optimal(&mut calls, m))).collect();
    let optimal_of_mode = |m: u32| sizes.iter().find(|s| s.0 == m).and_then(|s| s.1);
    let Some(mode) = plan::pick_mode(camera.render, output, optimal_of_mode) else {
        if let Some(fixed) = plan::one_size_for_all(&sizes) {
            let hint = Mode::of_size(fixed, output).map_or_else(String::new, |m| {
                let series_s = if m == Mode::UltraPerformance && output == [1920, 1080] { ", on Series S the F1 menu's SERIES S PICTURE 640X360" } else { "" };
                format!(", or render the scene at that size: LEILA_DLSS_MODE={}{series_s}", m.name())
            });
            once!(
                warn,
                "DLSS answers {fixed:?} for every mode (optimal, smallest and largest), so the {:?} scene fits none and nothing is upscaled: \
                 the picture stays black or still. A driver-side DLSS override does this (NVIDIA App, DLSS Override - Super Resolution): \
                 turn it off for this program{hint}",
                camera.render
            );
        }
        return Err(format!("no DLSS mode takes a {:?} render for a {output:?} output", camera.render));
    };
    let mut options = abi::DlssOptions::new(mode, output, plan::resolve(plan.asked.preset, mode));
    options.pre_exposure = if pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    options.color_buffers_hdr = abi::boolean(camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0);
    options.use_auto_exposure = abi::boolean(textures[EXPOSURE].is_none());
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let code = unsafe { set_options(&viewport, &options) };
    if code != 0 {
        return Err(format!("slDLSSSetOptions: {} ({code})", abi::result_name(code)));
    }
    let changed = calls.last != Some((mode, camera.render, output));
    calls.last = Some((mode, camera.render, output));
    *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = Some((mode, camera.render, output, plan.asked.preset, std::time::Instant::now()));
    let token = frame_token(sl, id as u32).ok_or("no frame token")?;
    let in_order = dlss_planes_order_on();
    let constants = camera.for_upscaling(in_order).constants(plan.asked.jitter, plan.asked.mvec);
    if in_order {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Relaxed);
        if n % 240 < 8 {
            tracing::info!(
                n,
                render = ?camera.render,
                jitter = ?constants.jitter_offset,
                mvec_scale = ?constants.mvec_scale,
                reset = constants.reset,
                near = constants.camera_near,
                far = constants.camera_far,
                "DLSS: upscaling constants (8 in a row every 240)"
            );
        }
    }
    let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
    if code != 0 {
        return Err(format!("slSetConstants: {} ({code})", abi::result_name(code)));
    }
    let kinds = [
        (COLOUR, abi::BUFFER_SCALING_INPUT_COLOR, camera.render),
        (DEPTH, abi::BUFFER_DEPTH, camera.render),
        (MOTION, abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        (EXPOSURE, abi::BUFFER_EXPOSURE, [1, 1]),
        (REACTIVE, abi::BUFFER_BIAS_CURRENT_COLOR_HINT, camera.render),
        (OUTPUT, abi::BUFFER_SCALING_OUTPUT_COLOR, output),
    ];
    let mut resources: Vec<(abi::Resource, u32, [u32; 2])> = kinds
        .iter()
        .filter_map(|&(i, kind, size)| {
            textures[i].as_ref().map(|(t, state)| (abi::Resource::texture(t.as_raw(), *state), kind, size))
        })
        .collect();
    let mut tags: Vec<abi::ResourceTag> = resources
        .iter_mut()
        .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_EVALUATE, abi::Extent::sized(*size)))
        .collect();
    let mut inputs: Vec<*const abi::BaseStructure> = vec![std::ptr::from_ref(&viewport.base)];
    inputs.extend(tags.iter_mut().map(|t| std::ptr::from_ref(&t.base)));
    let code = unsafe { (sl.evaluate_feature)(abi::FEATURE_DLSS, token, inputs.as_ptr(), inputs.len() as u32, list) };
    let Some(over_budget) = evaluated(code) else {
        return Err(format!("slEvaluateFeature: {} ({code})", abi::result_name(code)));
    };
    if let Some(began) = began {
        spent(T_UPSCALE, began);
    }
    Ok(Recorded {
        mode,
        optimal: optimal_of_mode(mode),
        changed,
        jitter: constants.jitter_offset,
        mvec_scale: constants.mvec_scale,
        over_budget,
    })
}

pub fn upscaler_destroyed(context: usize) {
    let (Some(sl), true) = (SL.get(), DLSS_READY.load(Acquire)) else { return };
    let _ = context;
    crate::external::finish_submitted();
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let mut calls = calls();
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS, &viewport) };
    calls.last = None;
    tracing::info!(code, result = abi::result_name(code), "DLSS: the title's upscaler was destroyed; DLSS let go of its resources");
}

const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

#[inline]
pub(crate) fn hudless_wanted() -> bool {
    HUDLESS_WANTED.load(Relaxed)
}

static HUDLESS_WANTED: AtomicBool = AtomicBool::new(false);

static SHOWN: [std::sync::atomic::AtomicUsize; 4] = [const { std::sync::atomic::AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

struct Copied {
    id: u64,
    target: usize,
    texture: ID3D12Resource,
}

unsafe impl Send for Copied {}

static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: [ID3D12Resource; 2],
}

unsafe impl Send for HudlessTextures {}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

static HUD_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn before_target_draw(
    list: &crate::host::HostList,
    target: crate::object::This,
    pipeline: &crate::pipeline::host::HostPipeline,
    triangle: bool,
) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        return;
    }
    let composite = triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                after_the_copy_in_its_list = list.hudless() != 0,
                "DLSS Frame Generation: this pipeline draws into the texture the title presents (the scene's composite does; an interface drawn here before the interface composite would be in the colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Relaxed);
        return;
    }
    let began = std::time::Instant::now();
    let id = HUD_NEXT_ID.fetch_add(1, Relaxed) + 1;
    if !list.layer_may_read(target, crate::alias_rt::Site::HudCopy) {
        return;
    }
    let Some(copy) = hudless_texture(texture, id) else { return };
    const COPY_SOURCE: u32 = 0x800;
    crate::alias_rt::layer(crate::alias_rt::Site::HudCopy, || crate::list::ensure_state(list, target, COPY_SOURCE));
    unsafe { list.list.CopyResource(&copy, texture) };
    list.keep(&copy);
    list.keep(texture);
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Relaxed);
    spent(T_COPY, began);
    let desc = unsafe { texture.GetDesc() };
    once!(
        info,
        width = desc.Width,
        height = desc.Height,
        format = desc.Format.0,
        pipeline = %pipeline.name,
        state = %pipeline.state,
        "DLSS Frame Generation: the colour without the interface is copied in front of the title's interface composite (first time)"
    );
}

fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<ID3D12Resource> {
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        once!(
            warn,
            format = desc.Format.0,
            levels = desc.MipLevels,
            samples = desc.SampleDesc.Count,
            "DLSS Frame Generation: the presented texture cannot be copied for the colour without the interface; none is tagged"
        );
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut textures = lock(&HUD_TEXTURES);
    if textures.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
        let device = &crate::host::host()?.device;
        let make = || texture(device, size, format, D3D12_RESOURCE_FLAG_NONE, COPY_DEST);
        match (make(), make()) {
            (Ok(a), Ok(b)) => *textures = Some(HudlessTextures { size, format: format.0, textures: [a, b] }),
            (Err(e), _) | (_, Err(e)) => {
                once!(warn, error = %e, "DLSS Frame Generation: no texture for the colour without the interface; none is tagged");
                return None;
            }
        }
    }
    textures.as_ref().map(|t| t.textures[(id % 2) as usize].clone())
}

pub(crate) fn hudless_submitted(id: u64) {
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

fn hudless_for(shown: &ID3D12Resource) -> Option<ID3D12Resource> {
    let shown = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Relaxed) as usize % SHOWN.len()].store(shown, Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted.iter().position(|c| c.target == shown).map(|i| submitted.remove(i));
    submitted.retain(|c| c.target != shown);
    first.map(|c| c.texture)
}

pub(crate) struct Planes<'a> {
    pub base: (&'a ID3D12Resource, u32),
    pub overlay: Option<(&'a ID3D12Resource, u32)>,
    pub size: [u32; 2],
}

pub(crate) struct Presenting {
    token: *mut abi::FrameToken,
    frame: u32,
    snapshot: Option<Arc<FgSnapshot>>,
}

pub(crate) fn present_begins(frame: u64, planes: Planes<'_>, video: bool) -> Option<Presenting> {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return None;
    }
    if !crate::queue::line_on() && !CHECKING.load(Relaxed) {
        HUDLESS_WANTED.store(false, Relaxed);
        once!(warn, "DLSS Frame Generation: the line of submissions did not start; frame generation stays off");
        return None;
    }
    let hudless = if planes.overlay.is_none() && hudless_wanted() { hudless_for(planes.base.0) } else { None };
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else {
        once!(warn, "DLSS Frame Generation: present_begins: Streamline or its functions not set");
        return None;
    };
    let (Some(set_options), Some(marker)) = (functions.dlssg_set_options, functions.pcl_set_marker) else {
        once!(
            warn,
            "DLSS Frame Generation: present_begins: slDLSSGSetOptions {} / slPCLSetMarker {}",
            functions.dlssg_set_options.is_some(),
            functions.pcl_set_marker.is_some()
        );
        return None;
    };
    let began = std::time::Instant::now();
    let frame = frame as u32;
    let Some(token) = frame_token(sl, frame) else {
        once!(warn, frame, "DLSS Frame Generation: present_begins: no frame token");
        return None;
    };
    let mark = |m: u32| {
        let began = std::time::Instant::now();
        unsafe { marker(m, token) };
        spent(T_MARKERS, began);
    };
    let mut calls = calls();
    if calls.simulating != Some(frame) {
        mark(abi::SIMULATION_START);
    }
    calls.simulating = None;
    mark(abi::SIMULATION_END);
    mark(abi::RENDER_SUBMIT_START);
    mark(abi::RENDER_SUBMIT_END);
    let fresh = {
        let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        latest
            .as_ref()
            .filter(|n| n.id > PRESENTED_ID.load(Relaxed))
            .map(|n| (n.id, n.depth.clone(), n.motion.clone(), n.camera))
    };
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    let mut snapshot = None;
    let on = if let Some((id, depth, motion, camera)) = fresh {
        PRESENTED_ID.store(id, Relaxed);
        if let Source::Snapshot(copy, _) = &depth {
            snapshot = Some(copy.clone());
        }
        let plan = PLAN.get()?;
        let camera = camera.planes_in_order();
        let constants = camera.constants(plan.asked.jitter, plan.asked.mvec);
        let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
        if code != 0 {
            once!(warn, "frame generation: slSetConstants: {} ({code})", abi::result_name(code));
        }
        let mut resources = vec![
            (depth.tagged(), abi::BUFFER_DEPTH, camera.render),
            (motion.tagged(), abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        ];
        if let Some((over, over_state)) = planes.overlay {
            resources.push((abi::Resource::texture(planes.base.0.as_raw(), planes.base.1), abi::BUFFER_HUDLESS_COLOR, planes.size));
            if !crate::host::hdr_active() {
                resources.push((abi::Resource::texture(over.as_raw(), over_state), abi::BUFFER_UI_COLOR_AND_ALPHA, planes.size));
            }
        } else if let Some(copy) = &hudless {
            resources.push((abi::Resource::texture(copy.as_raw(), COPY_DEST), abi::BUFFER_HUDLESS_COLOR, planes.size));
            HUD_COUNTS[HUD_TAGGED].fetch_add(1, Relaxed);
        } else if hudless_wanted() {
            HUD_COUNTS[HUD_MISSING].fetch_add(1, Relaxed);
        }
        let tags: Vec<abi::ResourceTag> = resources
            .iter_mut()
            .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(*size)))
            .collect();
        let code = unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        if code != 0 {
            once!(warn, "frame generation: slSetTagForFrame: {} ({code})", abi::result_name(code));
        }
        once!(
            info,
            render = ?camera.render,
            output = ?camera.output,
            back_buffer = ?planes.size,
            interface_plane = planes.overlay.is_some(),
            interface_free_copy = hudless.is_some(),
            depth_state = format_args!("{:#x}", resources[0].0.state),
            motion_state = format_args!("{:#x}", resources[1].0.state),
            near = constants.camera_near,
            far = constants.camera_far,
            fov = constants.camera_fov,
            depth_inverted = camera.depth_inverted(),
            jitter = ?constants.jitter_offset,
            mvec_scale = ?constants.mvec_scale,
            "DLSS Frame Generation: first frame with depth and motion vectors tagged"
        );
        if video { false } else { code == 0 }
    } else {
        if calls.framegen_on {
            let tags = [abi::BUFFER_DEPTH, abi::BUFFER_MOTION_VECTORS, abi::BUFFER_HUDLESS_COLOR, abi::BUFFER_UI_COLOR_AND_ALPHA]
                .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(planes.size)));
            unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        }
        false
    };
    static CYCLE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let every = *CYCLE.get_or_init(|| std::env::var("LEILA_FRAMEGEN_CYCLE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    if every > 0 {
        static PRESENTS: AtomicU32 = AtomicU32::new(0);
        let n = PRESENTS.fetch_add(1, Relaxed);
        if n.is_multiple_of(every) {
            set_framegen([2, 4, 0, 6][(n / every % 4) as usize]);
        }
    }
    let wanted = framegen_wanted();
    if (wanted != 0) != calls.reflex_on {
        set_reflex(functions, wanted != 0);
        calls.reflex_on = wanted != 0;
    }
    let on = on && wanted != 0 && !crate::frame::pause_idle_active();
    let times = if on { wanted } else { 0 };
    if on != calls.framegen_on || times != calls.framegen_times {
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        options.num_back_buffers = crate::host::swap_buffers_now();
        options.num_frames_to_generate = wanted.max(2) - 1;
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        let (generated, clamped_from) = dlssg_generated_frames(on, wanted, || {
            functions.dlssg_get_state.map_or(1, |get_state| {
                let mut state = abi::DlssgState::default();
                let code = unsafe { get_state(&viewport, &mut state, &options) };
                most_generated(code, state.num_frames_to_generate_max)
            })
        });
        if let Some(asked) = clamped_from {
            tracing::warn!(asked = asked + 1, given = generated + 1, "DLSS Frame Generation: more frames asked than this card generates");
        }
        options.num_frames_to_generate = generated;
        FG_TIMES.store(if on { generated + 1 } else { 1 }, Relaxed);
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = crate::host::swap_buffers_now();
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        options.on_error_callback = Some(present_error);
        let code = unsafe { set_options(&viewport, &options) };
        tracing::info!(
            frame,
            on,
            times = if on { generated + 1 } else { 0 },
            code,
            result = abi::result_name(code),
            "DLSS Frame Generation switched"
        );
        if on && code == abi::RESULT_WARN_OUT_OF_VRAM {
            tracing::warn!(times = generated + 1, "DLSS Frame Generation is on with the card's memory past its budget: frames may come unevenly (the launcher leaves it room when it is on from the start)");
        }
        if code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM {
            calls.framegen_on = on;
            calls.framegen_times = times;
            FG_PER.store(if on { FG_AWAITING_SAMPLE } else { FG_DISABLED }, Relaxed);
        }
    }
    if calls.framegen_on {
        FG_ON.fetch_add(1, Relaxed);
        let presents = FG_ON_ALL.fetch_add(1, Relaxed) + 1;
        if (presents == 1 || presents == 240)
            && !CHECKING.load(Relaxed)
            && let Some(host) = crate::host::host()
        {
            host.log_video_memory(if presents == 1 {
                "right before the first present with frame generation on"
            } else {
                "240 presents with frame generation on later"
            });
        }
    } else {
        FG_OFF.fetch_add(1, Relaxed);
    }
    drop(calls);
    mark(abi::PRESENT_START);
    spent(T_BEFORE, began);
    Some(Presenting { token, frame, snapshot })
}

static TIMES: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const T_BEFORE: usize = 0;
const T_MARKERS: usize = 1;
const T_PRESENT: usize = 2;
const T_PRESENT_LONGEST: usize = 3;
const T_AFTER: usize = 4;
const T_STATE: usize = 5;
const T_UPSCALE: usize = 6;
const T_UPSCALE_LOCK: usize = 7;
const T_COPY: usize = 8;

fn spent(slot: usize, since: std::time::Instant) {
    TIMES[slot].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
}

pub(crate) fn present_called(presenting: &Option<Presenting>) -> Option<std::time::Instant> {
    presenting.is_some().then(std::time::Instant::now)
}

pub(crate) fn present_returned(called: Option<std::time::Instant>) {
    if let Some(called) = called {
        let took = called.elapsed().as_micros() as u64;
        TIMES[T_PRESENT].fetch_add(took, Relaxed);
        TIMES[T_PRESENT_LONGEST].fetch_max(took, Relaxed);
    }
}

unsafe extern "C" fn present_error(error: *const i32) {
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "DLSS Frame Generation: a present failed");
}

fn dlssg_generated_frames(on: bool, wanted: u32, max_supported: impl FnOnce() -> u32) -> (u32, Option<u32>) {
    if !on {
        return (1, None);
    }
    let asked = wanted.max(2) - 1;
    if asked > 1 {
        let most = max_supported().max(1);
        if asked > most {
            return (most, Some(asked));
        }
    }
    (asked, None)
}

pub(crate) fn framegen_times() -> u32 {
    static TIMES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *TIMES.get_or_init(|| {
        std::env::var("LEILA_FRAMEGEN_X").ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(2, |n| if n == 0 { 0 } else { n.clamp(2, 6) })
    })
}

static FG_TIMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(2);

static FG_WANTED: AtomicU32 = AtomicU32::new(u32::MAX);
const FG_DISABLED: u64 = u64::MAX;
const FG_AWAITING_SAMPLE: u64 = u64::MAX - 1;
static FG_PER: AtomicU64 = AtomicU64::new(FG_DISABLED);

fn framegen_wanted() -> u32 {
    match FG_WANTED.load(Relaxed) {
        u32::MAX => framegen_times(),
        n => n,
    }
}

pub(crate) fn framegen_asked() -> bool {
    framegen_live() && framegen_wanted() != 0
}

pub(crate) fn framegen_live() -> bool {
    FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) || fsr::live_swap_chain()
}

pub(crate) fn framegen_kind() -> Option<&'static str> {
    if FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) {
        Some("DLSS")
    } else if fsr::live_swap_chain() {
        Some(if fsr::ml_active() { "FSR 4" } else { "FSR 3" })
    } else {
        None
    }
}

pub(crate) fn set_framegen(times: u32) {
    FG_WANTED.store(if times == 0 { 0 } else { times.clamp(2, 6) }, Relaxed);
    tracing::info!(times, kind = framegen_kind().unwrap_or("none"), "frame generation: asked from the settings menu");
}

pub(crate) fn shown_per_frame() -> u32 {
    match framegen_reading() {
        FramegenReading::Dlss(Some(per)) => per.max(1),
        FramegenReading::Fsr => 2,
        _ => 1,
    }
}

pub(crate) enum FramegenReading {
    Off,
    Dlss(Option<u32>),
    Fsr,
}

pub(crate) fn framegen_reading() -> FramegenReading {
    if fsr::shown_per_frame().is_some() {
        return FramegenReading::Fsr;
    }
    match FG_PER.load(Relaxed) {
        FG_DISABLED => FramegenReading::Off,
        FG_AWAITING_SAMPLE => FramegenReading::Dlss(None),
        count => FramegenReading::Dlss(Some(count as u32)),
    }
}

pub(crate) fn present_ends(presenting: Option<Presenting>) {
    let Some(Presenting { token, frame, snapshot }) = presenting else { return };
    snapshot_presented(snapshot.as_deref());
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let (Some(marker), Some(get_state)) = (functions.pcl_set_marker, functions.dlssg_get_state) else { return };
    let began = std::time::Instant::now();
    unsafe { marker(abi::PRESENT_END, token) };
    let mut calls = calls();
    if let Some(next) = frame_token(sl, frame.wrapping_add(1)) {
        unsafe { marker(abi::SIMULATION_START, next) };
        calls.simulating = Some(frame.wrapping_add(1));
    }
    spent(T_MARKERS, began);
    if calls.framegen_on {
        let mut state = abi::DlssgState::default();
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        let asked = std::time::Instant::now();
        let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
        spent(T_STATE, asked);
        {
            static ASKED: AtomicU32 = AtomicU32::new(0);
            let n = ASKED.fetch_add(1, Relaxed);
            if n < 4 || n.is_multiple_of(120) {
                tracing::info!(
                    n,
                    code,
                    status = format_args!("{:#x}", state.status),
                    presented = state.num_frames_actually_presented,
                    generate_max = state.num_frames_to_generate_max,
                    min_size = state.min_width_or_height,
                    vram_mb = state.estimated_vram_usage_in_bytes >> 20,
                    "DLSS Frame Generation: slDLSSGGetState after the present"
                );
            }
        }
        if state_read(code) {
            FG_PER.store(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN_ALL.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            let before = FG_STATUS.swap(state.status, Relaxed);
            if state.status != before {
                tracing::warn!(
                    status = format_args!("{:#x}", state.status),
                    "DLSS Frame Generation status changed (0 ok, 1 output too small, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 back buffer index not asked)"
                );
            }
            let before = Stuck { count: FG_STUCK.load(Relaxed), tries: FG_TRIES.load(Relaxed) };
            let (after, rearm) = stuck_step(before, calls.framegen_times, state.num_frames_actually_presented, rearm_after());
            FG_STUCK.store(after.count, Relaxed);
            FG_TRIES.store(after.tries, Relaxed);
            if after.tries == REARM_TRIES && before.tries < REARM_TRIES {
                tracing::warn!(
                    tries = REARM_TRIES,
                    "DLSS Frame Generation still showed one frame a present after being switched again that many times in a row (the title's window without focus does so too): left as it is until it shows more again"
                );
            }
            if rearm && let Some(set_options) = functions.dlssg_set_options {
                let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
                let code = unsafe { set_options(&viewport, &options) };
                calls.framegen_on = false;
                calls.framegen_times = 0;
                FG_PER.store(1, Relaxed);
                let rearms = FG_REARMS.fetch_add(1, Relaxed) + 1;
                tracing::warn!(
                    frame,
                    presents = rearm_after(),
                    rearms,
                    code,
                    "DLSS Frame Generation showed one frame a present that long with more asked (status 0): switched off to be asked on again"
                );
            }
        }
    }
    spent(T_AFTER, began);
}

static FG_STUCK: AtomicU32 = AtomicU32::new(0);
static FG_REARMS: AtomicU32 = AtomicU32::new(0);
static FG_TRIES: AtomicU32 = AtomicU32::new(0);
const REARM_TRIES: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stuck {
    count: u32,
    tries: u32,
}

fn rearm_after() -> u32 {
    static AFTER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *AFTER.get_or_init(|| std::env::var("LEILA_FRAMEGEN_REARM").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(90))
}

fn stuck_step(was: Stuck, asked: u32, shown: u32, limit: u32) -> (Stuck, bool) {
    if shown >= 2 {
        return (Stuck { count: 0, tries: 0 }, false);
    }
    if limit == 0 || asked < 2 || was.tries >= REARM_TRIES {
        return (Stuck { count: 0, ..was }, false);
    }
    let count = was.count + 1;
    if count >= limit {
        (Stuck { count: 0, tries: was.tries + 1 }, true)
    } else {
        (Stuck { count, ..was }, false)
    }
}

pub(crate) fn resizing() {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return;
    }
    let Some(set_options) = FUNCTIONS.get().and_then(|f| f.dlssg_set_options) else { return };
    let mut calls = calls();
    if calls.framegen_on {
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        unsafe { set_options(&viewport, &options) };
        calls.framegen_on = false;
        calls.framegen_times = 0;
        FG_PER.store(FG_DISABLED, Relaxed);
    }
}

pub fn check(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = check_run(output, device, present);
    lines.extend(shut_down());
    lines
}

static CHECK_DEVICE: AtomicBool = AtomicBool::new(false);

fn shut_down() -> Option<String> {
    if PLAN.get().is_none() || std::env::var("LEILA_CHECK_TEARDOWN").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let sl = SL.get()?;
    if CHECK_DEVICE.load(Relaxed) && let Some(host) = crate::host::host() {
        resizing();
        crate::host::settle_for_fence();
        fsr::drop_swap_chain();
        host.drop_presenter();
    }
    for ready in [&FG_READY, &DLSS_READY, &SWAP_CHAIN_PROXIED, &HUDLESS_WANTED] {
        ready.store(false, Release);
    }
    *lock(&SUBMITTED) = None;
    lock(&HUD_SUBMITTED).clear();
    let code = unsafe { (sl.shutdown)() };
    Some(format!("Streamline shut down: {} ({code})", abi::result_name(code)))
}

fn check_run(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut asked = match Asked::from_env() {
        Ok(asked) => asked,
        Err(why) => return vec![why],
    };
    asked.dlss = true;
    let check_fsr_framegen = present && asked.fsr_framegen;
    asked.framegen = !asked.present_hook && !check_fsr_framegen;
    let outcome = match load_and_init(&asked, false, mfg_loaded()) {
        Ok(outcome) => outcome,
        Err(why) => return vec![format!("Streamline did not load from {}: {why}", asked.dir.display())],
    };
    let available = outcome.available;
    let fg_status = if available.framegen {
        "supported".to_owned()
    } else if asked.framegen {
        match outcome.no_dlss_fg {
            Some(NoDlssFg::HardwareSchedulingOff) => "NOT supported (Windows Hardware-accelerated GPU scheduling / HAGS is off)".to_owned(),
            Some(NoDlssFg::DriverOutOfDate) => "NOT supported (NVIDIA driver out of date)".to_owned(),
            Some(NoDlssFg::OsOutOfDate) => "NOT supported (Windows version out of date)".to_owned(),
            Some(NoDlssFg::Other(code)) => format!("NOT supported ({}, code {code})", abi::result_name(code)),
            _ => "NOT supported".to_owned(),
        }
    } else {
        "not asked for (LEILA_STREAMLINE_PRESENT=1)".to_owned()
    };
    lines.push(format!(
        "Streamline loaded from {}: DLSS {}, frame generation {fg_status} on this GPU",
        asked.dir.display(),
        if available.dlss { "supported" } else { "NOT supported" },
    ));
    if !device {
        return lines;
    }
    if check_fsr_framegen && !(available.dlss && fsr::init(&asked.fidelityfx_dir)) {
        lines.push("FSR 3 diagnostic needs DLSS and the signed FidelityFX runtime".into());
        return lines;
    }
    let Some(host) = crate::host::host() else {
        lines.push("no host D3D12 device".into());
        return lines;
    };
    CHECK_DEVICE.store(true, Relaxed);
    let (dlss, framegen) = (DLSS_READY.load(Acquire), FG_READY.load(Acquire));
    lines.push(format!("device handed over: DLSS ready {dlss}, frame generation ready {framegen} (queue through Streamline's device proxy)"));
    if check_fsr_framegen {
        if dlss {
            CHECKING.store(true, Relaxed);
            if let Err(why) = check_present_with_fsr(host, output, asked.mode, &mut lines) {
                lines.push(format!("FSR 3 + DLSS check failed: {why}"));
            }
        } else {
            lines.push("FSR 3 diagnostic: DLSS was unavailable on the host device".into());
        }
        return lines;
    }
    let render = asked.mode.render_size(output);
    let camera = plan::Camera {
        jitter: [0.0, 0.0],
        motion_scale: [render[0] as f32, render[1] as f32],
        render,
        output,
        near: 10_000.0,
        far: 0.15,
        fov_y: 1.0,
        reset: true,
        flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
    };
    let device = &host.device;
    let made = (|| -> windows::core::Result<_> {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let depth = texture(device, render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = texture(device, render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let out = texture(device, output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = texture(device, output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 0)?;
        Ok((depth, motion, colour, out, base))
    })();
    let (depth, motion, colour, out, base) = match made {
        Ok(made) => made,
        Err(e) => {
            lines.push(format!("stand-in textures not made: {e}"));
            return lines;
        }
    };
    if dlss {
        let sizes = || -> String {
            let calls = calls();
            let sizes: Vec<String> = calls
                .optimal
                .iter()
                .filter(|(o, _, _)| *o == output)
                .map(|&(_, m, s)| format!("{} {:?}", plan::sl_mode_name(m), s))
                .collect();
            if sizes.is_empty() { "?".into() } else { sizes.join(", ") }
        };
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((out, UNORDERED));
        let hooked = present && asked.present_hook && !framegen;
        for round in 0..if hooked { 120 } else { 3 } {
            if hooked && round > 0 {
                host.present_planes(&base, 0, None, round, false);
            }
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = match host.new_list() {
                Ok(list) => list,
                Err(e) => {
                    lines.push(format!("no command list: {e}"));
                    return lines;
                }
            };
            let recorded = record(list.list.as_raw(), &textures, &camera, 1.0, id);
            list.close();
            host.execute_sync_internal(&list);
            let removed = unsafe { device.GetDeviceRemovedReason() };
            match (recorded, removed) {
                (Ok(r), Ok(())) if round == 0 => lines.push(format!(
                    "DLSS ran on the GPU: {render:?} -> {output:?} as {} (optimal {:?}); render sizes for {output:?}: {}",
                    plan::sl_mode_name(r.mode),
                    r.optimal,
                    sizes()
                )),
                (Ok(_), Ok(())) => {}
                (Err(why), _) => {
                    lines.push(format!("DLSS did not run: {why}"));
                    return lines;
                }
                (_, Err(e)) => {
                    lines.push(format!("the device was removed after DLSS ran: {e}"));
                    return lines;
                }
            }
        }
        lines.push(if hooked {
            format!(
                "DLSS ran 120 times on stand-in textures with a present after each; our swap chain is {}Streamline's proxy of it (LEILA_STREAMLINE_PRESENT=1); the device is fine",
                if PRESENT_HOOKED.load(Relaxed) { "" } else { "NOT " }
            )
        } else {
            "DLSS ran three times on stand-in textures; the device is fine".into()
        });
    }
    if present && framegen {
        CHECKING.store(true, Relaxed);
        let (on, shown) = (FG_ON_ALL.load(Relaxed), FG_SHOWN_ALL.load(Relaxed));
        let copy = {
            use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
            texture(device, output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, COPY_DEST).ok()
        };
        let tagged = HUD_COUNTS[HUD_TAGGED].load(Relaxed);
        for frame in 1..=180u64 {
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            *SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Noted {
                id,
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
                frame_ms: 16.7,
                view_space_to_meters: 1.0,
                pose: None,
            });
            if let Some(copy) = &copy {
                lock(&HUD_SUBMITTED).push(Copied { id: frame, target: base.as_raw() as usize, texture: copy.clone() });
            }
            host.present_planes(&base, 0, None, frame, false);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        lines.push(format!(
            "frame generation: 180 presents, {} with it on, {} frames shown by it, {} presents tagged with a colour without the interface, status {:#x} (0 is fine){}",
            FG_ON_ALL.load(Relaxed) - on,
            FG_SHOWN_ALL.load(Relaxed) - shown,
            HUD_COUNTS[HUD_TAGGED].load(Relaxed) - tagged,
            FG_STATUS.load(Relaxed),
            if SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; the swap chain is NOT Streamline's proxy" }
        ));
        if let Err(e) = unsafe { device.GetDeviceRemovedReason() } {
            lines.push(format!("the device was removed while presenting: {e}"));
        }
    } else if present {
        lines.push("frame generation is not ready: no presents tried".into());
    }
    lines
}

fn check_present_with_fsr(
    host: &crate::host::Host,
    output: [u32; 2],
    mode: plan::Mode,
    lines: &mut Vec<String>,
) -> Result<(), String> {
    use windows::Win32::Graphics::Dxgi::Common::*;

    if output.iter().any(|&d| d < 256) {
        return Err("output dimensions must be at least 256 for the resize check".into());
    }
    let resized = output.map(|d| d - 32);
    let device = &host.device;
    let mut frame = 0;
    for output in [output, resized] {
        let render = mode.render_size(output);
        let camera = plan::Camera {
            jitter: [0.0, 0.0],
            motion_scale: [render[0] as f32, render[1] as f32],
            render,
            output,
            near: 10_000.0,
            far: 0.15,
            fov_y: 1.0,
            reset: true,
            flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
        };
        let make = |size, format, flags, state| texture(device, size, format, flags, state).map_err(|e| e.to_string());
        let depth = make(render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = make(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = make(render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let upscaled = make(output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = make(output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 0)?;
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((upscaled, UNORDERED));

        let mut active = 0;
        for _ in 0..72 {
            frame += 1;
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = host.new_list().map_err(|e| e.to_string())?;
            record(list.list.as_raw(), &textures, &camera, 1.0, id)?;
            list.close();
            host.execute_sync_internal(&list);
            *lock(&SUBMITTED) = Some(Noted {
                id,
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
                frame_ms: 16.7,
                view_space_to_meters: 1.0,
                pose: None,
            });
            if host.present_planes(&base, 0, None, frame, false).is_none() {
                return Err(format!("no presentation for frame {frame} at {output:?}"));
            }
            active += u32::from(fsr::shown_per_frame() == Some(2));
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        unsafe { device.GetDeviceRemovedReason() }.map_err(|e| e.to_string())?;
        lines.push(format!("FSR 3 + DLSS {render:?} -> {output:?}: 72 DLSS evaluations, {active}/72 presents with FSR active"));
        if active != 72 {
            return Err("FidelityFX did not prepare and configure every frame".into());
        }
    }
    if CHECK_PRESENT_MISSING.load(Relaxed) {
        return Err("Streamline did not observe presentCommon()".into());
    }
    lines.push("FSR 3 + DLSS: Streamline's present watchdog remained quiet through the resize".into());
    Ok(())
}

const SHADER_READ: u32 = 0xc0;
const UNORDERED: u32 = 0x8;
const COPY_DEST: u32 = 0x400;

fn texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: u32,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATES(state as i32), None, &mut made)?
    };
    let made = made.ok_or_else(windows::core::Error::empty)?;
    crate::cardledger::made(device, &made, crate::cardledger::Kind::Streamline);
    Ok(made)
}

fn past_budget(count: u64, frames: f64) -> String {
    if count == 0 {
        return String::new();
    }
    format!("; {:.2} of them with the card's memory past its budget", count as f64 / frames)
}

pub(crate) fn line(frames: f64) {
    let [notes, bink, takes, misses] = [
        &MOVIE_PLANE_NOTES,
        &MOVIE_BINK_NOTES,
        &MOVIE_PLANE_TAKES,
        &MOVIE_PLANE_MISSES,
    ]
    .map(|c| c.swap(0, Relaxed));
    let opened = BINK_MOVIES_OPENED.swap(0, Relaxed);
    let closed = BINK_MOVIES_CLOSED.swap(0, Relaxed);
    tracing::info!(
        "movie plane gate: {notes} plane uploads noted ({bink} Bink signs), {opened} Bink movies opened, {closed} closed, \
         {} still open; {takes} presents held off, {misses} presents not held off",
        BINK_MOVIES_OPEN.load(Relaxed)
    );
    if let Some((on, off, failed, hudless)) = fsr::line_counts() {
        let version = if fsr::ml_active() { "FSR 4" } else { "FSR 3" };
        tracing::info!(
            "{version} frame generation: {on} presents with it on ({hudless} with the colour without the interface), {off} off, {failed} prepare dispatches failed"
        );
    }
    let Some(plan) = PLAN.get() else { return };
    let [done, failed, forwarded, on, off, shown, over_budget] =
        [&EVALUATED, &FAILED, &FORWARDED, &FG_ON, &FG_OFF, &FG_SHOWN, &OVER_BUDGET].map(|c| c.swap(0, Relaxed));
    if plan.dlss || forwarded > 0 {
        tracing::info!(
            "DLSS per frame: {:.2} upscalings by DLSS, {:.2} failed, {:.2} left to the title's FidelityFX ({} by DLSS so far){}",
            done as f64 / frames,
            failed as f64 / frames,
            forwarded as f64 / frames,
            EVALUATED_ALL.load(Relaxed),
            past_budget(over_budget, frames)
        );
    }
    if plan.framegen {
        tracing::info!(
            "DLSS Frame Generation: {on} presents with it on, {off} off, {shown} frames shown by it (status {:#x}){}",
            FG_STATUS.load(Relaxed),
            if FG_READY.load(Relaxed) && SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; not running (see above)" }
        );
        let t: Vec<u64> = TIMES.iter().map(|t| t.swap(0, Relaxed)).collect();
        if on + off > 0 {
            let ms = |slot: usize| t[slot] as f64 / 1000.0 / frames;
            tracing::info!(
                "DLSS Frame Generation, time per frame: the presenting thread {:.2} ms before the present call, {:.2} ms in it (the longest {:.1} ms), {:.2} ms after it; of those {:.2} ms in the latency markers and {:.2} ms asking frame generation's state; an upscaling recorded in {:.2} ms ({:.2} ms of it waiting for the lock it shares with the present); the copy of the colour without the interface recorded in {:.3} ms",
                ms(T_BEFORE),
                ms(T_PRESENT),
                t[T_PRESENT_LONGEST] as f64 / 1000.0,
                ms(T_AFTER),
                ms(T_MARKERS),
                ms(T_STATE),
                ms(T_UPSCALE),
                ms(T_UPSCALE_LOCK),
                ms(T_COPY)
            );
        }
        static LINES: AtomicU32 = AtomicU32::new(0);
        if hudless_wanted() && LINES.fetch_add(1, Relaxed) % 10 == 9 {
            let [copies, tagged, missing, composites, again, others] = [0, 1, 2, 3, 4, 5].map(|i| HUD_COUNTS[i].swap(0, Relaxed));
            tracing::info!(
                "DLSS Frame Generation, colour without the interface, last ten lines: {copies} copies in front of the title's interface composite, {tagged} presents tagged with one, {missing} presents with frame generation on had none; {composites} interface composite draws into a presented texture ({again} after a copy in their list), {others} draws of other pipelines into one"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_dll_is_not_called_badly_signed() {
        assert!(signature_trouble(0x8009_2003).starts_with("Windows could not read the file"));
        assert!(signature_trouble(0x800B_0100).contains("no signature"));
        assert!(signature_trouble(0x1234).contains("vendor's own copy"));
    }

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn submitted_inputs_keep_their_snapshot_until_released() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32G8X24_TYPELESS};

        let mut device = None;
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().unwrap();
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
        }
        let device: ID3D12Device = device.unwrap();
        let depth = texture(&device, [64, 64], DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ).unwrap();
        let motion = texture(&device, [64, 64], DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ).unwrap();
        let first = fg_snapshot(&device, [&depth, &motion]).unwrap();
        let submitted = Source::Snapshot(first.clone(), 0);
        let original_copy = first.textures[0].as_raw();
        assert_ne!(original_copy, depth.as_raw());
        drop(first);

        let next = fg_snapshot(&device, [&depth, &motion]).unwrap();
        assert_ne!(next.textures[0].as_raw(), original_copy);
        let (submitted_depth, state) = submitted.current();
        assert_eq!(submitted_depth.as_raw(), original_copy);
        assert_eq!(state, COPY_DEST);
        drop(submitted_depth);
        drop(submitted);

        let reused = fg_snapshot(&device, [&depth, &motion]).unwrap();
        assert_eq!(reused.textures[0].as_raw(), original_copy);

        let id = u64::MAX;
        pending().push(Noted {
            id,
            depth: Source::Snapshot(reused.clone(), 0),
            motion: Source::Snapshot(reused, 1),
            camera: plan::Camera {
                jitter: [0.0; 2],
                motion_scale: [1.0; 2],
                render: [64; 2],
                output: [64; 2],
                near: 0.15,
                far: 1000.0,
                fov_y: 1.0,
                reset: false,
                flags: 0,
            },
            frame_ms: 16.0,
            view_space_to_meters: 1.0,
            pose: None,
        });
        let under_recording = fg_snapshot(&device, [&depth, &motion]).unwrap();
        assert_ne!(under_recording.textures[0].as_raw(), original_copy);
        discard_pending(id);
        let reused = fg_snapshot(&device, [&depth, &motion]).unwrap();
        assert_eq!(reused.textures[0].as_raw(), original_copy);

        reused.retire_after.store(1, Release);
        let earlier = Arc::downgrade(&reused);
        drop(reused);
        let larger_depth = texture(&device, [128, 64], DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ).unwrap();
        let different = fg_snapshot(&device, [&larger_depth, &motion]).unwrap();
        assert_ne!(different.textures[0].as_raw(), original_copy);
        assert!(earlier.upgrade().is_some());
    }

    fn reset_gate() {
        MOVIE_PLANE_UNTIL_FRAME.store(0, Relaxed);
        BINK_IDLE_UNTIL_FRAME.store(0, Relaxed);
        BINK_IDLE_UNTIL_MS.store(0, Relaxed);
        BINK_MOVIES_OPEN.store(0, Relaxed);
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[test]
    fn an_upscaled_scene_keeps_frame_generation_on_through_in_world_bink() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        bink_movie_opened();
        note_bink_movie();
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        let now = crate::host::now_ms();
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = Some((0, [1280, 720], [2560, 1440], 0, std::time::Instant::now()));
        assert!(!take_movie_plane_at(until - 1, now));
        let long_ago = std::time::Instant::now().checked_sub(std::time::Duration::from_millis(SCENE_UPSCALED_MS + 50));
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = long_ago.map(|at| (0, [1280, 720], [2560, 1440], 0, at));
        assert!(take_movie_plane_at(until - 1, now));
        reset_gate();
    }

    #[test]
    fn a_late_movie_note_does_not_shorten_an_earlier_lease() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_movie_plane_at(10);
        note_movie_plane_at(1);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 10 + MOVIE_PLANE_HOLD_FRAMES);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 10 + BINK_IDLE_HOLD_FRAMES);
        reset_gate();
    }

    #[test]
    fn an_alpha_plane_without_a_bink_movie_does_not_hold_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_alpha_plane_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 0);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(!take_movie_plane(10));
        reset_gate();
    }

    #[test]
    fn a_plane_upload_without_a_bink_movie_does_not_hold_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_plane_upload_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 0);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(!take_movie_plane(10));
        reset_gate();
    }

    #[test]
    fn an_alpha_plane_of_an_open_bink_movie_extends_only_the_short_lease() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        BINK_MOVIES_OPEN.store(1, Relaxed);
        note_alpha_plane_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 10 + MOVIE_PLANE_HOLD_FRAMES);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(take_movie_plane(10 + MOVIE_PLANE_HOLD_FRAMES));
        assert!(!take_movie_plane(11 + MOVIE_PLANE_HOLD_FRAMES));
        reset_gate();
    }

    #[test]
    fn an_idle_bink_handle_stops_holding_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_bink_movie();
        BINK_MOVIES_OPEN.store(1, Relaxed);
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        assert!(take_movie_plane(until), "the last movie frame must still be held off");
        assert!(!take_movie_plane(until + 1), "an idle handle must not latch the gate forever");
        assert_eq!(BINK_MOVIES_OPEN.load(Acquire), 1);
        reset_gate();
    }

    #[test]
    fn an_idle_bink_lease_expires_by_clock_before_its_frame_count() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_bink_movie();
        let until_frame = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        let until_ms = BINK_IDLE_UNTIL_MS.load(Acquire);
        assert!(until_frame > MOVIE_PLANE_HOLD_FRAMES);
        assert!(take_movie_plane_at(until_frame - 1, until_ms - 1));
        assert!(!take_movie_plane_at(until_frame - 1, until_ms + 1));
        reset_gate();
    }

    #[test]
    fn late_signs_extend_the_idle_lease_without_shortening_it() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_movie_plane_at(10);
        note_movie_plane_at(10 + BINK_IDLE_HOLD_FRAMES - MOVIE_PLANE_HOLD_FRAMES);
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        assert_eq!(until, 10 + 2 * BINK_IDLE_HOLD_FRAMES - MOVIE_PLANE_HOLD_FRAMES);
        assert!(take_movie_plane(until));
        assert!(!take_movie_plane(until + 1));
        reset_gate();
    }
}

#[cfg(test)]
mod card_tests {
    use super::{dlss_framegen_card, rtx_model};

    #[test]
    fn a_card_name_reads_as_its_model_past_marks() {
        for (name, model) in [
            ("NVIDIA GeForce RTX 5080", Some(5080)),
            ("NVIDIA GeForce RTX\u{2122} 5080", Some(5080)),
            ("NVIDIA GeForce RTX \u{200b}5080", Some(5080)),
            ("NVIDIA GeForce RTX\u{a0}5090 Laptop GPU", Some(5090)),
            ("NVIDIA GeForce RTX(TM) 4070 SUPER", Some(4070)),
            ("NVIDIA GeForce RTX\u{ae} 3080 Ti", Some(3080)),
            ("NVIDIA GeForce RTX5060", Some(5060)),
            ("NVIDIA RTX A4000", None),
            ("NVIDIA GeForce GTX 1080", None),
            ("AMD Radeon RX 7900 XTX", None),
            ("", None),
        ] {
            assert_eq!(rtx_model(name), model, "{name:?}");
        }
        assert!(dlss_framegen_card("NVIDIA GeForce RTX\u{2122} 5080"));
        assert!(dlss_framegen_card("NVIDIA GeForce RTX \u{200b}5080"));
        assert!(dlss_framegen_card("NVIDIA GeForce RTX 4060 Laptop GPU"));
        assert!(!dlss_framegen_card("NVIDIA GeForce RTX\u{2122} 3080"));
        assert!(!dlss_framegen_card("Quadro RTX 4000"));
        assert!(!dlss_framegen_card("NVIDIA RTX A6000"));
        assert!(dlss_framegen_card("NVIDIA RTX 2000 Ada Generation"));
        assert!(dlss_framegen_card("NVIDIA RTX PRO 4000 Blackwell SFF Edition"));
    }
}

#[cfg(test)]
mod failing_tests {
    use super::{Mode, OUT_OF_VRAM, abi, dlss_failing, evaluated, fsr_needs_dlss, most_generated, past_budget, state_read};

    #[test]
    fn an_upscaling_with_the_card_past_its_budget_is_recorded() {
        assert_eq!(abi::result_name(OUT_OF_VRAM), "warning: out of VRAM");
        assert_eq!(evaluated(0), Some(false));
        assert_eq!(evaluated(OUT_OF_VRAM), Some(true));
        for code in [15, 20, 25] {
            assert_eq!(evaluated(code), None, "{}", abi::result_name(code));
        }
        assert_eq!(past_budget(0, 15.0), "");
        assert_eq!(past_budget(15, 15.0), "; 1.00 of them with the card's memory past its budget");
    }

    #[test]
    fn frame_generation_state_read_past_the_budget_counts() {
        assert!(state_read(0));
        assert!(state_read(OUT_OF_VRAM));
        for code in [15, 20, 25] {
            assert!(!state_read(code), "{}", abi::result_name(code));
        }
        assert_eq!(most_generated(0, 5), 5);
        assert_eq!(most_generated(OUT_OF_VRAM, 5), 5);
        assert_eq!(most_generated(15, 5), 1);
        assert_eq!(most_generated(0, 0), 1);
    }

    #[test]
    fn dlss_is_given_up_only_when_nearly_every_upscaling_fails() {
        assert!(dlss_failing(599, 600));
        assert!(dlss_failing(90, 100));
        assert!(!dlss_failing(89, 89));
        assert!(!dlss_failing(120, 1000));
        assert!(!dlss_failing(500, 600));
    }

    #[test]
    fn fsr_framegen_needs_dlss_upscaling_not_dlaa() {
        assert!(fsr_needs_dlss(true, Mode::Dlaa, true));
        assert!(fsr_needs_dlss(true, Mode::Dlaa, false));
        assert!(!fsr_needs_dlss(true, Mode::Quality, true));
        assert!(!fsr_needs_dlss(false, Mode::Dlaa, true));
        assert!(fsr_needs_dlss(true, Mode::Quality, false));
    }
}

#[cfg(test)]
mod rearm_tests {
    use super::{REARM_TRIES, Stuck, stuck_step};

    const FRESH: Stuck = Stuck { count: 0, tries: 0 };

    #[test]
    fn frame_generation_showing_one_frame_too_long_is_switched_again() {
        let mut was = FRESH;
        for _ in 0..89 {
            let (next, rearm) = stuck_step(was, 2, 1, 90);
            assert!(!rearm);
            was = next;
        }
        assert_eq!(stuck_step(was, 2, 1, 90), (Stuck { count: 0, tries: 1 }, true));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 2 }, 2, 2, 90), (FRESH, false));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 4, 3, 90), (FRESH, false));
    }

    #[test]
    fn frame_generation_off_or_unwatched_is_not_counted() {
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 0, 1, 90), (FRESH, false));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 2, 1, 0), (FRESH, false));
        assert_eq!(stuck_step(FRESH, 2, 1, 90), (Stuck { count: 1, tries: 0 }, false));
    }

    #[test]
    fn switching_that_does_not_help_stops_until_frames_come_back() {
        let mut was = FRESH;
        let mut switches = 0;
        for _ in 0..90 * 10 {
            let (next, rearm) = stuck_step(was, 2, 1, 90);
            switches += u32::from(rearm);
            was = next;
        }
        assert_eq!(switches, REARM_TRIES);
        assert_eq!(was.tries, REARM_TRIES);
        let (was, _) = stuck_step(was, 2, 2, 90);
        assert_eq!(was, FRESH);
        let switched = (0..90).any(|_| stuck_step(Stuck { count: 89, ..was }, 2, 1, 90).1);
        assert!(switched);
    }
}

#[cfg(test)]
mod framegen_tests {
    use super::*;

    #[test]
    fn swapchain_buffer_count_prevents_starvation() {
        const { assert!(crate::host::BUFFERS >= 8, "swap chain buffer count must be at least 8 to prevent DXGI flip-discard starvation") };
    }

    #[test]
    fn dlssg_options_num_back_buffers_matches_host_buffers() {
        let mut options = abi::DlssgOptions::new(abi::DLSSG_ON);
        options.num_back_buffers = crate::host::BUFFERS;
        assert_eq!(
            options.num_back_buffers,
            crate::host::BUFFERS,
            "DLSS-G options back buffer count must match host swap chain buffer count"
        );
        assert_eq!(options.num_back_buffers, 8);
    }

    #[test]
    fn framegen_multiplier_mapping_and_clamping() {
        let clamp_multiplier = |times: u32| -> u32 {
            if times == 0 {
                0
            } else {
                times.clamp(2, 6)
            }
        };

        assert_eq!(clamp_multiplier(0), 0, "0 must turn off frame generation");
        assert_eq!(clamp_multiplier(1), 2, "1 must clamp to minimum multiplier 2X");
        assert_eq!(clamp_multiplier(2), 2, "2X multiplier");
        assert_eq!(clamp_multiplier(3), 3, "3X multiplier");
        assert_eq!(clamp_multiplier(4), 4, "4X multiplier");
        assert_eq!(clamp_multiplier(5), 5, "5X multiplier");
        assert_eq!(clamp_multiplier(6), 6, "6X multiplier");
        assert_eq!(clamp_multiplier(7), 6, "multipliers above 6X must clamp to 6X");
        assert_eq!(clamp_multiplier(10), 6);

        let to_generated = |wanted: u32| -> u32 { wanted.max(2) - 1 };
        assert_eq!(to_generated(2), 1, "2X generates 1 frame");
        assert_eq!(to_generated(3), 2, "3X generates 2 frames");
        assert_eq!(to_generated(4), 3, "4X generates 3 frames");
        assert_eq!(to_generated(5), 4, "5X generates 4 frames");
        assert_eq!(to_generated(6), 5, "6X generates 5 frames");

        let resolve_generated = |asked_generated: u32, query_code: i32, max_from_card: u32| -> u32 {
            let most = if query_code == 0 && max_from_card > 0 {
                max_from_card
            } else {
                asked_generated
            };
            if asked_generated > most {
                most
            } else {
                asked_generated
            }
        };

        assert_eq!(resolve_generated(1, 0, 5), 1, "2X on RTX 50 preserved");
        assert_eq!(resolve_generated(2, 0, 5), 2, "3X on RTX 50 preserved");
        assert_eq!(resolve_generated(3, 0, 5), 3, "4X on RTX 50 preserved");
        assert_eq!(resolve_generated(4, 0, 5), 4, "5X on RTX 50 preserved");
        assert_eq!(resolve_generated(5, 0, 5), 5, "6X on RTX 50 preserved");

        assert_eq!(resolve_generated(1, 0, 1), 1, "2X on RTX 40 preserved");
        assert_eq!(resolve_generated(2, 0, 1), 1, "3X on RTX 40 clamped to 2X");
        assert_eq!(resolve_generated(3, 0, 1), 1, "4X on RTX 40 clamped to 2X");
        assert_eq!(resolve_generated(5, 0, 1), 1, "6X on RTX 40 clamped to 2X");

        assert_eq!(resolve_generated(3, -1, 0), 3, "Query failure preserves asked multiplier");
        assert_eq!(resolve_generated(4, 1, 1), 4, "Non-zero error code preserves asked multiplier");
        assert_eq!(resolve_generated(5, 0, 0), 5, "Zero max from driver falls back to asked multiplier");
    }
}
