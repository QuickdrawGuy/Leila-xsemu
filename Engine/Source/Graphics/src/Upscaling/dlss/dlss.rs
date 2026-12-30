use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::object::This;

mod mask_combine;
mod sanitize;
mod scratch;

pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| wanted_for(std::env::var("LEILA_UPSCALER").ok().as_deref()))
}

pub fn offered() -> bool {
    NGX.get().is_some() || crate::host::host_if_initialized().is_some_and(|h| h.is_rtx())
}

fn wanted_for(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        let v = v.trim();
        !(v.eq_ignore_ascii_case("off") || v == "0")
    })
}

#[cfg(test)]
mod wanted_tests {
    use super::wanted_for;

    #[test]
    fn upscaler_off_by_text_or_number_is_unhooked() {
        assert!(wanted_for(None));
        for off in ["off", " OFF ", "0", " 0 "] {
            assert!(!wanted_for(Some(off)), "{off:?}");
        }
        for on in ["dlss", "fsr", "dittosr", "xess", "1", "2", "3", "4", ""] {
            assert!(wanted_for(Some(on)), "{on:?}");
        }
    }
}

pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
pub const DITTO: u32 = 3;
pub const XESS: u32 = 4;
const DEFAULT: u32 = u32::MAX;

static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(0x3F00_0000);

static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

static MISSING: [OnceLock<String>; 4] = [const { OnceLock::new() }; 4];

static REFUSED: OnceLock<String> = OnceLock::new();

static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

static NOT_USED: OnceLock<String> = OnceLock::new();

const GRID: i32 = 16;

const MAX_TILES: i32 = 256;

fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => dlss_ready(NGX.get().is_some(), REFUSED.get().is_some()),
        FSR => crate::fsr::ready(crate::ffx::Library::Amd),
        DITTO => crate::fsr::ready(crate::ffx::Library::Ditto),
        XESS => crate::xess::ready(),
        _ => true,
    }
}

fn dlss_ready(loaded: bool, refused: bool) -> bool {
    loaded && !refused
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        DITTO => "DittoSR",
        XESS => "XeSS",
        _ => "the title's own",
    }
}

fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

fn asked_upscaler() -> u32 {
    answering(ASKED_UPSCALER.load(Relaxed), ready)
}

fn answering(asked: u32, ready: impl Fn(u32) -> bool) -> u32 {
    match asked {
        DEFAULT => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(OWN),
        u if ready(u) => u,
        _ => OWN,
    }
}

fn refuse(what: &str, result: u32) {
    let result = result_text(result);
    let why = format!("NGX would not make its feature ({what}: {result})");
    if REFUSED.set(why.clone()).is_ok() {
        tracing::error!(
            why,
            "DLSS: not ready for the rest of this run; the title's next frame reset takes FSR \
             where DLSS was the default and FSR is there, else the title's own upscaler"
        );
    }
}

fn asked_for() -> u64 {
    let upscaler = asked_upscaler();
    let scale = ASKED_SCALE.load(Relaxed);
    let scale = if upscaler == DLSS && crate::rr::asked() {
        crate::rr::quality().sample_grid.apply(f32::from_bits(scale)).to_bits()
    } else {
        scale
    };
    u64::from(scale) | u64::from(upscaler) << UPSCALER_SHIFT
}

#[test]
fn rr_sampling_floor_keeps_the_titles_resolution_rules() {
    use crate::rr::SampleGrid;
    let quality = 0.667;
    assert_eq!(SampleGrid::Off.apply(quality).to_bits(), quality.to_bits());
    let with_headroom = SampleGrid::ThreeQuarters.apply(quality);
    assert_eq!(sized(3440, 1440, with_headroom.into(), DLSS), (2576, 1088));
    assert_eq!(SampleGrid::ThreeQuarters.apply(0.9), 0.9);
    assert_eq!(sized(3440, 1440, SampleGrid::Native.apply(quality).into(), DLSS), (3440, 1440));
    let ultra_wide = lit_scale(5120, 1440, SampleGrid::Native.apply(quality).into());
    assert_eq!(sized(5120, 1440, ultra_wide, DLSS).0, 4096);
}

static RENDER: AtomicU64 = AtomicU64::new(0);

fn note_render(size: [u32; 2]) {
    if size.contains(&0) {
        return;
    }
    let packed = u64::from(size[0]) << 32 | u64::from(size[1]);
    let before = RENDER.swap(packed, Relaxed);
    if before != 0 && before != packed {
        crate::rrraw::state::reset_boot_generation();
    }
}

pub(crate) fn raw_render() -> Option<[u32; 2]> {
    let packed = RENDER.load(Relaxed);
    (packed != 0).then(|| [(packed >> 32) as u32, packed as u32])
}

pub fn ask_upscaler(which: Option<u32>) {
    if crate::rrraw::state::boot_mode() && which.is_some_and(|w| w != DLSS) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!("raw reflections are on: another upscaler needs a restart with LEILA_RR_RAW=0"));
        return;
    }
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR | DITTO | XESS)).unwrap_or(DEFAULT);
    if ASKED_UPSCALER.swap(which, Relaxed) != which && TAKEN.load(Relaxed) != NOT_TAKEN {
        crate::afterreset::asked();
    }
}

pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

pub(crate) fn why_missing(upscaler: u32) -> Option<&'static str> {
    MISSING.get(upscaler.checked_sub(1)? as usize)?.get().map(String::as_str)
}

pub fn is_missing(upscaler: u32) -> bool {
    why_missing(upscaler).is_some()
}

pub fn ask_scale(scale: f64) {
    let scale = (scale as f32).to_bits();
    if ASKED_SCALE.swap(scale, Relaxed) != scale && TAKEN.load(Relaxed) != NOT_TAKEN {
        crate::afterreset::asked();
    }
}

pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
}

pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return leila_core::i18n::format("status.not_there", &[why]);
    }
    let mut said = Vec::new();
    let asked = ASKED_UPSCALER.load(Relaxed);
    if matches!(asked, DLSS | FSR | DITTO | XESS) && !ready(asked) {
        let refused = (asked == DLSS).then(|| REFUSED.get()).flatten();
        let why = MISSING[asked as usize - 1]
            .get()
            .or(refused)
            .map(String::as_str)
            .unwrap_or_else(|| leila_core::i18n::text("status.not_readied"));
        said.push(leila_core::i18n::format("status.upscaler_missing", &[&name(asked), &why]));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            let key = if live() { "status.waits_frame_reset" } else { "status.taken_next_start" };
            said.push(leila_core::i18n::text(key).to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push(leila_core::i18n::text("status.dlss_answers").to_owned()),
            DITTO => said.push(match crate::fsr::version(crate::ffx::Library::Ditto) {
                Some(v) => leila_core::i18n::format("status.ditto_version_answers", &[&v]),
                None => leila_core::i18n::text("status.ditto_answers").to_owned(),
            }),
            FSR => said.push(match crate::fsr::version(crate::ffx::Library::Amd) {
                Some(v) => leila_core::i18n::format("status.fsr_version_answers", &[&v]),
                None => leila_core::i18n::text("status.fsr_answers").to_owned(),
            }),
            XESS => said.push(match crate::xess::version() {
                Some(v) => leila_core::i18n::format("status.xess_version_answers", &[&v]),
                None => leila_core::i18n::text("status.xess_answers").to_owned(),
            }),
            _ => {}
        },
    }
    said.join(" ")
}

fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && taken != asked_for() && crate::afterreset::rested() {
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

pub(crate) fn upscaler() -> u32 {
    upscaler_of(match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    })
}

pub(crate) fn on() -> bool {
    upscaler() != OWN
}

pub fn resetting() {
    crate::slotfree::frame_reset();
    let asked = asked_for();
    let active = wanted() && NOT_USED.get().is_none() && upscaler_of(asked) != OWN;
    crate::mip_bias::set_scale(active.then(|| f32::from_bits(asked as u32)));
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
}

pub fn answers() -> bool {
    wanted() && NOT_USED.get().is_none() && upscaler_of(taken()) != OWN
}

pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let taken = taken();
    let asked = f64::from(f32::from_bits(taken as u32));
    let scale = lit_scale(width, height, asked);
    let size = sized(width, height, scale, upscaler_of(taken));
    if scale < asked {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(
                asked,
                scale,
                output = format_args!("{width}x{height}"),
                render = format_args!("{}x{}", size.0, size.1),
                "upscaler: the render size is held to 4096 pixels a side, the most the title's tiled lighting reaches \
                 (said once)"
            );
        }
    }
    size
}

pub fn render_size_for(width: i32, height: i32, scale: f64, upscaler: u32) -> (i32, i32) {
    let asked = f64::from(scale as f32);
    let held = lit_scale(width, height, asked);
    sized(width, height, held, upscaler)
}

pub fn render_size_at(width: i32, height: i32, scale: f64) -> (i32, i32) {
    render_size_for(width, height, scale, asked_upscaler())
}

fn lit_scale(width: i32, height: i32, scale: f64) -> f64 {
    let longest = f64::from(width.max(height).max(1));
    scale.min(f64::from(MAX_TILES * GRID) / longest)
}

fn sized(width: i32, height: i32, scale: f64, upscaler: u32) -> (i32, i32) {
    if upscaler == DLSS && scale == 1.0 && width > 0 && height > 0 {
        return (width, height);
    }
    scaled_size(width, height, scale)
}

fn scaled_size(width: i32, height: i32, scale: f64) -> (i32, i32) {
    let side = |output: i32| {
        let lines = (f64::from(output) * scale / f64::from(GRID) + 0.5).floor() as i32;
        lines.min(output / GRID).max(1) * GRID
    };
    (side(width), side(height))
}

const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
const NGX_FEATURE_SUPER_SAMPLING_DENOISING: i32 = 13;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
const PRESET_E: u32 = 5;
const PRESET_M: u32 = 13;
const PRESET_K: u32 = 11;
const PRESET_L: u32 = 12;

const PRESETS_BY_MODE: [u32; 6] = [PRESET_K, PRESET_K, PRESET_K, PRESET_M, PRESET_L, PRESET_K];

pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResultName {
    pub name: &'static str,
    pub meaning: &'static str,
}

pub(crate) fn result_name(result: u32) -> Option<ResultName> {
    let (name, meaning) = match result {
        0xBAD0_0000 => ("Fail", "a failure of no named kind"),
        0xBAD0_0001 => (
            "FeatureNotSupported",
            "not supported by this system, card or graphics API",
        ),
        0xBAD0_0002 => (
            "PlatformError",
            "an error in the graphics API, the operating system or a library NGX uses, such as NvAPI",
        ),
        0xBAD0_0003 => (
            "FeatureAlreadyExists",
            "a feature with the same parameters exists already",
        ),
        0xBAD0_0004 => ("FeatureNotFound", "no feature of this handle was found"),
        0xBAD0_0005 => (
            "InvalidParameter",
            "a parameter had the wrong value or type, or a required one was missing",
        ),
        0xBAD0_0006 => (
            "ScratchBufferTooSmall",
            "a scratch buffer was needed, and none or too small a one was given",
        ),
        0xBAD0_0007 => ("NotInitialized", "NGX was not initialised"),
        0xBAD0_0008 => (
            "UnsupportedInputFormat",
            "an input buffer has a format that is not supported",
        ),
        0xBAD0_0009 => (
            "RWFlagMissing",
            "an output buffer does not allow unordered access",
        ),
        0xBAD0_000A => ("MissingInput", "a required input was not given"),
        0xBAD0_000B => (
            "UnableToInitializeFeature",
            "the feature could not be initialised, likely because its library was not found",
        ),
        0xBAD0_000C => ("OutOfDate", "a newer driver or feature library is needed"),
        0xBAD0_000D => ("OutOfGPUMemory", "not enough GPU memory"),
        0xBAD0_000E => (
            "UnsupportedFormat",
            "a buffer has a format that is not supported",
        ),
        0xBAD0_000F => (
            "UnableToWriteToAppDataPath",
            "NGX has no permission to write to its data folder",
        ),
        0xBAD0_0010 => (
            "UnsupportedParameter",
            "a parameter or its value is not supported by this version",
        ),
        0xBAD0_0011 => (
            "Denied",
            "NVIDIA has restricted the feature for this application",
        ),
        0xBAD0_0012 => (
            "NotImplemented",
            "not implemented in this version of NGX, the driver or the feature library",
        ),
        _ => return None,
    };
    Some(ResultName { name, meaning })
}

pub(crate) fn result_text(result: u32) -> String {
    match result_name(result) {
        Some(ResultName { name, meaning }) => format!("{result:#x} ({name}: {meaning})"),
        None => format!("{result:#x}"),
    }
}

pub(crate) fn init_result_text(init_result: Option<i32>) -> String {
    init_result.map_or("not given".to_owned(), |result| result_text(result as u32))
}

#[cfg(test)]
mod result_tests {
    use super::{init_result_text, result_name, result_text, succeeded};

    const NAMES: [(u32, &str); 19] = [
        (0xBAD0_0000, "Fail"),
        (0xBAD0_0001, "FeatureNotSupported"),
        (0xBAD0_0002, "PlatformError"),
        (0xBAD0_0003, "FeatureAlreadyExists"),
        (0xBAD0_0004, "FeatureNotFound"),
        (0xBAD0_0005, "InvalidParameter"),
        (0xBAD0_0006, "ScratchBufferTooSmall"),
        (0xBAD0_0007, "NotInitialized"),
        (0xBAD0_0008, "UnsupportedInputFormat"),
        (0xBAD0_0009, "RWFlagMissing"),
        (0xBAD0_000A, "MissingInput"),
        (0xBAD0_000B, "UnableToInitializeFeature"),
        (0xBAD0_000C, "OutOfDate"),
        (0xBAD0_000D, "OutOfGPUMemory"),
        (0xBAD0_000E, "UnsupportedFormat"),
        (0xBAD0_000F, "UnableToWriteToAppDataPath"),
        (0xBAD0_0010, "UnsupportedParameter"),
        (0xBAD0_0011, "Denied"),
        (0xBAD0_0012, "NotImplemented"),
    ];

    #[test]
    fn every_failure_of_the_header_has_its_name() {
        for (at, (result, name)) in NAMES.into_iter().enumerate() {
            assert_eq!(result, 0xBAD0_0000 + at as u32, "{name}");
            assert!(!succeeded(result), "{name}");
            assert_eq!(
                result_name(result).map(|named| named.name),
                Some(name),
                "{result:#x}"
            );
        }
    }

    #[test]
    fn every_name_has_a_meaning_of_its_own() {
        let meanings: std::collections::BTreeSet<&str> = NAMES
            .iter()
            .filter_map(|&(result, _)| result_name(result))
            .map(|named| named.meaning)
            .collect();
        assert_eq!(meanings.len(), NAMES.len(), "{meanings:?}");
        assert!(meanings.iter().all(|meaning| !meaning.is_empty()));
    }

    #[test]
    fn a_result_the_header_names_is_shown_with_its_name_and_meaning() {
        assert_eq!(
            result_text(0xBAD0_0005),
            "0xbad00005 (InvalidParameter: a parameter had the wrong value or type, or a required one was missing)"
        );
        assert_eq!(
            result_text(0xBAD0_0000),
            "0xbad00000 (Fail: a failure of no named kind)"
        );
        assert!(result_text(0xBAD0_0012).starts_with("0xbad00012 (NotImplemented: "));
    }

    #[test]
    fn a_result_the_header_does_not_name_is_shown_as_its_number() {
        for (result, shown) in [
            (0xBAD0_0013, "0xbad00013"),
            (1, "0x1"),
            (0x8007_000E, "0x8007000e"),
        ] {
            assert_eq!(result_name(result), None, "{shown}");
            assert_eq!(result_text(result), shown);
        }
    }

    #[test]
    fn a_feature_init_result_is_shown_as_the_result_code_it_is() {
        let shown = init_result_text(Some(0xBAD0_000B_u32 as i32));
        assert!(
            shown.starts_with("0xbad0000b (UnableToInitializeFeature: "),
            "{shown}"
        );
        assert_eq!(init_result_text(Some(1)), "0x1");
        assert_eq!(init_result_text(None), "not given");
    }
}

type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    set_pointer: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        set_pointer: 0,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        set_pointer: 7,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        name: "overloads in declared order",
    },
];

#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_pointer(&self, name: &std::ffi::CStr, value: *const c_void) {
        let f: unsafe extern "C" fn(*mut Params, *const u8, *const c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_pointer)) };
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

pub(crate) struct Ngx {
    pub(crate) capability: GetParams,
    pub(crate) allocate: GetParams,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    pub(crate) layout: Layout,
    preset: Option<u32>,
    presets: [u32; 6],
    arch_k: bool,
    negate_jitter: bool,
    rr_available: bool,
}

unsafe impl Send for Ngx {}
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

pub(crate) fn ngx() -> Option<&'static Ngx> {
    NGX.get()
}

pub fn rr_at_start() -> bool {
    rr_available() && asked_upscaler() == DLSS && crate::rr::asked()
}

pub fn rr_available() -> bool {
    NGX.get().is_some_and(|ngx| ngx.rr_available)
}

static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

fn load_core() -> Result<(usize, String), String> {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

pub(crate) fn model_folder() -> Option<String> {
    folder_of(std::env::var("LEILA_DLSS_PATH").ok()).or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("dlss")))
            .filter(|d| d.is_dir())
            .map(|d| d.display().to_string())
    })
}

fn folder_of(value: Option<String>) -> Option<String> {
    value.filter(|folder| !folder.trim().is_empty())
}

fn rr_runtime_present(model: Option<&str>) -> bool {
    const DLL: &str = "nvngx_dlssd.dll";
    let name = wide(DLL);
    let loaded = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()) };
    !loaded.is_null()
        || model.is_some_and(|dir| std::path::Path::new(dir).join(DLL).is_file())
        || std::env::current_exe().ok().is_some_and(|exe| exe.with_file_name(DLL).is_file())
        || std::path::Path::new(DLL).is_file()
}

#[cfg(test)]
#[test]
fn a_variable_that_is_unset_empty_or_blank_names_no_folder() {
    for value in [None, Some(""), Some("  "), Some("\t")] {
        assert_eq!(folder_of(value.map(str::to_owned)), None, "{value:?}");
    }
    let named = Some(r"C:\Leila\bin\dlss".to_owned());
    assert_eq!(folder_of(named.clone()), named);
}

unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    tracing::info!(
        "NGX: the library says: {}",
        text.to_string_lossy().trim_end()
    );
}

fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"leila.probe.u32", 0x1234_5678);
        map.set_f32(c"leila.probe.f32", 2.5);
        let whole = map.get_u32(c"leila.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"leila.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        unsafe { destroy(params) };
        if whole {
            return Some(layout);
        }
    }
    None
}

fn preset() -> Option<u32> {
    let value = std::env::var("LEILA_DLSS_PRESET").ok();
    resolve_preset(value.as_deref(), pre_ada_preset_e())
}

fn pre_ada_preset_e() -> bool {
    leila_core::switch::on("LEILA_DLSS_PRESET_E_PRE_ADA")
        && crate::host::host_if_initialized().is_some_and(|h| h.is_pre_ada_nvidia())
}

fn resolve_preset(value: Option<&str>, pre_ada_e: bool) -> Option<u32> {
    match parse_preset(value) {
        Ok(Some(n)) => Some(n),
        Ok(None) => pre_ada_e.then_some(PRESET_E),
        Err(v) => {
            if pre_ada_e {
                tracing::warn!(
                    "LEILA_DLSS_PRESET=\"{v}\" is no preset NGX has (A to O, or 0 to 15): preset E is asked for this pre-Ada NVIDIA GPU (LEILA_DLSS_PRESET_E_PRE_ADA=1)"
                );
            } else {
                tracing::warn!(
                    "LEILA_DLSS_PRESET=\"{v}\" is no preset NGX has (A to O, or 0 to 15): each mode's own is asked"
                );
            }
            pre_ada_e.then_some(PRESET_E)
        }
    }
}

fn parse_preset(value: Option<&str>) -> Result<Option<u32>, &str> {
    let v = value.unwrap_or("").trim();
    if v.is_empty() {
        return Ok(None);
    }
    match v.parse::<u32>() {
        Ok(n @ 0..=15) => Ok(Some(n)),
        Ok(_) => Err(v),
        Err(_) => match v.to_ascii_uppercase().as_bytes() {
            [c @ b'A'..=b'O'] => Ok(Some(u32::from(c - b'A') + 1)),
            _ => Err(v),
        },
    }
}

fn preset_name(preset: Option<u32>) -> String {
    match preset {
        None => "by mode (K, Performance M, Ultra Performance L, Ultra Quality K)".to_owned(),
        Some(p @ 1..=15) => char::from(b'A' + (p - 1) as u8).to_string(),
        Some(n) => n.to_string(),
    }
}

fn arch_presets() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DLSS_PRESET_ARCH");
        if on {
            tracing::info!("DLSS: LEILA_DLSS_PRESET_ARCH=1: RTX 20/30 ask preset K for every quality mode");
        }
        on
    })
}

fn presets_for(preset: Option<u32>, arch: crate::mfg::Arch, arch_switch: bool) -> [u32; 6] {
    if let Some(p) = preset {
        return [p; 6];
    }
    if arch_switch && arch == crate::mfg::Arch::AmpereTuring {
        return [PRESET_K; 6];
    }
    PRESETS_BY_MODE
}

pub fn prepare() -> Result<String, String> {
    let _zone = leila_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    let model = model_folder();
    let extra = crate::latewarp::at_ngx_start(host, model.as_deref().map(std::path::Path::new));
    let (ngx, line) = initialize(&host.device, model.as_deref(), extra)
        .inspect_err(|reason| crate::latewarp::ngx_initialized(Err(reason)))?;
    let _ = NGX.set(ngx);
    crate::latewarp::ngx_initialized(Ok(extra.is_some()));
    Ok(line)
}

pub(crate) fn initialize(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    model: Option<&str>,
    extra: Option<&std::path::Path>,
) -> Result<(Ngx, String), String> {
    let (module, core) = load_core()?;
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    let (init, get_capability, allocate, destroy, create, evaluate, release): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
        )
    };
    use std::os::windows::ffi::OsStrExt;
    let paths: &'static [*const u16] = Box::leak(
        model.map(std::path::Path::new).into_iter().chain(extra)
            .map(|p| Box::leak(p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>().into_boxed_slice()).as_ptr())
            .collect(),
    );
    let log = std::env::var_os("LEILA_DLSS_LOG").is_some_and(|v| v == "1");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    let data = wide(&std::env::temp_dir().to_string_lossy());
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        return Err(format!(
            "NGX init refused ({}; core {core})",
            result_text(result)
        ));
    }
    let layout = probe(allocate, destroy).ok_or("NGX's parameter maps have neither known layout")?;
    let mut caps = std::ptr::null_mut();
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!(
            "NGX gave no capability parameters ({})",
            result_text(result)
        ));
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    let rr_capable = map.get_i32(c"SuperSamplingDenoising.Available") == Some(1);
    let rr_available = rr_capable && rr_runtime_present(model.as_deref());
    unsafe { destroy(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {}; \
             model folder {})",
            init_result_text(init_result),
            model.as_deref().unwrap_or("none: LEILA_DLSS_PATH unset")
        ));
    }
    let preset = preset();
    let arch = crate::mfg::arch();
    let arch_switch = arch_presets();
    let presets = presets_for(preset, arch, arch_switch);
    let arch_k = preset.is_none() && arch_switch && arch == crate::mfg::Arch::AmpereTuring;
    let negate_jitter = parse_negate_jitter(std::env::var("LEILA_DLSS_JITTER").ok().as_deref());
    let ngx = Ngx {
        capability: get_capability,
        allocate,
        destroy,
        create,
        evaluate,
        release,
        layout,
        preset,
        presets,
        arch_k,
        negate_jitter,
        rr_available,
    };
    let preset_label = if arch_k {
        format!("{} (RTX 20/30, LEILA_DLSS_PRESET_ARCH=1)", preset_name(Some(PRESET_K)))
    } else {
        preset_name(preset)
    };
    Ok((ngx, format!(
        "NGX core {core}, model folder {}, preset {}, parameter maps with {}{}{}",
        model.as_deref().unwrap_or("none (the program's own)"),
        preset_label,
        layout.name,
        if negate_jitter { ", jitter negated (LEILA_DLSS_JITTER=negate)" } else { "" },
        if rr_available { ", Ray Reconstruction available" } else { "" }
    )))
}

fn parse_negate_jitter(value: Option<&str>) -> bool {
    let value = value.map(std::ffi::OsStr::new);
    leila_core::switch::word_in("LEILA_DLSS_JITTER", value, &["negate"]).is_some()
}

pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

struct Feature {
    handle: usize,
    params: usize,
    history: History,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    ctx_flags: u32,
    preset: Option<u32>,
    packed: Option<bool>,
}

fn reuse_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DLSS_REUSE"))
}

static SPARE: Mutex<Vec<Arc<Feature>>> = Mutex::new(Vec::new());
static REUSED: AtomicU64 = AtomicU64::new(0);

fn current_preset(ngx: &Ngx, packed: Option<bool>) -> Option<u32> {
    if packed.is_some() {
        Some(crate::rr::preset())
    } else {
        ngx.preset
    }
}

fn spare_serves(f: &Feature, request: &FeatureRequest, flags: u32, preset: Option<u32>, packed: Option<bool>, exact_rr: bool, strict_exposure: bool) -> bool {
    let kind = if packed.is_some() { FeatureKind::RayReconstruction } else { FeatureKind::SuperResolution };
    f.output == request.output
        && request_fits(kind, f.render, request.render, exact_rr)
        && feature_exposure_fits(f.auto_exposure, request.auto_exposure, strict_exposure)
        && f.ctx_flags == flags
        && f.preset == preset
        && f.packed == packed
}

#[derive(Default)]
struct History {
    next_dispatch: AtomicU64,
}

impl History {
    fn needs_reset(&self, dispatch: u64, title_reset: bool) -> bool {
        title_reset || self.next_dispatch.load(Relaxed) != dispatch
    }

    fn skipped(&self, dispatch: u64) -> bool {
        let next = self.next_dispatch.load(Relaxed);
        next != 0 && next != dispatch
    }

    fn evaluated(&self, dispatch: u64, result: u32) {
        self.next_dispatch.store(if succeeded(result) { dispatch.wrapping_add(1) } else { 0 }, Relaxed);
    }
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = %result_text(result), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    feature: Mutex<Option<Arc<Feature>>>,
    rr_feature: Mutex<Option<Arc<Feature>>>,
    dispatches: AtomicU64,
    refused: Mutex<Refusals>,
    fsr: Option<crate::fsr::Context>,
    xess: Option<crate::xess::Context>,
}

impl Drop for Context {
    fn drop(&mut self) {
        let feature = self.feature.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        let rr_feature = self.rr_feature.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        if !reuse_asked() {
            return;
        }
        let mut evicted: Vec<Arc<Feature>> = Vec::new();
        {
            let mut spares = SPARE.lock().unwrap_or_else(|e| e.into_inner());
            for f in [feature, rr_feature].into_iter().flatten() {
                if Arc::strong_count(&f) == 1 {
                    spares.push(f);
                    while spares.len() > 2 {
                        evicted.push(spares.remove(0));
                    }
                }
            }
        }
        drop(evicted);
    }
}

static CREATED: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SIZES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = leila_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let upscaler = match upscaler_of(taken()) {
        OWN => [DLSS, FSR, DITTO].into_iter().find(|&u| ready(u)).unwrap_or(DLSS),
        u => u,
    };
    let (fsr, xess, code) = match upscaler {
        FSR | DITTO => {
            let library = if upscaler == DITTO { crate::ffx::Library::Ditto } else { crate::ffx::Library::Amd };
            let (fsr, code) = crate::fsr::create(library, desc);
            (Some(fsr), None, code)
        }
        XESS => {
            let (xess, code) = crate::xess::create(desc);
            (None, Some(xess), code)
        }
        _ => (None, None, FFX_OK),
    };
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        feature: Mutex::new(None),
        rr_feature: Mutex::new(None),
        dispatches: AtomicU64::new(0),
        refused: Mutex::new(Refusals::new(refusals_separate())),
        fsr,
        xess,
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    crate::hitch::note("the title remade its upscaler context (its frame reset)", None);
    unsafe { context.write(Arc::into_raw(Arc::new(ctx)).cast_mut().cast()) };
    code
}

pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    drop(unsafe { Arc::from_raw(ctx.cast::<Context>().cast_const()) });
    if mask_combine::enabled() {
        mask_combine::release();
    }
    if sanitize::enabled() {
        sanitize::release();
    }
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            let count = (8.0f32 * (display as f32 / render as f32).powf(2.0)) as i32;
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn dispatch_upscale(upscale: [u32; 2], max_upscale: [u32; 2]) -> [u32; 2] {
    if upscale[0] == 0 || upscale[1] == 0 { max_upscale } else { upscale }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = %result_text(result),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= 0.98 => 5,
        r if r >= 0.65 => 2,
        r if r >= 0.57 => 1,
        r if r >= 0.49 => 0,
        _ => 3,
    }
}

fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    packed: Option<bool>,
) -> Option<Feature> {
    let _zone = leila_tracy::zone!("upscaler: make the feature");
    let rr = packed.is_some();
    let mut params = std::ptr::null_mut();
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        if !rr {
            refuse("allocating a parameter map", result);
        }
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let mut flags = 0;
    if ctx.flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx.flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx.flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx.flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    let (feature_id, preset) = if let Some(is_packed) = packed {
        map.set_i32(c"DLSS.Denoise.Mode", 1);
        if crate::rr::quality().hit_distance {
            map.set_u32(c"DLSS.Roughness.Mode", u32::from(is_packed));
            map.set_u32(c"DLSS.Use.HW.Depth", 1);
        } else {
            map.set_i32(c"DLSS.Roughness.Mode", i32::from(is_packed));
            map.set_i32(c"DLSS.Use.HW.Depth", 1);
        }
        for hint in [
            c"RayReconstruction.Hint.Render.Preset.DLAA",
            c"RayReconstruction.Hint.Render.Preset.Quality",
            c"RayReconstruction.Hint.Render.Preset.Balanced",
            c"RayReconstruction.Hint.Render.Preset.Performance",
            c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
            c"RayReconstruction.Hint.Render.Preset.UltraQuality",
        ] {
            map.set_u32(hint, crate::rr::preset());
        }
        (NGX_FEATURE_SUPER_SAMPLING_DENOISING, Some(crate::rr::preset()))
    } else {
        for (hint, preset) in [
            c"DLSS.Hint.Render.Preset.DLAA",
            c"DLSS.Hint.Render.Preset.Quality",
            c"DLSS.Hint.Render.Preset.Balanced",
            c"DLSS.Hint.Render.Preset.Performance",
            c"DLSS.Hint.Render.Preset.UltraPerformance",
            c"DLSS.Hint.Render.Preset.UltraQuality",
        ]
        .into_iter()
        .zip(ngx.presets)
        {
            map.set_u32(hint, preset);
        }
        (NGX_FEATURE_SUPER_SAMPLING, ngx.preset.or(ngx.arch_k.then_some(PRESET_K)))
    };
    let mut handle = std::ptr::null_mut();
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory(if rr {
        "right before the DLSS Ray Reconstruction feature is made"
    } else {
        "right before the DLSS feature is made"
    });
    let began = std::time::Instant::now();
    let result = unsafe { (ngx.create)(list, feature_id, params, &mut handle) };
    crate::hitch::note(if rr { "DLSS Ray Reconstruction feature made" } else { "DLSS feature made" }, Some(began.elapsed()));
    memory(if rr {
        "right after the DLSS Ray Reconstruction feature is made"
    } else {
        "right after the DLSS feature is made"
    });
    if !succeeded(result) || handle.is_null() {
        unsafe { (ngx.destroy)(params) };
        if rr {
            once_failed("creating the Ray Reconstruction feature", result);
        } else {
            once_failed("creating the feature", result);
            refuse("creating the feature", result);
        }
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = preset_name(preset),
        flags = format_args!("{flags:#x}"),
        ray_reconstruction = rr,
        packed_roughness = packed,
        "DLSS: feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        auto_exposure,
        ctx_flags: ctx.flags,
        preset,
        packed,
    })
}

fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = crate::resource::alias_of(resource).is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

pub(crate) const CARD_UPSCALING: &str = "layer: DLSS upscaling";

#[derive(Clone, Copy, PartialEq, Eq)]
struct FeatureRequest {
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatureKind {
    SuperResolution,
    RayReconstruction,
}

fn refusals_separate() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DLSS_REFUSAL_KEEP");
        tracing::info!(
            on,
            "DLSS: a refused feature request is kept per auto-exposure (LEILA_DLSS_REFUSAL_KEEP)"
        );
        on
    })
}

#[derive(Default)]
struct Refusals {
    super_resolution: [Option<FeatureRequest>; 2],
    ray_reconstruction: [Option<FeatureRequest>; 2],
    separate: bool,
    blocked: u32,
}

impl Refusals {
    fn new(separate: bool) -> Self {
        Self { separate, ..Self::default() }
    }

    fn slot(&mut self, kind: FeatureKind) -> &mut [Option<FeatureRequest>; 2] {
        match kind {
            FeatureKind::SuperResolution => &mut self.super_resolution,
            FeatureKind::RayReconstruction => &mut self.ray_reconstruction,
        }
    }

    fn set(&mut self, kind: FeatureKind, refused: Option<FeatureRequest>) {
        let separate = self.separate;
        let slot = self.slot(kind);
        match refused {
            Some(request) if separate => slot[usize::from(request.auto_exposure)] = Some(request),
            Some(request) => slot[0] = Some(request),
            None => *slot = [None, None],
        }
    }

    fn blocks(&mut self, kind: FeatureKind, request: FeatureRequest) -> bool {
        let at = if self.separate { usize::from(request.auto_exposure) } else { 0 };
        self.slot(kind)[at] == Some(request)
    }
}

fn exposure_match() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DLSS_EXPOSURE_MATCH"))
}

fn feature_exposure_fits(feature: bool, request: bool, strict: bool) -> bool {
    if strict { feature == request } else { feature || !request }
}

impl Context {
    fn rr_refused(&self, request: FeatureRequest) -> bool {
        self.rr_refused_in(request, crate::rrraw::state::boot_mode())
    }

    fn rr_refused_in(&self, request: FeatureRequest, raw: bool) -> bool {
        let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        if !refused.blocks(FeatureKind::RayReconstruction, request) {
            return false;
        }
        if !raw {
            return true;
        }
        refused.blocked += 1;
        if refused.blocked < RAW_RETRY {
            return true;
        }
        refused.blocked = 0;
        refused.set(FeatureKind::RayReconstruction, None);
        tracing::info!("Ray Reconstruction: the feature is tried again, raw reflections need it");
        false
    }
}

const RAW_RETRY: u32 = 600;

fn rr_exact_size() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_RR_EXACT_SIZE").is_ok_and(|v| {
            let v = v.trim();
            v == "1"
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
        })
    })
}

fn request_fits(kind: FeatureKind, made: [u32; 2], asked: [u32; 2], exact_rr: bool) -> bool {
    if kind == FeatureKind::RayReconstruction && exact_rr {
        made == asked
    } else {
        asked[0] <= made[0] && asked[1] <= made[1]
    }
}

fn ensure_feature(
    ngx: &Ngx,
    ctx: &Context,
    slot: &Mutex<Option<Arc<Feature>>>,
    list: &crate::host::HostList,
    request: FeatureRequest,
    packed: Option<bool>,
    kind: FeatureKind,
) -> (Option<Arc<Feature>>, bool) {
    let mut dropped: Vec<Arc<Feature>> = Vec::new();
    let (feature, made_here) = {
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        let exact_rr = rr_exact_size();
        let fits = slot.as_ref().is_some_and(|f| {
            f.output == request.output
                && request_fits(kind, f.render, request.render, exact_rr)
                && feature_exposure_fits(f.auto_exposure, request.auto_exposure, exposure_match())
        });
        let mut refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
        if fits {
            (slot.clone(), false)
        } else if let Some(feature) = reuse_asked()
            .then(|| {
                let want = current_preset(ngx, packed);
                let mut spares = SPARE.lock().unwrap_or_else(|e| e.into_inner());
                let at = spares.iter().position(|f| {
                    spare_serves(f, &request, ctx.flags, want, packed, exact_rr, exposure_match())
                        && !(exact_rr && kind == FeatureKind::RayReconstruction && f.render != request.render)
                });
                at.map(|i| spares.remove(i))
            })
            .flatten()
        {
            feature.history.next_dispatch.store(0, Relaxed);
            let n = REUSED.fetch_add(1, Relaxed) + 1;
            tracing::info!(
                render = format_args!("{}x{}", feature.render[0], feature.render[1]),
                output = format_args!("{}x{}", feature.output[0], feature.output[1]),
                ray_reconstruction = packed.is_some(),
                reused = n,
                "DLSS: the feature of the title's last context taken again (no new feature, no hitch)"
            );
            crate::hitch::note("DLSS feature of the last context reused", None);
            let old = std::mem::replace(&mut *slot, Some(feature.clone()));
            dropped.extend(old);
            (Some(feature), false)
        } else if refused.blocks(kind, request) {
            dropped.extend(slot.take());
            (None, false)
        } else {
            crate::cardzones::own(list, CARD_UPSCALING);
            dropped.extend(std::mem::take(&mut *SPARE.lock().unwrap_or_else(|e| e.into_inner())));
            let made = {
                let _held = lock();
                make_feature(
                    ngx,
                    ctx,
                    list.list.as_raw(),
                    request.render,
                    request.output,
                    request.auto_exposure,
                    packed,
                )
            };
            refused.set(kind, made.is_none().then_some(request));
            let feature = made.map(Arc::new);
            let old = std::mem::replace(&mut *slot, feature.clone());
            dropped.extend(old);
            (feature, true)
        }
    };
    drop(dropped);
    (feature, made_here)
}

static SR_USED: AtomicU64 = AtomicU64::new(0);

fn frees_idle_feature() -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    ASKED.get_or_init(|| crate::cardroom::part("LEILA_DLSS_IDLE_FREE")).unwrap_or_else(crate::cardroom::on)
}

fn release_idle(slot: &Mutex<Option<Arc<Feature>>>) {
    let old = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(old);
}

fn rr_planes(planes: [f32; 2]) -> [f32; 2] {
    static SORT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *SORT.get_or_init(|| !leila_core::switch::off("LEILA_RR_PLANES_SORT")) { sorted_planes(planes) } else { planes }
}

fn sorted_planes(planes: [f32; 2]) -> [f32; 2] {
    [planes[0].min(planes[1]), planes[0].max(planes[1])]
}

fn view_to_clip(planes: [f32; 2], fov: f32, aspect: f32, depth_inverted: bool) -> Option<[[f32; 4]; 4]> {
    let (near, far) = (planes[0], planes[1]);
    let tan_half = (fov * 0.5).tan();
    if !(near.is_finite()
        && far.is_finite()
        && near > 0.0
        && far > near
        && tan_half.is_finite()
        && tan_half > 0.0
        && aspect.is_finite()
        && aspect > 0.0)
    {
        return None;
    }
    let (a, b) = if depth_inverted {
        (near / (far - near), far * near / (far - near))
    } else {
        (far / (near - far), far * near / (near - far))
    };
    Some([
        [1.0 / (aspect * tan_half), 0.0, 0.0, 0.0],
        [0.0, 1.0 / tan_half, 0.0, 0.0],
        [0.0, 0.0, a, -1.0],
        [0.0, 0.0, b, 0.0],
    ])
}

const CLIP_HOLD_FRAMES: u32 = 8;

fn clip_hold() -> bool {
    static HOLD: OnceLock<bool> = OnceLock::new();
    *HOLD.get_or_init(|| !leila_core::switch::off("LEILA_RR_CLIP_HOLD"))
}

type LastClip = Option<([[f32; 4]; 4], [[f32; 4]; 4], u32)>;

fn held_clip(last: &mut LastClip, view: [[f32; 4]; 4], clip: Option<[[f32; 4]; 4]>) -> Option<[[f32; 4]; 4]> {
    match (clip, last.as_mut()) {
        (Some(clip), _) => {
            *last = Some((view, clip, 0));
            Some(clip)
        }
        (None, Some((seen, held, misses))) if *seen == view && *misses < CLIP_HOLD_FRAMES => {
            *misses += 1;
            Some(*held)
        }
        _ => None,
    }
}

fn forward_z([mut to_view, mut to_clip]: [[[f32; 4]; 4]; 2]) -> [[[f32; 4]; 4]; 2] {
    for row in &mut to_view {
        row[2] = -row[2];
    }
    to_clip[2] = to_clip[2].map(|v| -v);
    [to_view, to_clip]
}

fn raw_guides(
    list: &crate::host::HostList,
    frame: crate::rrraw::state::BootFrame,
    guides: &crate::rr::Guides,
    title_depth: This,
    render: [u32; 2],
    jitter: [f32; 2],
    camera: Option<crate::rrraw::hit::Camera>,
) -> Result<ID3D12Resource, &'static str> {
    use crate::rrraw;
    if !guides.converted {
        return Err("the guides of this frame are the title's own textures");
    }
    let depth = crate::resource::host_resource(title_depth).ok_or("the raw evaluate has no scene depth")?;
    let hit = crate::rr::hit_target(render).ok_or("no hit distance guide")?;
    let camera = camera.ok_or("no camera for the raw reflections")?;
    let trace = rrraw::boot_hit_trace(frame, depth, render, camera)?;
    let targets = rrraw::guides::Targets { specular: &guides.specular, normals: &guides.normals, hit: &hit };
    let key = rrraw::guides::surfaces::capture_key().filter(|_| frame.token.knobs.guides);
    list.flush_pending_barriers();
    rrraw::record_surface_chain(list, &trace, depth, &guides.albedo, targets, jitter, frame.token, key)?;
    list.keep(&hit);
    Ok(hit)
}

fn luma_reactive(title_reactive: bool, fallback: bool, title_mask: bool) -> bool {
    !title_reactive || (fallback && !title_mask)
}

struct ReactiveMask {
    texture: ID3D12Resource,
    held: crate::resource::Held,
    restore: Option<u32>,
}

fn reactive_state(state: u32, fallback: bool) -> Option<(bool, u32)> {
    use crate::ffx::{STATE_COMPUTE_READ, STATE_PIXEL_COMPUTE_READ, STATE_UNORDERED_ACCESS};
    if !fallback {
        return match state {
            STATE_COMPUTE_READ | STATE_PIXEL_COMPUTE_READ => Some((false, crate::fsr::legacy_state(state))),
            STATE_UNORDERED_ACCESS => Some((true, crate::fsr::legacy_state(state))),
            _ => None,
        };
    }
    const KNOWN: u32 = 0x37F;
    if state & !KNOWN != 0 {
        return None;
    }
    let legacy = crate::fsr::legacy_state(state);
    Some((state & STATE_COMPUTE_READ == 0, legacy))
}

const MASK_OFFSET: usize = 0xD8;
const TRANSPARENCY_OFFSET: usize = 0x108;

impl ReactiveMask {
    fn from_title(list: &crate::host::HostList, desc: *const u8, render: [u32; 2]) -> Option<Self> {
        use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8_UNORM;

        Self::at(list, desc, MASK_OFFSET, |copy| {
            let d = unsafe { copy.GetDesc() };
            d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.DepthOrArraySize == 1
                && d.SampleDesc.Count == 1 && d.MipLevels == 1 && d.Format == DXGI_FORMAT_R8_UNORM
                && !d.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
                && d.Width == u64::from(render[0]) && d.Height == render[1]
        })
    }

    fn transparency(list: &crate::host::HostList, desc: *const u8, render: [u32; 2]) -> Option<Self> {
        if read::<usize>(desc, TRANSPARENCY_OFFSET) == read::<usize>(desc, MASK_OFFSET) {
            return None;
        }
        Self::at(list, desc, TRANSPARENCY_OFFSET, |copy| mask_combine::readable(copy, render).is_some())
    }

    fn at(
        list: &crate::host::HostList,
        desc: *const u8,
        offset: usize,
        usable: impl FnOnce(&ID3D12Resource) -> bool,
    ) -> Option<Self> {
        let mask: crate::ffx::Resource = read(desc, offset);
        let (move_mask, legacy) = reactive_state(mask.state, crate::rr::reactive_fallback())?;
        let held = crate::resource::held_texture(mask.resource as usize)?;
        if crate::resource::alias_of(held.get()).is_some() {
            return None;
        }
        let copy = crate::resource::host_copy_made(held.get())?;
        if !usable(&copy.texture) {
            return None;
        }
        if list.layout_stated_here(&copy, 0).is_some_and(|layout| {
            if move_mask {
                layout != crate::barriers::state_layout(legacy)
            } else {
                !crate::barriers::holds(layout, crate::barriers::ACCESS_SHADER_RESOURCE)
            }
        }) {
            return None;
        }
        if move_mask {
            crate::barriers::title_transition(list, held.get() as usize, u32::MAX, legacy, 0x40);
        }
        list.keep(&copy.texture);
        Some(Self {
            texture: copy.texture.clone(),
            held,
            restore: move_mask.then_some(legacy),
        })
    }

    fn restore(&self, list: &crate::host::HostList) {
        if let Some(legacy) = self.restore {
            crate::barriers::title_transition(list, self.held.get() as usize, u32::MAX, 0x40, legacy);
        }
    }
}

fn sr_reactive() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_DLSS_REACTIVE");
        if on {
            tracing::info!("DLSS: the title's reactive mask is given to Super Resolution (LEILA_DLSS_REACTIVE=1)");
        }
        on
    })
}

fn sr_bias_mask(enabled: bool, mask: Option<*mut c_void>) -> *mut c_void {
    if enabled { mask.unwrap_or(std::ptr::null_mut()) } else { std::ptr::null_mut() }
}

#[test]
fn title_bias_mask_only_accepts_known_ffx_states() {
    assert_eq!(reactive_state(crate::ffx::STATE_UNORDERED_ACCESS, false), Some((true, 0x8)));
    assert_eq!(reactive_state(crate::ffx::STATE_COMPUTE_READ, false), Some((false, 0x40)));
    assert_eq!(reactive_state(crate::ffx::STATE_PIXEL_COMPUTE_READ, false), Some((false, 0xC0)));
    assert_eq!(reactive_state(0, false), None);
    assert_eq!(reactive_state(0xff, false), None);
}

#[test]
fn reactive_fallback_maps_every_state_the_runtime_maps() {
    use crate::ffx::{STATE_COMPUTE_READ, STATE_PIXEL_COMPUTE_READ, STATE_UNORDERED_ACCESS};
    assert_eq!(reactive_state(STATE_COMPUTE_READ, true), Some((false, 0x40)));
    assert_eq!(reactive_state(STATE_PIXEL_COMPUTE_READ, true), Some((false, 0xC0)));
    assert_eq!(reactive_state(STATE_UNORDERED_ACCESS, true), Some((true, 0x8)));
    assert_eq!(reactive_state(1 << 3, true), Some((true, 0x80)));
    assert_eq!(reactive_state(0, true), Some((true, 0)));
    assert_eq!(reactive_state(1 << 0, true), Some((true, 0)));
    assert_eq!(reactive_state(0xff, true), None);
    assert_eq!(reactive_state(1 << 7, true), None);
}

#[test]
fn brightness_reactive_mask_stays_when_the_title_mask_is_missing() {
    assert!(luma_reactive(false, false, false));
    assert!(luma_reactive(false, true, true));
    assert!(!luma_reactive(true, false, false), "title reactive only, absent mask");
    assert!(!luma_reactive(true, false, true));
    assert!(!luma_reactive(true, true, true), "title mask used when present");
    assert!(luma_reactive(true, true, false), "fallback when absent");
}

fn guide_bindings(
    albedo: *mut c_void,
    specular: *mut c_void,
    normals: *mut c_void,
    roughness: Option<*mut c_void>,
    hit: Option<*mut c_void>,
    reactive: Option<*mut c_void>,
    specular_mv: Option<*mut c_void>,
) -> [(&'static std::ffi::CStr, *mut c_void); 7] {
    [
        (c"DLSS.Input.DiffuseAlbedo", albedo),
        (c"DLSS.Input.SpecularAlbedo", specular),
        (c"GBuffer.Normals", normals),
        (c"GBuffer.Roughness", roughness.unwrap_or(std::ptr::null_mut())),
        (c"DLSSD.SpecularHitDistance", hit.unwrap_or(std::ptr::null_mut())),
        (c"DLSS.Input.Bias.Current.Color.Mask", reactive.unwrap_or(std::ptr::null_mut())),
        (c"GBuffer.SpecularMvec", specular_mv.unwrap_or(std::ptr::null_mut())),
    ]
}

#[allow(clippy::too_many_arguments)]
fn set_eval_common(
    _held: &std::sync::MutexGuard<'static, ()>,
    map: &Map,
    color: *mut c_void,
    out: *mut c_void,
    depth: *mut c_void,
    vectors: *mut c_void,
    exposure: Option<*mut c_void>,
    jitter: [f32; 2],
    scale: [f32; 2],
    reset: bool,
    render: [u32; 2],
    pre_exposure: f32,
    frame_ms: f32,
) {
    let safe_jitter = sanitize_jitter(jitter);
    let safe_scale = sanitize_mv_scale(scale);
    let (safe_pre_exposure, safe_frame_ms) = sanitize_scalars(pre_exposure, frame_ms);
    map.set_resource(c"Color", color);
    map.set_resource(c"Output", out);
    map.set_resource(c"Depth", depth);
    map.set_resource(c"MotionVectors", vectors);
    map.set_resource(c"ExposureTexture", exposure.unwrap_or(std::ptr::null_mut()));
    map.set_f32(c"Jitter.Offset.X", safe_jitter[0]);
    map.set_f32(c"Jitter.Offset.Y", safe_jitter[1]);
    map.set_f32(c"MV.Scale.X", safe_scale[0]);
    map.set_f32(c"MV.Scale.Y", safe_scale[1]);
    map.set_i32(c"Reset", i32::from(reset));
    map.set_f32(c"Sharpness", 0.0);
    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
    map.set_f32(c"DLSS.Pre.Exposure", safe_pre_exposure);
    map.set_f32(c"DLSS.Exposure.Scale", 1.0);
    map.set_f32(c"FrameTimeDeltaInMsec", safe_frame_ms);
}

pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    let shared = ctx.cast::<Context>().cast_const();
    let ctx = unsafe { &*shared };
    let title_list = read::<usize>(desc, 0x10) as This;
    if raw_in_order(ctx) && crate::list::is_front(title_list) {
        let owned = unsafe {
            Arc::increment_strong_count(shared);
            Arc::from_raw(shared)
        };
        let kept = unsafe { desc.cast::<[u8; 0x1B0]>().read_unaligned() };
        let resources = [0x18, 0x48, 0x78, 0xA8, 0x138, MASK_OFFSET, TRANSPARENCY_OFFSET].map(|offset| {
            let resource = read::<usize>(desc, offset) as This;
            if crate::resource::host_copy_made(resource).is_some() { resource } else { std::ptr::null() }
        });
        let inputs = crate::dlssfg::TitleFrameInputs::capture();
        if crate::list::defer_rr_evaluate(title_list, &resources, move |back| {
            inputs.replay(|| dispatch_recorded(&owned, kept.as_ptr(), back));
        }) {
            return FFX_OK;
        }
    }
    dispatch_recorded(ctx, desc, title_list)
}

fn raw_in_order(ctx: &Context) -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    ctx.fsr.is_none()
        && ctx.xess.is_none()
        && crate::rrraw::state::boot_surfaces()
        && crate::rr::ready()
        && *ASKED.get_or_init(|| !leila_core::switch::off("LEILA_RR_IN_ORDER"))
}

#[derive(Default)]
struct RawOrder {
    evaluates: u32,
    own_camera: u32,
    own_surfaces: u32,
    off: [f32; 2],
}

fn note_raw_order(own: Option<&crate::rrraw::hit::Camera>, title: Option<crate::rrraw::hit::Camera>, render: [u32; 2]) {
    static ORDER: Mutex<Option<RawOrder>> = Mutex::new(None);
    let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let o = order.get_or_insert_with(RawOrder::default);
    o.evaluates += 1;
    o.own_camera += u32::from(own.is_some());
    o.own_surfaces +=
        u32::from(crate::rr::gbuffer::latest_for(render).is_some_and(|b| b.frame == crate::queue::presented() + 1));
    if let (Some(own), Some(title)) = (own, title) {
        let far = (0..3).map(|i| (own.position[i] - title.position[i]).powi(2)).sum::<f32>().sqrt();
        let facing = (0..3).map(|i| own.view_to_world[2][i] * title.view_to_world[2][i]).sum::<f32>();
        o.off = [o.off[0].max(far), o.off[1].max(facing.clamp(-1.0, 1.0).acos().to_degrees())];
    }
    if o.evaluates == 600 {
        tracing::info!(
            evaluates = o.evaluates,
            own_camera = o.own_camera,
            own_surfaces = o.own_surfaces,
            title_camera_off_m = o.off[0],
            title_camera_off_deg = o.off[1],
            early = crate::list::rr_early(),
            "raw reflections: what Ray Reconstruction had of its own frame"
        );
        *o = RawOrder::default();
    }
}

fn dispatch_recorded(ctx: &Context, desc: *const u8, title_list: This) -> u32 {
    let _zone = leila_tracy::zone!("upscaler: evaluate");
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, out) =
        (resource(0x18), resource(0x48), resource(0x78), resource(0xA8), resource(0x138));
    let mut jitter: [f32; 2] = [read(desc, 0x168), read(desc, 0x16C)];
    if ctx.fsr.is_none() && ctx.xess.is_none() && NGX.get().is_some_and(|ngx| ngx.negate_jitter) {
        jitter = [-jitter[0], -jitter[1]];
    }
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    note_render(render);
    let upscale: [u32; 2] = dispatch_upscale([read(desc, 0x180), read(desc, 0x184)], ctx.max_upscale);
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    let reset = read::<u8>(desc, 0x198) != 0;
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && ctx.fsr.is_none() && ctx.xess.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    for (i, v) in render.iter().chain(&upscale).enumerate() {
        SIZES[i].store(*v, Relaxed);
    }
    if upscale[0] > 0 && render[0] > 0 {
        crate::mip_bias::set_scale(Some(render[0] as f32 / upscale[0] as f32));
    }
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                upscaler = if ctx.fsr.is_some() {
                    "FSR"
                } else if ctx.xess.is_some() {
                    "XeSS"
                } else {
                    "DLSS"
                },
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    crate::vrs::upscaler_input(render, || {
        crate::resource::host_resource(color).map_or([0, 0], |c| {
            let d = unsafe { c.GetDesc() };
            [d.Width, u64::from(d.Height)]
        })
    });
    if let Some(fsr) = &ctx.fsr {
        return crate::fsr::dispatch(fsr, ctx.flags, desc, title_list);
    }
    if let Some(xess) = &ctx.xess {
        crate::list::to_direct(title_list);
        let mut code = FFX_ERROR;
        let mut ran = false;
        crate::list::with_state(title_list, |list, state| {
            ran = true;
            let asked = crate::xess::Dispatch {
                color,
                depth,
                vectors,
                exposure,
                output: out,
                jitter,
                vectors_scale: scale,
                render,
                upscale,
                pre_exposure,
                reset,
            };
            if crate::xess::dispatch(xess, list, state, &asked).is_err() {
                return;
            }
            code = FFX_OK;
            if let Some(out_host) = crate::dlss::output_resource(list, out) {
                crate::sharpen::record(list, state, out_host.as_raw(), ctx.flags & FFX_HDR != 0, None);
            }
            if crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth,
                    vectors,
                    depth_state: read(
                        desc,
                        0x48 + std::mem::offset_of!(crate::ffx::Resource, state),
                    ),
                    vectors_state: read(
                        desc,
                        0x78 + std::mem::offset_of!(crate::ffx::Resource, state),
                    ),
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes: [read(desc, 0x19C), read(desc, 0x1A0)],
                    fov: read(desc, 0x1A4),
                    depth_inverted: ctx.flags & FFX_DEPTH_INVERTED != 0,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            ) {
                state.after_foreign(list);
            }
            crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
        });
        if !ran {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    list = format_args!("{:#x}", title_list as usize),
                    "XeSS: a dispatch recorded nothing; the list the title named has no host list (said once)"
                );
            }
        }
        return code;
    }
    let Some(ngx) = NGX.get() else { return FFX_ERROR };
    let dispatch = ctx.dispatches.fetch_add(1, Relaxed).wrapping_add(1);
    let mut code = FFX_ERROR;
    let mut ran = false;
    let (title_depth, title_vectors) = (depth, vectors);
    crate::list::to_direct(title_list);
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let color_res = input_resource(list, color);
        let depth_res = input_resource(list, title_depth);
        let found = (
            color_res.map(ID3D12Resource::as_raw),
            depth_res.map(ID3D12Resource::as_raw),
            input(list, vectors),
            output(list, out),
        );
        let (Some(color), Some(depth), Some(vectors), Some(out)) = found else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    colour = found.0.is_some(),
                    depth = found.1.is_some(),
                    motion_vectors = found.2.is_some(),
                    output = found.3.is_some(),
                    "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                     output keeps what it had (said once; counted)"
                );
            }
            return;
        };
        let vector_area = if ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0 { upscale } else { render };
        let clean = sanitize::when(sanitize::enabled() || crate::rrraw::state::boot_mode(), || {
            sanitize::record_pair(list, state, color, render, vectors, vector_area)
        });
        let eval_color = clean.0.as_ref().map_or(color, Interface::as_raw);
        let eval_vectors = clean.1.as_ref().map_or(vectors, Interface::as_raw);
        let unsharpened = crate::sharpen::target(list, out, upscale, ctx.flags & FFX_HDR != 0);
        let eval_out = unsharpened.as_ref().map_or(out, crate::sharpen::Target::raw);
        let exposure = input(list, exposure);
        if exposure.is_none() {
            NO_EXPOSURE.fetch_add(1, Relaxed);
        }
        let raw = list.list.as_raw();
        let planes: [f32; 2] = rr_planes([read(desc, 0x19C), read(desc, 0x1A0)]);
        let depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0;
        let wanted_render = [ctx.max_render[0].max(render[0]), ctx.max_render[1].max(render[1])];
        let auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0 || exposure.is_none();
        let request = FeatureRequest { render: wanted_render, output: upscale, auto_exposure };
        let mut foreign_state = false;
        let mut taken = None;
        let mut rr = false;
        if crate::rr::ready() {
            state.before_foreign(list);
            foreign_state = true;
            let raw_frame = crate::rrraw::state::boot_frame();
            let title_jitter = [read(desc, 0x168), read(desc, 0x16C)];
            let raw_camera = raw_frame.and_then(|frame| {
                let own = crate::resource::host_resource(title_depth)
                    .and_then(|depth| crate::rrraw::boot_trace_camera(frame, depth, render, title_jitter));
                let title = crate::dlssfg::title_camera().and_then(|camera| {
                    let aspect = render[0] as f32 / render[1].max(1) as f32;
                    crate::rrraw::hit::Camera::from_world(
                        camera.matrix,
                        view_to_clip(planes, read(desc, 0x1A4), aspect, depth_inverted)?,
                    )
                });
                note_raw_order(own.as_ref(), title, render);
                own.or(title)
            });
            if let Some(camera) = &raw_camera {
                crate::rr::note_raw_view(camera);
            }
            let request = FeatureRequest { auto_exposure: auto_exposure && raw_frame.is_none(), ..request };
            let title_reactive = crate::rr::quality().title_reactive;
            let fallback = crate::rr::reactive_fallback();
            let mut reactive = if title_reactive && fallback {
                let mask = ReactiveMask::from_title(list, desc, render);
                static SAID: AtomicU32 = AtomicU32::new(0);
                let bit = if mask.is_some() { 2 } else { 1 };
                if SAID.fetch_or(bit, Relaxed) & bit == 0 {
                    tracing::info!(present = mask.is_some(), "Ray Reconstruction: title reactive mask");
                }
                mask
            } else {
                None
            };
            let luma_source = if luma_reactive(title_reactive, fallback, reactive.is_some()) {
                color_res
            } else {
                None
            };
            let guides = if ctx.rr_refused(request) {
                crate::rr::creation_failed();
                None
            } else {
                crate::rr::gather(
                    list,
                    render,
                    ctx.flags,
                    luma_source,
                    depth_res,
                    planes,
                    depth_inverted,
                    (title_vectors as usize, title_depth as usize),
                )
            };
            if let Some(guides) = guides {
                let (made, _) =
                    ensure_feature(ngx, ctx, &ctx.rr_feature, list, request, Some(guides.packed), FeatureKind::RayReconstruction);
                if let Some(f) = made {
                    let map = Map { params: f.params as *mut Params, layout: ngx.layout };
                    let matrices = guides.view.and_then(|v| {
                        let fov: f32 = read(desc, 0x1A4);
                        let clip = v.projection.filter(|_| depth_inverted).or_else(|| {
                            view_to_clip(planes, fov, render[0] as f32 / render[1].max(1) as f32, depth_inverted)
                        });
                        if !clip_hold() {
                            return clip.map(|clip| (v.world_to_view, clip));
                        }
                        if clip.is_none() {
                            static SAID: AtomicU32 = AtomicU32::new(0);
                            if SAID.load(Relaxed) < 16 {
                                SAID.fetch_add(1, Relaxed);
                                tracing::info!(?planes, fov, depth_inverted, "Ray Reconstruction: camera planes/FOV rejected for a frame");
                            }
                        }
                        static LAST_CLIP: Mutex<LastClip> = Mutex::new(None);
                        let mut last = LAST_CLIP.lock().unwrap_or_else(|e| e.into_inner());
                        held_clip(&mut last, v.world_to_view, clip).map(|clip| (v.world_to_view, clip))
                    });
                    let matrices = match matrices {
                        Some((to_view, to_clip)) if raw_camera.is_some() => {
                            let [to_view, to_clip] = forward_z([to_view, to_clip]);
                            Some((to_view, to_clip))
                        }
                        other => other,
                    };
                    let raw_reset = raw_frame.is_some() && crate::rrraw::state::boot_eval_reset();
                    let raw_hit = raw_frame.and_then(|frame| {
                        raw_guides(list, frame, &guides, title_depth, render, title_jitter, raw_camera)
                            .inspect_err(|why| crate::rrraw::state::boot_refused(frame, why))
                            .ok()
                    });
                    if title_reactive && !fallback {
                        let mask = ReactiveMask::from_title(list, desc, render);
                        static SAID: AtomicU32 = AtomicU32::new(0);
                        let bit = if mask.is_some() { 2 } else { 1 };
                        if SAID.fetch_or(bit, Relaxed) & bit == 0 {
                            tracing::info!(present = mask.is_some(), "Ray Reconstruction: title reactive mask");
                        }
                        reactive = mask;
                    }
                    let glass = mask_combine::wanted(
                        mask_combine::enabled(),
                        title_reactive,
                        reactive.is_some(),
                        guides.reactive.is_some(),
                    )
                    .then(|| ReactiveMask::transparency(list, desc, render))
                    .flatten();
                    let combined = glass.as_ref().and_then(|glass| {
                        mask_combine::record(list, reactive.as_ref().map(|m| &m.texture), &glass.texture, render)
                    });
                    let mut hit = raw_hit.as_ref().or(guides.hit.as_ref()).map(Interface::as_raw);
                    if crate::rr::quality().hit_distance {
                        if matrices.is_none() || guides.specular_mv.is_some() {
                            hit = None;
                        }
                        crate::rr::reflections::report(hit.is_some(), matrices.is_some());
                    }
                    crate::cardzones::own(list, "layer: upscaler (DLSS Ray Reconstruction)");
                    crate::cardzones::own(list, CARD_UPSCALING);
                    let (result, reset) = {
                        let held = lock();
                        let reset = f.history.needs_reset(dispatch, reset || crate::rr::switching(true) || raw_reset);
                        set_eval_common(
                            &held, &map, eval_color, eval_out, depth, eval_vectors, exposure, jitter, scale, reset, render, pre_exposure,
                            frame_ms,
                        );
                        for (name, value) in guide_bindings(
                            guides.albedo.as_raw(),
                            guides.specular.as_raw(),
                            guides.normals.as_raw(),
                            guides.roughness.as_ref().map(Interface::as_raw),
                            hit,
                            combined
                                .as_ref()
                                .or(reactive.as_ref().map(|m| &m.texture))
                                .or(guides.reactive.as_ref())
                                .map(Interface::as_raw),
                            guides.specular_mv.as_ref().map(Interface::as_raw),
                        ) {
                            map.set_resource(name, value);
                        }
                        let (world_to_view, clip) = matrices
                            .as_ref()
                            .map_or((std::ptr::null(), std::ptr::null()), |(w, c)| (w.as_ptr().cast(), c.as_ptr().cast()));
                        map.set_pointer(c"WorldToViewMatrix", world_to_view);
                        map.set_pointer(c"ViewToClipMatrix", clip);
                        let result = if crate::ablate::left_out(crate::flip::NO_UPSCALE) {
                            1
                        } else {
                            unsafe { (ngx.evaluate)(raw, f.handle as *const c_void, map.params, std::ptr::null()) }
                        };
                        f.history.evaluated(dispatch, result);
                        (result, reset)
                    };
                    if let Some(glass) = &glass {
                        glass.restore(list);
                    }
                    if let Some(frame) = raw_frame {
                        let (hit, reconstructed) = (hit.is_some() && raw_hit.is_some(), succeeded(result));
                        list.after_signal(move |fence| {
                            let sent = fence.queue == crate::queues::GRAPHICS && fence.value != u64::MAX;
                            crate::rrraw::state::boot_evaluated(frame, hit && sent, reconstructed && sent, sent);
                        });
                    }
                    if succeeded(result) {
                        crate::rr::eval_succeeded();
                        rr = true;
                        taken = Some((f, result, reset));
                    } else {
                        crate::rr::eval_failed(result);
                        list.hold(Box::new(f));
                    }
                } else {
                    crate::rr::creation_failed();
                }
            }
            if let Some(mask) = &reactive {
                mask.restore(list);
            }
        } else {
            release_idle(&ctx.rr_feature);
        }
        let (feature, result, reset) = match taken {
            Some(taken) => {
                if crate::cardmem::over_target()
                    && frees_idle_feature()
                    && crate::host::long_ago(SR_USED.load(Relaxed), 60_000, 120)
                {
                    release_idle(&ctx.feature);
                }
                taken
            }
            None => {
                let (feature, made_here) =
                    ensure_feature(ngx, ctx, &ctx.feature, list, request, None, FeatureKind::SuperResolution);
                let Some(feature) = feature else {
                    if made_here || foreign_state {
                        state.after_foreign(list);
                        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
                    }
                    return;
                };
                crate::host::note_used(&SR_USED);
                crate::cardzones::own(list, "layer: upscaler (DLSS)");
                let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
                crate::cardzones::own(list, CARD_UPSCALING);
                let reactive_on = sr_reactive();
                let reactive = if reactive_on { ReactiveMask::from_title(list, desc, render) } else { None };
                if reactive_on {
                    static SAID: AtomicU32 = AtomicU32::new(0);
                    let bit = if reactive.is_some() { 2 } else { 1 };
                    if SAID.fetch_or(bit, Relaxed) & bit == 0 {
                        tracing::info!(present = reactive.is_some(), "DLSS: title reactive mask");
                    }
                }
                let (result, reset) = {
                    let held = lock();
                    if feature.history.skipped(dispatch) && !reset {
                        static SAID: AtomicU64 = AtomicU64::new(0);
                        if SAID.fetch_add(1, Relaxed) < 3 {
                            tracing::info!(
                                dispatch,
                                "DLSS: history restarted, the upscaler did not get the dispatch before this one (said 3 times at most)"
                            );
                        }
                    }
                    let reset = feature.history.needs_reset(dispatch, reset || crate::rr::switching(false));
                    set_eval_common(
                        &held, &map, eval_color, eval_out, depth, eval_vectors, exposure, jitter, scale, reset, render, pre_exposure,
                        frame_ms,
                    );
                    if reactive_on {
                        let mask = reactive.as_ref().map(|m| m.texture.as_raw());
                        map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", sr_bias_mask(true, mask));
                    }
                    let result = if crate::ablate::left_out(crate::flip::NO_UPSCALE) {
                        1
                    } else {
                        unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
                    };
                    feature.history.evaluated(dispatch, result);
                    (result, reset)
                };
                if let Some(mask) = reactive {
                    mask.restore(list);
                }
                (feature, result, reset)
            }
        };
        state.after_foreign(list);
        list.hold(Box::new(feature));
        if succeeded(result) {
            crate::rr::took(rr);
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(reset), Relaxed);
            code = FFX_OK;
            let depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0;
            if unsharpened.is_none() && crate::nr::on() {
                crate::nr::record(
                    list,
                    state,
                    ngx,
                    &crate::nr::Frame {
                        output: out,
                        depth,
                        vectors,
                        render,
                        upscale,
                        vectors_scale: sanitize_mv_scale(scale),
                        jitter: sanitize_jitter(jitter),
                        reset,
                        depth_inverted,
                    },
                );
            }
            crate::sharpen::record(list, state, out, ctx.flags & FFX_HDR != 0, unsharpened);
            if crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    depth_state: read(
                        desc,
                        0x48 + std::mem::offset_of!(crate::ffx::Resource, state),
                    ),
                    vectors_state: read(
                        desc,
                        0x78 + std::mem::offset_of!(crate::ffx::Resource, state),
                    ),
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes: [read(desc, 0x19C), read(desc, 0x1A0)],
                    fov: read(desc, 0x1A4),
                    depth_inverted: ctx.flags & FFX_DEPTH_INVERTED != 0,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            ) {
                state.after_foreign(list);
            }
        } else {
            once_failed("evaluating", result);
        }
        crate::cardzones::own(list, crate::cardzones::AFTER_UPSCALER);
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    code
}

fn sanitize_jitter(jitter: [f32; 2]) -> [f32; 2] {
    jitter.map(|v| if v.is_finite() { v } else { 0.0 })
}

fn sanitize_mv_scale(scale: [f32; 2]) -> [f32; 2] {
    scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

fn sanitize_scalars(pre_exposure: f32, frame_ms: f32) -> (f32, f32) {
    let pre = if pre_exposure.is_finite() && pre_exposure > 0.0 {
        pre_exposure
    } else {
        1.0
    };
    let delta = if frame_ms.is_finite() && frame_ms >= 0.0 {
        frame_ms
    } else {
        16.667
    };
    (pre, delta)
}

#[cfg(test)]
mod tests {
    use super::{
        Context, DEFAULT, DITTO, DLSS, FSR, FeatureKind, FeatureRequest, GRID, History, MAX_TILES, OWN, PRESETS_BY_MODE,
        PRESET_E, PRESET_K, REFUSED, Refusals, XESS, answering, dispatch_upscale, dlss_ready, guide_bindings,
        lit_scale, parse_negate_jitter, parse_preset, perf_quality, presets_for, refuse, render_size_for,
        request_fits, resolve_preset, sanitize_jitter, sanitize_mv_scale, sanitize_scalars, sized, sr_bias_mask,
        view_to_clip, sorted_planes,
    };
    use std::ffi::c_void;

    fn guide(address: usize) -> *mut c_void {
        address as *mut c_void
    }

    #[test]
    fn a_guide_a_frame_lacks_is_bound_as_null_not_the_last_frames_texture() {
        let (albedo, specular, normals) = (guide(0x1000), guide(0x2000), guide(0x3000));
        let (roughness, hit, reactive, specular_mv) = (guide(0x4000), guide(0x5000), guide(0x6000), guide(0x7000));
        let full = guide_bindings(albedo, specular, normals, Some(roughness), Some(hit), Some(reactive), Some(specular_mv));
        assert!(full.iter().all(|(_, value)| !value.is_null()), "a present guide was bound as null");
        let partial = guide_bindings(albedo, specular, normals, None, None, None, None);
        for (name, value) in partial {
            let name = name.to_str().expect("a guide name is ASCII");
            let optional = matches!(
                name,
                "GBuffer.Roughness"
                    | "DLSSD.SpecularHitDistance"
                    | "DLSS.Input.Bias.Current.Color.Mask"
                    | "GBuffer.SpecularMvec"
            );
            if optional {
                assert!(value.is_null(), "{name} kept the previous frame's guide");
            } else {
                assert!(!value.is_null(), "{name} lost a guide the frame had");
            }
        }
    }

    #[test]
    fn a_super_resolution_bias_mask_is_null_unless_asked_for_and_present() {
        let mask = guide(0x9000);
        assert!(sr_bias_mask(false, Some(mask)).is_null());
        assert!(sr_bias_mask(false, None).is_null());
        assert_eq!(sr_bias_mask(true, Some(mask)), mask);
        assert!(sr_bias_mask(true, None).is_null());
    }

    #[test]
    fn the_guides_are_bound_under_the_names_ngx_reads() {
        let bindings = guide_bindings(
            guide(0x1000),
            guide(0x2000),
            guide(0x3000),
            Some(guide(0x4000)),
            Some(guide(0x5000)),
            Some(guide(0x6000)),
            Some(guide(0x7000)),
        );
        let names: Vec<&str> = bindings.iter().map(|(name, _)| name.to_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "DLSS.Input.DiffuseAlbedo",
                "DLSS.Input.SpecularAlbedo",
                "GBuffer.Normals",
                "GBuffer.Roughness",
                "DLSSD.SpecularHitDistance",
                "DLSS.Input.Bias.Current.Color.Mask",
                "GBuffer.SpecularMvec",
            ]
        );
    }

    fn request() -> FeatureRequest {
        FeatureRequest { render: [1920, 1080], output: [2560, 1440], auto_exposure: false }
    }

    #[test]
    fn a_failed_ray_reconstruction_leaves_super_resolution_to_be_made() {
        let request = request();
        let mut refused = Refusals::default();
        assert!(!refused.blocks(FeatureKind::RayReconstruction, request));
        refused.set(FeatureKind::RayReconstruction, Some(request));
        assert!(!refused.blocks(FeatureKind::SuperResolution, request));
        assert!(refused.blocks(FeatureKind::RayReconstruction, request));
    }

    #[test]
    fn a_failed_super_resolution_leaves_ray_reconstruction_to_be_made() {
        let request = request();
        let mut refused = Refusals::default();
        refused.set(FeatureKind::SuperResolution, Some(request));
        assert!(!refused.blocks(FeatureKind::RayReconstruction, request));
        assert!(refused.blocks(FeatureKind::SuperResolution, request));
    }

    fn context_with_rr_refusal(refused: Option<FeatureRequest>) -> Context {
        let mut refusals = Refusals::default();
        if let Some(request) = refused {
            refusals.set(FeatureKind::RayReconstruction, Some(request));
        }
        Context {
            flags: 0,
            max_render: [0; 2],
            max_upscale: [0; 2],
            feature: std::sync::Mutex::new(None),
            rr_feature: std::sync::Mutex::new(None),
            dispatches: std::sync::atomic::AtomicU64::new(0),
            refused: std::sync::Mutex::new(refusals),
            fsr: None,
            xess: None,
        }
    }

    #[test]
    fn a_refused_ray_reconstruction_request_skips_the_guides_but_a_new_one_retries() {
        let refused = context_with_rr_refusal(Some(request()));
        assert!(refused.rr_refused(request()), "same sizes: no guide conversion");
        let larger = FeatureRequest { output: [3840, 2160], ..request() };
        assert!(!refused.rr_refused(larger), "another output size tries again");
        let exposed = FeatureRequest { auto_exposure: true, ..request() };
        assert!(!refused.rr_refused(exposed), "another exposure request tries again");
        assert!(!context_with_rr_refusal(None).rr_refused(request()));
    }

    #[test]
    fn raw_reflections_try_a_refused_ray_reconstruction_again_now_and_then() {
        let refused = context_with_rr_refusal(Some(request()));
        assert!((0..super::RAW_RETRY * 2).all(|_| refused.rr_refused_in(request(), false)), "final without them");
        assert!((1..super::RAW_RETRY).all(|_| refused.rr_refused_in(request(), true)));
        assert!(!refused.rr_refused_in(request(), true), "tried once more");
        refused.refused.lock().unwrap().set(FeatureKind::RayReconstruction, Some(request()));
        assert!(refused.rr_refused_in(request(), true), "and refused again");
    }

    #[test]
    fn a_refusal_is_forgotten_when_the_sizes_change() {
        let mut refused = Refusals::default();
        refused.set(FeatureKind::RayReconstruction, Some(request()));
        let larger = FeatureRequest { output: [3840, 2160], ..request() };
        assert!(!refused.blocks(FeatureKind::RayReconstruction, larger));
        let exposed = FeatureRequest { auto_exposure: true, ..request() };
        assert!(!refused.blocks(FeatureKind::RayReconstruction, exposed));
    }

    #[test]
    fn a_refusal_kept_per_auto_exposure_does_not_alternate_on_every_frame() {
        let plain = request();
        let exposed = FeatureRequest { auto_exposure: true, ..plain };
        let mut single = Refusals::new(false);
        single.set(FeatureKind::SuperResolution, Some(plain));
        assert!(single.blocks(FeatureKind::SuperResolution, plain));
        assert!(!single.blocks(FeatureKind::SuperResolution, exposed));
        single.set(FeatureKind::SuperResolution, Some(exposed));
        assert!(!single.blocks(FeatureKind::SuperResolution, plain));
        assert!(single.blocks(FeatureKind::SuperResolution, exposed));
        let mut kept = Refusals::new(true);
        kept.set(FeatureKind::SuperResolution, Some(plain));
        assert!(kept.blocks(FeatureKind::SuperResolution, plain));
        assert!(!kept.blocks(FeatureKind::SuperResolution, exposed));
        kept.set(FeatureKind::SuperResolution, Some(exposed));
        assert!(kept.blocks(FeatureKind::SuperResolution, plain));
        assert!(kept.blocks(FeatureKind::SuperResolution, exposed));
        assert!(!kept.blocks(FeatureKind::RayReconstruction, plain));
        kept.set(FeatureKind::SuperResolution, None);
        assert!(!kept.blocks(FeatureKind::SuperResolution, plain));
        assert!(!kept.blocks(FeatureKind::SuperResolution, exposed));
        let larger = FeatureRequest { output: [3840, 2160], ..plain };
        kept.set(FeatureKind::RayReconstruction, Some(plain));
        assert!(!kept.blocks(FeatureKind::RayReconstruction, larger));
    }

    #[test]
    fn ray_reconstruction_reuses_a_feature_only_at_its_own_size_when_asked() {
        let made = [1920, 1088];
        let smaller = [1280, 720];
        let larger = [2560, 1440];
        for kind in [FeatureKind::SuperResolution, FeatureKind::RayReconstruction] {
            assert!(request_fits(kind, made, smaller, false));
            assert!(request_fits(kind, made, made, false));
            assert!(!request_fits(kind, made, larger, false));
        }
        assert!(request_fits(FeatureKind::SuperResolution, made, smaller, true));
        assert!(request_fits(FeatureKind::RayReconstruction, made, made, true));
        assert!(!request_fits(FeatureKind::RayReconstruction, made, smaller, true));
        assert!(!request_fits(FeatureKind::RayReconstruction, made, larger, true));
    }

    #[test]
    fn view_to_clip_refuses_unusable_cameras_and_maps_the_planes() {
        assert!(view_to_clip([0.0, 100.0], 0.5, 1.0, false).is_none());
        assert!(view_to_clip([10.0, 1.0], 0.5, 1.0, false).is_none());
        assert!(view_to_clip([0.1, 100.0], f32::NAN, 1.0, false).is_none());
        let m = view_to_clip([1.0, 100.0], std::f32::consts::FRAC_PI_2, 2.0, true).expect("a sound camera");
        let depth = |z: f32| (z * m[2][2] + m[3][2]) / (z * m[2][3]);
        assert!((depth(-1.0) - 1.0).abs() < 1e-5 && depth(-100.0).abs() < 1e-5);
        assert!((m[1][1] - 1.0).abs() < 1e-5 && (m[0][0] - 0.5).abs() < 1e-5);
        assert!(view_to_clip([10000.0, 0.15], 0.66, 2.37, true).is_none());
        assert_eq!(sorted_planes([10000.0, 0.15]), [0.15, 10000.0]);
        assert_eq!(sorted_planes([0.15, 10000.0]), [0.15, 10000.0]);
        assert!(view_to_clip(sorted_planes([10000.0, 0.15]), 0.66, 2.37, true).is_some());
    }

    #[test]
    fn a_still_camera_keeps_its_clip_matrix_for_a_few_frames() {
        let (cam, other) = ([[1.0; 4]; 4], [[2.0; 4]; 4]);
        let good = view_to_clip([1.0, 100.0], 0.5, 1.0, true);
        assert!(good.is_some());
        let mut last = None;
        assert_eq!(super::held_clip(&mut last, cam, None), None);
        assert_eq!(super::held_clip(&mut last, cam, good), good);
        assert_eq!(super::held_clip(&mut last, other, None), None);
        for _ in 0..super::CLIP_HOLD_FRAMES {
            assert_eq!(super::held_clip(&mut last, cam, None), good);
        }
        assert_eq!(super::held_clip(&mut last, cam, None), None);
        assert_eq!(super::held_clip(&mut last, cam, good), good);
    }

    const NGX_SUCCESS: u32 = 1;
    const NGX_FAIL: u32 = 0xBAD0_0000;

    fn rendered(width: i32, height: i32, scale: f64, upscaler: u32) -> (i32, i32) {
        sized(width, height, lit_scale(width, height, scale), upscaler)
    }

    #[test]
    fn a_render_size_stays_within_the_tiles_the_lighting_lists() {
        for upscaler in [DLSS, FSR] {
            assert_eq!(rendered(5120, 1440, 1.0, upscaler), (4096, 1152));
            assert_eq!(rendered(5120, 2880, 1.0, upscaler), (4096, 2304));
            assert_eq!(rendered(7680, 2160, 2.0 / 3.0, upscaler), (4096, 1152));
            for (width, height) in [(5120, 1440), (5120, 2160), (5120, 2880), (7680, 2160), (7680, 4320), (2160, 5120)] {
                for scale in [1.0, 0.95, 0.81, 0.8, 0.77, 0.58, 1.0 / 3.0] {
                    let (w, h) = rendered(width, height, scale, upscaler);
                    let tile = [(w - 1) / GRID, (h - 1) / GRID];
                    assert!(tile.iter().all(|&t| t < MAX_TILES), "{width}x{height} at {scale}: {w}x{h}");
                    let listed = tile[1] << 8 | tile[0];
                    assert_eq!([listed & 0xff, listed >> 8], tile);
                }
            }
        }
    }

    #[test]
    fn ultra_quality_asks_max_quality_not_ngxs_ultra_quality() {
        assert_eq!(perf_quality(1.0), 5);
        assert_eq!(perf_quality(0.77), 2);
        assert_eq!(perf_quality(1472.0 / 1920.0), 2);
        assert_eq!(perf_quality(2656.0 / 3440.0), 2);
        assert_eq!(perf_quality(0.6651), 2);
        assert_eq!(perf_quality(0.5833), 1);
        assert_eq!(perf_quality(0.5023), 0);
        assert_eq!(perf_quality(0.3349), 3);
        assert_eq!(perf_quality(0.0), 3);
        assert_eq!(perf_quality(f32::NAN), 3);
    }

    #[test]
    fn a_dispatch_without_an_upscale_size_uses_the_context_maximum() {
        assert_eq!(dispatch_upscale([0, 0], [3440, 1440]), [3440, 1440]);
        assert_eq!(dispatch_upscale([2560, 0], [3440, 1440]), [3440, 1440]);
        assert_eq!(dispatch_upscale([0, 1440], [3440, 1440]), [3440, 1440]);
        assert_eq!(dispatch_upscale([2288, 960], [3440, 1440]), [2288, 960]);
    }

    #[test]
    fn a_mode_preview_uses_the_upscalers_render_size() {
        assert_eq!(render_size_for(1920, 1080, 0.5, DLSS), (960, 544));
        assert_eq!(render_size_for(1920, 1080, f64::from(0.77f32), DLSS), (1472, 832));
        assert_eq!(render_size_for(1920, 1080, 2.0 / 3.0, DLSS), (1280, 720));
        assert_eq!(render_size_for(1920, 1080, 1.0, DLSS), (1920, 1080));
        assert_eq!(render_size_for(1920, 1080, 1.0, FSR), (1920, 1072));
        assert_eq!(render_size_for(5120, 1440, 1.0, DLSS), (4096, 1152));
        assert_eq!(render_size_for(3840, 2160, 1.0, DLSS), (3840, 2160));
    }

    #[test]
    fn a_render_size_the_lighting_reaches_is_the_one_asked_for() {
        assert_eq!(rendered(5120, 1440, f64::from(0.77f32), DLSS), (3936, 1104));
        assert_eq!(rendered(5120, 1440, f64::from(2.0f32 / 3.0), DLSS), (3408, 960));
        assert_eq!(rendered(5120, 1440, f64::from(0.58f32), DLSS), (2976, 832));
        assert_eq!(rendered(5120, 1440, 0.5, DLSS), (2560, 720));
        for (width, height) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
            for scale in [1.0, 0.77, 0.5] {
                assert_eq!(lit_scale(width, height, scale), scale);
            }
        }
        assert_eq!(rendered(3840, 2160, 1.0, DLSS), (3840, 2160));
        assert_eq!(rendered(3440, 1440, f64::from(2.0f32 / 3.0), DLSS), (2288, 960));
        assert_eq!(rendered(3440, 1440, 1.0, DLSS), (3440, 1440));
        assert_eq!(rendered(3440, 1440, 1.0, FSR), (3440, 1440));
    }

    #[test]
    fn native_dlss_keeps_output_dimensions_without_changing_the_upscale_grid() {
        assert_eq!(rendered(1920, 1080, 1.0, DLSS), (1920, 1080));
        assert_eq!(rendered(1920, 1080, 0.77, DLSS), (1472, 832));
        assert_eq!(rendered(1920, 1080, 0.667, DLSS), (1280, 720));
        assert_eq!(rendered(1920, 1080, 1.0, FSR), (1920, 1072));
    }

    #[test]
    fn a_refused_dlss_hands_the_picture_on() {
        let with = |refused: bool| {
            move |u| match u {
                DLSS => dlss_ready(true, refused),
                FSR => true,
                _ => false,
            }
        };
        assert_eq!(answering(DEFAULT, with(false)), DLSS);
        assert_eq!(answering(DEFAULT, with(true)), FSR);
        assert_eq!(answering(DLSS, with(false)), DLSS);
        assert_eq!(answering(DLSS, with(true)), OWN);
        assert_eq!(answering(FSR, with(true)), FSR);
        assert_eq!(answering(OWN, with(true)), OWN);
        let none = |u| u == DLSS && dlss_ready(true, true);
        assert_eq!(answering(DEFAULT, none), OWN);
        assert_eq!(answering(DITTO, none), OWN);
        assert!(!dlss_ready(false, false));
        let xess_only = |u| u == XESS;
        assert_eq!(answering(XESS, xess_only), XESS);
        assert_eq!(answering(DEFAULT, xess_only), OWN);
        assert_eq!(answering(XESS, |_| false), OWN);
    }

    #[test]
    fn the_first_refusal_is_the_reason() {
        refuse("creating the feature", 0xBAD0_0002);
        refuse("allocating a parameter map", 0xBAD0_000D);
        let why = REFUSED.get().expect("a refusal is kept");
        assert!(why.contains("creating the feature"), "{why}");
        assert!(why.contains("0xbad00002 (PlatformError"), "{why}");
        assert!(!why.contains("parameter map"), "{why}");
    }

    #[test]
    fn an_architecture_preset_is_k_on_turing_ampere_only() {
        use crate::mfg::Arch;
        assert_eq!(presets_for(None, Arch::AmpereTuring, true), [PRESET_K; 6]);
        assert_eq!(presets_for(None, Arch::Ada, true), PRESETS_BY_MODE);
        assert_eq!(presets_for(None, Arch::Blackwell, true), PRESETS_BY_MODE);
        assert_eq!(presets_for(None, Arch::Other, true), PRESETS_BY_MODE);
        assert_eq!(presets_for(None, Arch::AmpereTuring, false), PRESETS_BY_MODE);
        assert_eq!(presets_for(Some(10), Arch::AmpereTuring, true), [10; 6]);
        assert_eq!(presets_for(Some(0), Arch::AmpereTuring, true), [0; 6]);
        assert_eq!(PRESETS_BY_MODE, [11, 11, 11, 13, 12, 11]);
    }

    #[test]
    fn negate_jitter_flag_trims_environment_whitespace() {
        assert!(parse_negate_jitter(Some("negate")));
        assert!(parse_negate_jitter(Some(" negate \r\n")));
        assert!(!parse_negate_jitter(None));
        assert!(!parse_negate_jitter(Some("")));
        assert!(!parse_negate_jitter(Some("on")));
        assert!(!parse_negate_jitter(Some("negated")));
    }

    #[test]
    fn negate_jitter_word_ignores_case() {
        assert!(parse_negate_jitter(Some("NEGATE")));
        assert!(parse_negate_jitter(Some(" Negate\r")));
    }

    #[test]
    fn a_missed_dispatch_resets_history_once() {
        let history = History::default();
        assert!(history.needs_reset(1, false));
        history.evaluated(1, NGX_SUCCESS);
        assert!(!history.needs_reset(2, false));
        assert!(history.needs_reset(3, false));
        history.evaluated(3, NGX_SUCCESS);
        assert!(!history.needs_reset(4, false));
    }

    #[test]
    fn a_failed_camera_cut_is_retried_on_the_next_evaluation() {
        let history = History::default();
        history.evaluated(1, NGX_SUCCESS);
        assert!(history.needs_reset(2, true));
        history.evaluated(2, NGX_FAIL);
        assert!(history.needs_reset(3, false));
        history.evaluated(3, NGX_FAIL);
        assert!(history.needs_reset(4, false));
        history.evaluated(4, NGX_SUCCESS);
        assert!(!history.needs_reset(5, false));
        assert!(History::default().needs_reset(5, false));
    }

    #[test]
    fn only_a_history_a_dispatch_does_not_follow_counts_as_skipped() {
        let history = History::default();
        assert!(!history.skipped(1));
        history.evaluated(1, NGX_SUCCESS);
        assert!(!history.skipped(2));
        assert!(history.skipped(3));
        history.evaluated(3, NGX_FAIL);
        assert!(!history.skipped(4));
    }

    #[test]
    fn sanitizes_nonfinite_and_out_of_range_dlss_scalars() {
        assert_eq!(sanitize_jitter([0.25, -0.5]), [0.25, -0.5]);
        assert_eq!(sanitize_jitter([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
        assert_eq!(sanitize_jitter([f32::NEG_INFINITY, 0.125]), [0.0, 0.125]);

        assert_eq!(sanitize_mv_scale([1.0, 2.0]), [1.0, 2.0]);
        assert_eq!(sanitize_mv_scale([-1.0, -0.5]), [-1.0, -0.5]);
        assert_eq!(sanitize_mv_scale([0.0, -0.0]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([f32::NAN, f32::INFINITY]), [1.0, 1.0]);
        assert_eq!(sanitize_mv_scale([f32::NEG_INFINITY, -0.25]), [1.0, -0.25]);

        assert_eq!(sanitize_scalars(2.5, 8.3), (2.5, 8.3));
        assert_eq!(sanitize_scalars(1.0, 0.0), (1.0, 0.0));
        assert_eq!(sanitize_scalars(0.0, -1.0), (1.0, 16.667));
        assert_eq!(sanitize_scalars(-0.5, f32::NAN), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::NAN, f32::INFINITY), (1.0, 16.667));
        assert_eq!(sanitize_scalars(f32::INFINITY, f32::NEG_INFINITY), (1.0, 16.667));
    }

    #[test]
    fn the_dlss_preset_is_a_letter_or_a_number_ngx_knows_else_refused() {
        for value in [None, Some(""), Some("  "), Some("\t")] {
            assert_eq!(parse_preset(value), Ok(None), "{value:?}");
        }
        assert_eq!(parse_preset(Some("L")), Ok(Some(12)));
        assert_eq!(parse_preset(Some(" k ")), Ok(Some(11)));
        assert_eq!(parse_preset(Some("13")), Ok(Some(13)));
        assert_eq!(parse_preset(Some("0")), Ok(Some(0)));
        assert_eq!(parse_preset(Some("15")), Ok(Some(15)));
        assert_eq!(parse_preset(Some("Z")), Err("Z"));
        assert_eq!(parse_preset(Some(" z ")), Err("z"));
        assert_eq!(parse_preset(Some("KL")), Err("KL"));
        assert_eq!(parse_preset(Some("16")), Err("16"));
        assert_eq!(parse_preset(Some("99")), Err("99"));
        assert_eq!(parse_preset(Some("-1")), Err("-1"));
        assert_eq!(parse_preset(Some("1.5")), Err("1.5"));
        for value in [None, Some(""), Some("  ")] {
            assert_eq!(resolve_preset(value, false), None, "{value:?}");
            assert_eq!(resolve_preset(value, true), Some(PRESET_E), "{value:?}");
        }
        assert_eq!(resolve_preset(Some(" k "), true), Some(11));
        assert_eq!(resolve_preset(Some("M"), false), Some(13));
        assert_eq!(resolve_preset(Some("Z"), true), Some(PRESET_E));
        assert_eq!(resolve_preset(Some("Z"), false), None);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if NGX.get().is_none()
        && !crate::fsr::ready(crate::ffx::Library::Amd)
        && !crate::fsr::ready(crate::ffx::Library::Ditto)
        && !crate::xess::loaded()
    {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s: Vec<u32> = SIZES.iter().map(|v| v.load(Relaxed)).collect();
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    let xess = crate::xess::report(frames);
    tracing::debug!(
        "  upscaler (LEILA_UPSCALER) per frame: DLSS {:.2} evaluated, {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {fsr}; {xess}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} mode picks answered \
         with FidelityFX",
        per(&EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        FORCED.load(Relaxed),
    );
}

#[cfg(test)]
mod raw_camera_tests {
    #[test]
    fn a_camera_turned_to_run_forward_puts_every_point_where_it_was() {
        let (s, c) = 0.7f32.sin_cos();
        let to_view = [[c, 0.0, s, 0.0], [0.0, 1.0, 0.0, 0.0], [-s, 0.0, c, 0.0], [3.0, -2.0, -40.0, 1.0]];
        let to_clip = super::view_to_clip([0.1, 5000.0], 1.0, 16.0 / 9.0, true).unwrap();
        let product = |[a, b]: [[[f32; 4]; 4]; 2]| -> [[f32; 4]; 4] {
            std::array::from_fn(|r| std::array::from_fn(|k| (0..4).map(|i| a[r][i] * b[i][k]).sum()))
        };
        let turned = super::forward_z([to_view, to_clip]);
        assert_eq!(product(turned), product([to_view, to_clip]));
        assert_eq!((to_clip[2][3], turned[1][2][3]), (-1.0, 1.0));
        assert_eq!(turned[0][3][2], 40.0, "what is ahead has a positive depth");
    }
}

#[cfg(test)]
mod exposure_match_tests {
    use super::feature_exposure_fits;

    #[test]
    fn exposure_match_reuses_only_an_equal_mode() {
        for (feature, request) in [(false, false), (true, true), (false, true), (true, false)] {
            assert_eq!(feature_exposure_fits(feature, request, false), feature || !request);
            assert_eq!(feature_exposure_fits(feature, request, true), feature == request);
        }
        assert!(feature_exposure_fits(true, false, false), "old rule reuses auto-exposure for a non-auto request");
        assert!(!feature_exposure_fits(true, false, true), "switch makes the feature be made again");
    }
}

#[cfg(test)]
mod reuse_tests {
    use super::{Feature, FeatureRequest, History, spare_serves};

    fn feature(render: [u32; 2], output: [u32; 2], auto_exposure: bool, flags: u32, preset: Option<u32>, packed: Option<bool>) -> Feature {
        Feature {
            handle: 0,
            params: 0,
            history: History::default(),
            render,
            output,
            auto_exposure,
            ctx_flags: flags,
            preset,
            packed,
        }
    }

    fn request(render: [u32; 2], output: [u32; 2], auto_exposure: bool) -> FeatureRequest {
        FeatureRequest { render, output, auto_exposure }
    }

    #[test]
    fn a_spare_serves_only_a_request_made_the_same_way() {
        let f = feature([1920, 1080], [3840, 2160], true, 0x21, Some(11), None);
        let smaller = request([1280, 720], [3840, 2160], false);
        assert!(spare_serves(&f, &smaller, 0x21, Some(11), None, false, false));
        assert!(!spare_serves(&f, &request([1920, 1080], [2560, 1440], false), 0x21, Some(11), None, false, false), "other output");
        assert!(!spare_serves(&f, &request([2560, 1440], [3840, 2160], false), 0x21, Some(11), None, false, false), "larger render");
        assert!(!spare_serves(&f, &smaller, 0x20, Some(11), None, false, false), "other flags");
        assert!(!spare_serves(&f, &smaller, 0x21, Some(12), None, false, false), "other preset");
        assert!(!spare_serves(&f, &smaller, 0x21, Some(11), Some(true), false, false), "other kind or roughness");
        let rr = feature([1920, 1080], [3840, 2160], false, 0x21, Some(11), Some(true));
        assert!(spare_serves(&rr, &request([1920, 1080], [3840, 2160], false), 0x21, Some(11), Some(true), true, false));
        assert!(!spare_serves(&rr, &request([1280, 720], [3840, 2160], false), 0x21, Some(11), Some(true), true, false));
    }

    #[test]
    fn auto_exposure_runs_one_way() {
        let no = feature([1920, 1080], [3840, 2160], false, 0, None, None);
        let yes = feature([1920, 1080], [3840, 2160], true, 0, None, None);
        assert!(!spare_serves(&no, &request([1920, 1080], [3840, 2160], true), 0, None, None, false, false));
        assert!(spare_serves(&no, &request([1920, 1080], [3840, 2160], false), 0, None, None, false, false));
        assert!(spare_serves(&yes, &request([1920, 1080], [3840, 2160], false), 0, None, None, false, false));
        assert!(spare_serves(&yes, &request([1920, 1080], [3840, 2160], true), 0, None, None, false, false));
        assert!(!spare_serves(&no, &request([1920, 1080], [3840, 2160], true), 0, None, None, false, true));
        assert!(!spare_serves(&yes, &request([1920, 1080], [3840, 2160], false), 0, None, None, false, true));
        assert!(spare_serves(&yes, &request([1920, 1080], [3840, 2160], true), 0, None, None, false, true));
    }
}
