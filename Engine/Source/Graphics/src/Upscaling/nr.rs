use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::barriers::{ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS};
use crate::dlss::{Map, Ngx, Params, result_text, succeeded};
use crate::host::HostList;

const FIRST: [u32; 6] = [0; 6];

const FEATURE_TRIES: [u32; 5] = [18, 14, 15, 16, 17];

#[derive(Debug, Clone, Copy, PartialEq)]
struct Settings {
    intensity: f32,
    structure: f32,
    tone: f32,
    skin: f32,
    model: i32,
    preset: u32,
    auto_mask: bool,
    feature: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            intensity: 0.09,
            structure: 0.26,
            tone: 0.16,
            skin: 0.18,
            model: 2,
            preset: 2,
            auto_mask: true,
            feature: None,
        }
    }
}

impl Settings {
    fn parse(get: impl Fn(&str) -> Option<String>) -> Settings {
        let default = Settings::default();
        Settings {
            intensity: unit(get("LEILA_DLSS_NR_INTENSITY").as_deref(), default.intensity),
            structure: unit(get("LEILA_DLSS_NR_STRUCTURE").as_deref(), default.structure),
            tone: unit(get("LEILA_DLSS_NR_TONE").as_deref(), default.tone),
            skin: unit(get("LEILA_DLSS_NR_SKIN").as_deref(), default.skin),
            model: model_of(get("LEILA_DLSS_NR_MODEL").as_deref()),
            preset: preset_of(get("LEILA_DLSS_NR_PRESET").as_deref()),
            auto_mask: automask_of(get("LEILA_DLSS_NR_AUTOMASK").as_deref()),
            feature: get("LEILA_DLSS_NR_FEATURE")
                .as_deref()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&f| f > 0),
        }
    }
}

fn switch_on(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn unit(value: Option<&str>, default: f32) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .map_or(default, |v| v.clamp(0.0, 1.0))
}

fn model_of(value: Option<&str>) -> i32 {
    let Some(v) = value else { return 2 };
    let v = v.trim();
    match v.to_ascii_lowercase().as_str() {
        "a" => 0,
        "b" => 1,
        "c" => 2,
        _ => v.parse::<i32>().map_or(2, |n| n.clamp(0, 2)),
    }
}

fn preset_of(value: Option<&str>) -> u32 {
    match value.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "a" | "1" => 1,
        _ => 2,
    }
}

fn automask_of(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn settings() -> &'static Settings {
    static S: OnceLock<Settings> = OnceLock::new();
    S.get_or_init(|| Settings::parse(|name| std::env::var(name).ok()))
}

static ASKED_ON: AtomicU8 = AtomicU8::new(0);

fn env_enabled() -> bool {
    static E: OnceLock<bool> = OnceLock::new();
    *E.get_or_init(|| switch_on(std::env::var("LEILA_DLSS_NR").ok().as_deref()))
}

fn enabled() -> bool {
    match ASKED_ON.load(Relaxed) {
        2 => true,
        1 => false,
        _ => env_enabled(),
    }
}

pub fn ask_enabled(on: Option<bool>) {
    ASKED_ON.store(match on {
        Some(true) => 2,
        Some(false) => 1,
        None => 0,
    }, Relaxed);
}

static LIVE: [AtomicU32; 6] = [const { AtomicU32::new(UNSET) }; 6];
const UNSET: u32 = u32::MAX;

pub fn ask(field: u8, value: Option<f64>) {
    let Some(slot) = LIVE.get(usize::from(field)) else { return };
    let v = value.map(|v| v as f32).filter(|v| v.is_finite());
    slot.store(v.map_or(UNSET, f32::to_bits), Relaxed);
}

fn live(field: usize, start: f32) -> f32 {
    match LIVE[field].load(Relaxed) {
        UNSET => start,
        bits => f32::from_bits(bits),
    }
}

pub(crate) fn on() -> bool {
    if !enabled() || GIVEN_UP.get().is_some() {
        return false;
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        let s = settings();
        tracing::info!(
            intensity = s.intensity,
            structure = s.structure,
            tone = s.tone,
            skin = s.skin,
            model = s.model,
            preset = if s.preset == 1 { "A" } else { "B" },
            auto_mask = s.auto_mask,
            "DLSS 5 neural rendering: on (LEILA_DLSS_NR); made at the first upscaled frame"
        );
    }
    true
}

static GIVEN_UP: OnceLock<String> = OnceLock::new();

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("DLSS 5 neural rendering: off for this run: {why}");
    }
}

static FEATURE: AtomicU32 = AtomicU32::new(0);
static RUNS: AtomicU64 = AtomicU64::new(0);

struct Feature {
    handle: usize,
    params: usize,
    output: [u32; 2],
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        unsafe {
            (ngx.release)(self.handle as *mut c_void);
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

static MADE: Mutex<Option<Arc<Feature>>> = Mutex::new(None);
static COPY: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

fn available(ngx: &Ngx) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if SAID.swap(true, Relaxed) {
        return;
    }
    let mut caps = std::ptr::null_mut();
    if !succeeded(unsafe { (ngx.capability)(&mut caps) }) || caps.is_null() {
        return;
    }
    let map = Map { params: caps, layout: ngx.layout };
    tracing::info!(
        available = ?map.get_i32(c"DLSSNR.Available"),
        needs_newer_driver = ?map.get_i32(c"DLSSNR.NeedsUpdatedDriver"),
        init_result = ?map.get_i32(c"DLSSNR.FeatureInitResult"),
        "DLSS 5 neural rendering: what NGX's core says of it"
    );
    unsafe { (ngx.destroy)(caps) };
}

fn make(ngx: &Ngx, s: &Settings, list: *mut c_void, output: [u32; 2]) -> Option<Feature> {
    available(ngx);
    let found = FEATURE.load(Relaxed);
    let tries: Vec<u32> = match (found, s.feature) {
        (0, Some(f)) => vec![f],
        (0, None) => FEATURE_TRIES.to_vec(),
        (f, _) => vec![f],
    };
    let mut last = 0;
    for feature in tries {
        let mut params = std::ptr::null_mut();
        let result = unsafe { (ngx.allocate)(&mut params) };
        if !succeeded(result) || params.is_null() {
            give_up(format!("no parameter map ({})", result_text(result)));
            return None;
        }
        let map = Map { params, layout: ngx.layout };
        map.set_u32(c"CreationNodeMask", 1);
        map.set_u32(c"VisibilityNodeMask", 1);
        map.set_u32(c"Width", output[0]);
        map.set_u32(c"Height", output[1]);
        map.set_u32(c"DLSSNR.Width", output[0]);
        map.set_u32(c"DLSSNR.Height", output[1]);
        map.set_i32(c"DLSSNR.Hint.Render.Preset", s.preset as i32);
        map.set_i32(c"FreeMemOnReleaseFeature", 1);
        let mut handle = std::ptr::null_mut();
        let result = unsafe { (ngx.create)(list, feature as i32, params, &mut handle) };
        if succeeded(result) && !handle.is_null() {
            if FEATURE.swap(feature, Relaxed) != feature {
                tracing::info!(feature, output = format_args!("{}x{}", output[0], output[1]), "DLSS 5 neural rendering: made");
            }
            return Some(Feature { handle: handle as usize, params: params as usize, output });
        }
        last = result;
        unsafe { (ngx.destroy)(params) };
    }
    let folder = crate::dlss::model_folder();
    give_up(format!(
        "NGX made no DLSS-NR feature (last result {}); nvngx_dlssnr.dll is looked for in the model folder \
         ({}) and the driver must know DLSS 5",
        result_text(last),
        folder.as_deref().unwrap_or("none: LEILA_DLSS_PATH unset")
    ));
    None
}

pub fn file_found() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf));
        let folders = [crate::dlss::model_folder().map(std::path::PathBuf::from), beside];
        folders.iter().flatten().any(|f| f.join("nvngx_dlssnr.dll").is_file())
    })
}

fn copy_for(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
    let mut slot = COPY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = slot.as_ref() {
        let d = unsafe { c.GetDesc() };
        if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format) {
            return Some(c.clone());
        }
    }
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
        give_up(format!("the upscaled output is no plain 2D texture ({desc:?})"));
        return None;
    }
    let made_desc = D3D12_RESOURCE_DESC {
        MipLevels: 1,
        Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..*desc
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    let result = unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &made_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    let made = match (result, made) {
        (Ok(()), Some(t)) => t,
        (result, _) => {
            give_up(format!("no copy of the picture ({}x{}: {result:?})", desc.Width, desc.Height));
            return None;
        }
    };
    crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
    crate::residency::set_resource(device, &made, crate::residency::Priority::Critical);
    *slot = Some(made.clone());
    Some(made)
}

pub(crate) struct Frame {
    pub output: *mut c_void,
    pub depth: *mut c_void,
    pub vectors: *mut c_void,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    pub jitter: [f32; 2],
    pub reset: bool,
    pub depth_inverted: bool,
}

pub(crate) fn record(list: &HostList, state: &mut crate::draw::State, ngx: &Ngx, frame: &Frame) {
    if !on() {
        return;
    }
    let s = settings();
    let Some(host) = crate::host::host() else { return };
    let Some(output) = (unsafe { ID3D12Resource::from_raw_borrowed(&frame.output) }) else { return };
    let desc = unsafe { output.GetDesc() };
    let Some(copy) = copy_for(&host.device, &desc) else { return };
    let raw = list.list.as_raw();
    let size = [desc.Width as u32, desc.Height];
    let feature = {
        let mut slot = MADE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = slot.as_ref().filter(|f| f.output == size) {
            f.clone()
        } else {
            let made = {
                let _held = crate::dlss::lock();
                make(ngx, s, raw, size)
            };
            state.after_foreign(list);
            let Some(made) = made else { return };
            let made = Arc::new(made);
            if let Some(old) = slot.replace(made.clone()) {
                list.hold(Box::new(old));
            }
            made
        }
    };
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let [output_there, output_back] = crate::barriers::around(output, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_COPY_SOURCE);
    let [copy_there, copy_back] = crate::barriers::around(&copy, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
    let [read_there, read_back] = crate::barriers::around(&copy, FIRST, LAYOUT_COMMON, ACCESS_SHADER_RESOURCE);
    crate::cardzones::own(list, "layer: DLSS 5 neural rendering");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "DLSS 5 neural rendering (ours): upscaled picture copied, the model evaluated".to_owned());
    let l = &list.list;
    unsafe {
        crate::barriers::record_textures(l, &[output_there, copy_there]);
        l.CopyTextureRegion(&location(&copy), 0, 0, 0, &location(output), None);
        crate::barriers::record_textures(l, &[output_back, copy_back, read_there]);
    }
    let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
    let result = {
        let _held = crate::dlss::lock();
        map.set_resource(c"DLSSNR.Color", copy.as_raw());
        map.set_resource(c"DLSSNR.Output", frame.output);
        map.set_resource(c"DLSSNR.MVec", frame.vectors);
        map.set_resource(c"DLSSNR.Depth", frame.depth);
        for (name, [x, y, w, h]) in [
            ("Color", [0, 0, size[0], size[1]]),
            ("Output", [0, 0, size[0], size[1]]),
            ("MVec", [0, 0, frame.render[0], frame.render[1]]),
            ("Depth", [0, 0, frame.render[0], frame.render[1]]),
        ] {
            let key = |part: &str| std::ffi::CString::new(format!("DLSSNR.{name}Subrect{part}")).unwrap_or_default();
            map.set_u32(&key("BaseX"), x);
            map.set_u32(&key("BaseY"), y);
            map.set_u32(&key("Width"), w);
            map.set_u32(&key("Height"), h);
        }
        let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
        map.set_f32(c"DLSSNR.MVecScaleX", scale(frame.vectors_scale[0]));
        map.set_f32(c"DLSSNR.MVecScaleY", scale(frame.vectors_scale[1]));
        map.set_f32(c"Jitter.Offset.X", frame.jitter[0]);
        map.set_f32(c"Jitter.Offset.Y", frame.jitter[1]);
        map.set_i32(c"DLSSNR.Reset", i32::from(frame.reset));
        map.set_i32(c"DLSSNR.DepthInverted", i32::from(frame.depth_inverted));
        map.set_i32(c"DLSSNR.Enabled", 1);
        let auto_mask = live(5, if s.auto_mask { 1.0 } else { 0.0 }) >= 0.5;
        map.set_f32(c"DLSSNR.Intensity", live(0, s.intensity).clamp(0.0, 1.0));
        map.set_f32(c"DLSSNR.LocalStructureStrength", live(1, s.structure).clamp(0.0, 1.0));
        map.set_f32(c"DLSSNR.LocalToneStrength", live(2, s.tone).clamp(0.0, 1.0));
        map.set_f32(c"DLSSNR.SkinStructureStrength", if auto_mask { live(3, s.skin).clamp(0.0, 1.0) } else { 0.0 });
        map.set_i32(c"DLSSNR.Style", (live(4, s.model as f32).round() as i32).clamp(0, 2));
        map.set_i32(c"DLSSNR.UseAutoMask", i32::from(auto_mask));
        unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
    };
    crate::barriers::record_textures(l, &[read_back]);
    list.keep(&copy);
    list.hold(Box::new(feature));
    state.after_foreign(list);
    if succeeded(result) {
        let n = RUNS.fetch_add(1, Relaxed);
        if n == 0 {
            tracing::info!(
                output = format_args!("{}x{}", size[0], size[1]),
                upscale = format_args!("{}x{}", frame.upscale[0], frame.upscale[1]),
                render = format_args!("{}x{}", frame.render[0], frame.render[1]),
                "DLSS 5 neural rendering: first frame evaluated"
            );
        }
    } else {
        give_up(format!("an evaluation failed ({})", result_text(result)));
    }
}

pub fn status() -> String {
    if !enabled() {
        return "Off (LEILA_DLSS_NR=1 turns DLSS 5 neural rendering on; the model nvngx_dlssnr.dll goes in \
                the DLSS model folder)."
            .to_owned();
    }
    match GIVEN_UP.get() {
        Some(why) => format!("DLSS 5 neural rendering is off: {why}."),
        None if RUNS.load(Relaxed) > 0 => "DLSS 5 neural rendering runs.".to_owned(),
        None => "DLSS 5 neural rendering waits for DLSS's first frame.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{FEATURE_TRIES, Settings, automask_of, model_of, preset_of, switch_on, unit};

    #[test]
    fn switch_words_are_case_insensitive_and_unknown_values_stay_off() {
        for on in ["1", "on", "ON", " true ", "Yes"] {
            assert!(switch_on(Some(on)), "{on:?}");
        }
        for off in ["", "0", "off", "false", "no", "2", "enabled"] {
            assert!(!switch_on(Some(off)), "{off:?}");
        }
        assert!(!switch_on(None));
    }

    #[test]
    fn strengths_clamp_and_reject_nonfinite_values() {
        assert_eq!(unit(None, 0.09), 0.09);
        assert_eq!(unit(Some("0.5"), 0.09), 0.5);
        assert_eq!(unit(Some("1.5"), 0.09), 1.0);
        assert_eq!(unit(Some("-0.25"), 0.09), 0.0);
        assert_eq!(unit(Some("NaN"), 0.09), 0.09);
        assert_eq!(unit(Some("inf"), 0.09), 0.09);
        assert_eq!(unit(Some("abc"), 0.09), 0.09);
    }

    #[test]
    fn model_look_accepts_numbers_and_letters() {
        assert_eq!(model_of(Some("0")), 0);
        assert_eq!(model_of(Some("1")), 1);
        assert_eq!(model_of(Some("2")), 2);
        assert_eq!(model_of(Some("A")), 0);
        assert_eq!(model_of(Some(" b ")), 1);
        assert_eq!(model_of(Some("C")), 2);
        assert_eq!(model_of(Some("9")), 2);
        assert_eq!(model_of(Some("-3")), 0);
        assert_eq!(model_of(None), 2);
    }

    #[test]
    fn network_preset_defaults_to_the_lighter_b() {
        assert_eq!(preset_of(Some("a")), 1);
        assert_eq!(preset_of(Some("A")), 1);
        assert_eq!(preset_of(Some("1")), 1);
        assert_eq!(preset_of(Some("b")), 2);
        assert_eq!(preset_of(Some("2")), 2);
        assert_eq!(preset_of(Some("default")), 2);
        assert_eq!(preset_of(None), 2);
        assert_eq!(preset_of(Some("x")), 2);
    }

    #[test]
    fn auto_mask_is_on_unless_an_off_word() {
        assert!(automask_of(None));
        assert!(automask_of(Some("1")));
        assert!(automask_of(Some("on")));
        assert!(!automask_of(Some("0")));
        assert!(!automask_of(Some("off")));
        assert!(!automask_of(Some("false")));
        assert!(!automask_of(Some("no")));
    }

    #[test]
    fn settings_default_to_frontiers_values() {
        let defaults = Settings::parse(|_| None);
        assert_eq!(defaults, Settings::default());
        assert_eq!((defaults.intensity, defaults.structure, defaults.tone, defaults.skin), (0.09, 0.26, 0.16, 0.18));
        assert_eq!(defaults.model, 2);
        assert_eq!(defaults.preset, 2);
        assert!(defaults.auto_mask);
        assert_eq!(defaults.feature, None);
    }

    #[test]
    fn settings_read_environment_values() {
        let values = [
            ("LEILA_DLSS_NR_INTENSITY", "0.5"),
            ("LEILA_DLSS_NR_STRUCTURE", "0.7"),
            ("LEILA_DLSS_NR_TONE", "0.3"),
            ("LEILA_DLSS_NR_SKIN", "0.5"),
            ("LEILA_DLSS_NR_MODEL", "a"),
            ("LEILA_DLSS_NR_PRESET", "a"),
            ("LEILA_DLSS_NR_AUTOMASK", "off"),
            ("LEILA_DLSS_NR_FEATURE", "16"),
        ];
        let s = Settings::parse(|name| values.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned()));
        assert_eq!(s.intensity, 0.5);
        assert_eq!(s.structure, 0.7);
        assert_eq!(s.tone, 0.3);
        assert_eq!(s.skin, 0.5);
        assert_eq!(s.model, 0);
        assert_eq!(s.preset, 1);
        assert!(!s.auto_mask);
        assert_eq!(s.feature, Some(16));
    }

    #[test]
    fn the_feature_number_probe_tries_feature_18_first() {
        assert_eq!(FEATURE_TRIES, [18, 14, 15, 16, 17]);
    }
}
