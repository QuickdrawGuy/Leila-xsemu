mod convert;
mod heaps;
pub(crate) mod reflections;
pub(crate) mod gbuffer;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::HostList;

pub const BUILT_IN: &str =
    "pass:29/28/28/28/34/28,albedo:0,specular:2f0sq,normals:1oct24,roughness:1gloss";

const FFX_HDR: u32 = 1 << 0;
const FRESH_FRAMES: u64 = 4;
const GIVE_UP_AFTER: u64 = 30;

static ASKED_OVERRIDE: AtomicU8 = AtomicU8::new(0);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static LAST_TAKEN: AtomicU8 = AtomicU8::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
static HIT: Mutex<Option<(usize, u64)>> = Mutex::new(None);
static VIEW: Mutex<Option<View>> = Mutex::new(None);

pub fn ask(on: Option<bool>) {
    let code = match on {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    ASKED_OVERRIDE.store(code, Relaxed);
    if !asked() {
        release_guides();
    }
}

pub fn asked() -> bool {
    ASKED_OVERRIDE.load(Relaxed) == 2 || crate::rrraw::state::boot_mode()
}

pub(crate) fn hit_target(render: [u32; 2]) -> Option<ID3D12Resource> {
    convert::hit_target(render)
}

pub(crate) fn given_up() -> bool {
    GIVEN_UP.load(Relaxed)
}

pub fn ready() -> bool {
    crate::queues::private_use(ready_from(
        asked(),
        leila_shader::emit::host_nvidia(),
        crate::dlss::rr_available(),
        GIVEN_UP.load(Relaxed),
    ))
}

pub fn running() -> bool {
    running_from(ready(), crate::dlss::upscaler(), LAST_TAKEN.load(Relaxed))
}

fn running_from(ready: bool, upscaler: u32, last_taken: u8) -> bool {
    ready && upscaler == crate::dlss::DLSS && last_taken != 1
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawDenoisers {
    pub reflections: bool,
    pub shadows: bool,
}

impl RawDenoisers {
    pub fn parse(value: Option<&str>) -> RawDenoisers {
        let mut raw = RawDenoisers::default();
        let Some(value) = value else { return raw };
        for word in value.split(|c: char| c == ',' || c.is_whitespace()) {
            match word.to_ascii_lowercase().as_str() {
                "reflections" | "reflection" => raw.reflections = true,
                "shadows" | "shadow" => raw.shadows = true,
                "all" | "both" => {
                    raw.reflections = true;
                    raw.shadows = true;
                }
                _ => {}
            }
        }
        raw
    }
}

pub fn raw_denoisers() -> RawDenoisers {
    static RAW: OnceLock<RawDenoisers> = OnceLock::new();
    *RAW.get_or_init(|| {
        let value = std::env::var("LEILA_RR_RAW_DENOISERS").ok();
        let raw = RawDenoisers::parse(value.as_deref());
        if let Some(value) = value.as_deref() {
            let known = value.trim().is_empty()
                || value.split(|c: char| c == ',' || c.is_whitespace()).all(|w| {
                    matches!(
                        w.to_ascii_lowercase().as_str(),
                        "" | "reflections" | "reflection" | "shadows" | "shadow" | "all" | "both" | "0" | "off" | "false" | "no"
                    )
                });
            if !known {
                tracing::warn!(
                    value,
                    "LEILA_RR_RAW_DENOISERS: expects reflections, shadows or all (comma-separated); unknown words ignored"
                );
            }
        }
        raw
    })
}

pub fn raw_reflections() -> bool {
    raw_denoisers().reflections
}

pub fn raw_shadows() -> bool {
    raw_denoisers().shadows
}

fn ready_from(asked: bool, nvidia: bool, available: bool, given_up: bool) -> bool {
    asked && nvidia && available && !given_up
}

pub fn status() -> String {
    if !crate::dlss::rr_available() {
        return "Unavailable (NGX SuperSamplingDenoising missing; nvngx_dlssd.dll belongs in the DLSS model \
                folder: LEILA_DLSS_PATH, or dlss\\ beside leila.exe)."
            .to_owned();
    }
    if GIVEN_UP.load(Relaxed) {
        return "Fell back to DLSS SR after driver refusals.".to_owned();
    }
    if !asked() {
        return "Off (DLSS Super Resolution active).".to_owned();
    }
    let used = USED.load(Relaxed);
    let fell = FELL_BACK.load(Relaxed);
    if used > 0 {
        format!("Active ({used} upscalings, {fell} SR fallbacks).")
    } else {
        "On (waiting for G-buffer pass).".to_owned()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SampleGrid {
    #[default]
    Off,
    ThreeQuarters,
    Native,
}

impl SampleGrid {
    pub(crate) fn apply(self, scale: f32) -> f32 {
        match self {
            Self::Off => scale,
            Self::ThreeQuarters => scale.max(0.75),
            Self::Native => 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quality {
    pub path_like: bool,
    pub model: Option<u32>,
    pub hit_distance: bool,
    pub title_reactive: bool,
    pub short_history: bool,
    pub skip_spatial: bool,
    pub sample_grid: SampleGrid,
}

static QUALITY: OnceLock<Quality> = OnceLock::new();
static FILTERS_LOCKED: AtomicBool = AtomicBool::new(false);

pub fn lock_filters() {
    FILTERS_LOCKED.store(true, Release);
}

pub fn filters_locked() -> bool {
    FILTERS_LOCKED.load(Acquire)
}

pub fn quality() -> Quality {
    QUALITY.get().copied().unwrap_or_default()
}

pub(crate) fn env_switch(name: &str) -> bool {
    std::env::var(name)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

pub(crate) fn hit_quarter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_switch("LEILA_RR_HIT_QUARTER") || hit_fill())
}

pub(crate) fn hit_fill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_switch("LEILA_RR_HIT_FILL"))
}

pub(crate) fn reactive_fallback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_switch("LEILA_RR_REACTIVE_FALLBACK"))
}

pub fn supported() -> bool {
    leila_shader::emit::host_nvidia()
        && crate::dlss::rr_available()
        && crate::dlss::upscaler() == crate::dlss::DLSS
}

pub fn configure(options: Quality) {
    if supported() {
        let _ = QUALITY.set(options);
        if options != Quality::default() {
            tracing::info!(?options, "DLSS RR quality at startup");
        }
    }
}

fn model_hint(model: Option<u32>) -> u32 {
    model.filter(|v| matches!(v, 0 | 4..=6)).unwrap_or(6)
}

pub(crate) fn preset() -> u32 {
    model_hint(quality().model)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Roughness {
    Packed,
    Slot(usize),
    Gloss(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normals {
    Plain,
    Oct24,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Specular {
    Albedo,
    F0,
    F0Squared,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Map {
    pub pass: Vec<u32>,
    pub albedo: usize,
    pub specular: usize,
    pub specular_kind: Specular,
    pub normals: usize,
    pub normals_kind: Normals,
    pub roughness: Roughness,
    pub specular_motion: Option<usize>,
}

fn slot_and_suffix(key: &str, value: &str) -> Result<(usize, String), String> {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    let slot = value[..digits]
        .parse::<usize>()
        .map_err(|_| format!("{key}: `{value}` is not a slot number"))?;
    Ok((slot, value[digits..].trim().to_ascii_lowercase()))
}

impl Map {
    pub(crate) fn parse(spec: &str) -> Result<Map, String> {
        let mut pass = None;
        let (mut albedo, mut specular, mut normals, mut roughness, mut specular_motion) =
            (None, None, None, None, None);
        for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part
                .split_once(':')
                .ok_or_else(|| format!("`{part}` is not key:value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let plain = |v: &str| match slot_and_suffix(&key, v)? {
                (n, s) if s.is_empty() => Ok(n),
                (_, s) => Err(format!("{key}: `{s}` after the slot means nothing here")),
            };
            match key.as_str() {
                "pass" => {
                    let formats = value
                        .split('/')
                        .map(|f| match f.trim() {
                            "_" => Ok(0),
                            f => f
                                .parse::<u32>()
                                .map_err(|_| format!("pass: `{f}` is not a format number")),
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    pass = Some(formats);
                }
                "albedo" => albedo = Some(plain(value)?),
                "specular" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Specular::Albedo,
                        "f0" => Specular::F0,
                        "f0sq" => Specular::F0Squared,
                        _ => return Err(format!("specular: `{s}` is not f0 or f0sq")),
                    };
                    specular = Some((n, kind));
                }
                "normals" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    let kind = match s.as_str() {
                        "" => Normals::Plain,
                        "oct24" => Normals::Oct24,
                        _ => return Err(format!("normals: `{s}` is not oct24")),
                    };
                    normals = Some((n, kind));
                }
                "roughness" => {
                    let (n, s) = slot_and_suffix(&key, value)?;
                    if !matches!(s.as_str(), "" | "a" | "gloss") {
                        return Err(format!("roughness: `{s}` is not a or gloss"));
                    }
                    roughness = Some((n, s));
                }
                "specmv" => specular_motion = Some(plain(value)?),
                _ => return Err(format!("unknown key `{key}`")),
            }
        }
        let missing = |name: &str| format!("no {name}");
        let pass = pass.ok_or_else(|| missing("pass"))?;
        let albedo = albedo.ok_or_else(|| missing("albedo"))?;
        let (specular, specular_kind) = specular.ok_or_else(|| missing("specular"))?;
        let (normals, normals_kind) = normals.ok_or_else(|| missing("normals"))?;
        let (rough_slot, how) = roughness.ok_or_else(|| missing("roughness"))?;
        let red_free = normals_kind == Normals::Oct24;
        let roughness = match (how.as_str(), rough_slot == normals) {
            ("a", true) if red_free => {
                return Err(format!(
                    "roughness:{rough_slot}a conflicts with oct24 normals"
                ));
            }
            ("a", true) => Roughness::Packed,
            ("a", false) => {
                return Err(format!(
                    "roughness:{rough_slot}a must match normals slot ({normals})"
                ));
            }
            (_, true) if !red_free => {
                return Err(format!(
                    "roughness:{rough_slot} collides with plain normals"
                ));
            }
            ("gloss", _) => Roughness::Gloss(rough_slot),
            _ => Roughness::Slot(rough_slot),
        };
        let map = Map {
            pass,
            albedo,
            specular,
            specular_kind,
            normals,
            normals_kind,
            roughness,
            specular_motion,
        };
        for (name, slot) in map.slots() {
            match map.pass.get(slot) {
                None => {
                    return Err(format!(
                        "{name}:{slot}: slot past pass length {}",
                        map.pass.len()
                    ));
                }
                Some(0) => return Err(format!("{name}:{slot}: null slot")),
                Some(_) => {}
            }
        }
        Ok(map)
    }

    pub(crate) fn slots(&self) -> Vec<(&'static str, usize)> {
        let mut slots = vec![
            ("albedo", self.albedo),
            ("specular", self.specular),
            ("normals", self.normals),
        ];
        if let Roughness::Slot(s) | Roughness::Gloss(s) = self.roughness {
            slots.push(("roughness", s));
        }
        if let Some(s) = self.specular_motion {
            slots.push(("specmv", s));
        }
        slots
    }

    fn roughness_slot(&self) -> usize {
        match self.roughness {
            Roughness::Packed => self.normals,
            Roughness::Slot(s) | Roughness::Gloss(s) => s,
        }
    }

    pub(crate) fn converts(&self) -> bool {
        self.normals_kind != Normals::Plain
            || self.specular_kind != Specular::Albedo
            || matches!(self.roughness, Roughness::Gloss(_))
            || self.roughness_slot() == self.normals && self.roughness != Roughness::Packed
            || self.pass.get(self.albedo).is_some_and(|&f| srgb(f))
    }

    fn plain_normals_refused(&self, format: u32) -> Option<String> {
        (self.normals_kind == Normals::Plain && !matches!(format, 2 | 6 | 10))
            .then(|| format!("format {format} is not RGB16F, RGBA16F or RGBA32F"))
    }
}

pub(crate) fn map() -> Result<&'static Map, String> {
    static MAP: OnceLock<Result<Map, String>> = OnceLock::new();
    MAP.get_or_init(|| Map::parse(BUILT_IN))
        .as_ref()
        .map_err(Clone::clone)
}

fn srgb(format: u32) -> bool {
    matches!(format, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

pub(crate) fn typeless(format: u32) -> bool {
    matches!(
        format,
        1 | 5
            | 9
            | 15
            | 19
            | 23
            | 27
            | 33
            | 39
            | 48
            | 53
            | 60
            | 70
            | 73
            | 76
            | 79
            | 82
            | 83
            | 90
            | 92
            | 94
            | 97
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    pub position: [f32; 3],
    pub scale: [f32; 2],
    pub projection: Option<[[f32; 4]; 4]>,
}

impl View {
    pub(crate) fn of_constants(words: &[u32]) -> Option<View> {
        if words.len() < 51 || !View::camera_columns(words) {
            return None;
        }
        View::of_constants_full(words)
    }

    fn camera_columns(words: &[u32]) -> bool {
        let zero = |i: usize| words[i] & 0x7fff_ffff == 0;
        let one = |i: usize| words[i] == 1.0f32.to_bits();
        zero(3)
            && zero(7)
            && zero(11)
            && zero(12)
            && zero(13)
            && zero(14)
            && one(15)
            && zero(44)
            && zero(45)
            && zero(46)
            && one(47)
    }

    fn of_constants_full(words: &[u32]) -> Option<View> {
        if words.len() < 51 {
            return None;
        }
        let w = |i: usize| f32::from_bits(words[i]);
        let block = |at: usize| -> [[f32; 4]; 4] {
            std::array::from_fn(|r| std::array::from_fn(|c| w(at + r * 4 + c)))
        };
        let (rotation, inverse) = (block(0), block(32));
        let dot = |a: &[f32; 4], b: &[f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let rotation_rows = (0..3).all(|i| {
            (0..3).all(|j| {
                (dot(&rotation[i], &rotation[j]) - f32::from(u8::from(i == j))).abs() < 1e-3
            }) && rotation[i][3] == 0.0
        });
        let no_translation =
            rotation[3] == [0.0, 0.0, 0.0, 1.0] && inverse[3] == [0.0, 0.0, 0.0, 1.0];
        let transposed =
            (0..3).all(|i| (0..3).all(|j| (rotation[i][j] - inverse[j][i]).abs() < 1e-4));
        let scale = [w(16), w(21)].map(|s| if s.is_finite() && s > 0.0 { s } else { 0.0 });
        if !(rotation_rows && no_translation && transposed) {
            return None;
        }
        let position = [w(48), w(49), w(50)];
        if !position.iter().all(|p| p.is_finite()) {
            return None;
        }
        let mut world_to_view = rotation;
        for j in 0..3 {
            world_to_view[3][j] = -(position[0] * rotation[0][j]
                + position[1] * rotation[1][j]
                + position[2] * rotation[2][j]);
        }
        world_to_view[3][3] = 1.0;
        Some(View {
            world_to_view,
            view_to_world: inverse,
            position,
            scale,
            projection: None,
        })
    }
}

pub(crate) fn note_view(words: &[u32]) {
    if let Some(view) = View::of_constants(words) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::info!(forward = ?view.view_to_world[2], position = ?view.position, "Ray Reconstruction: captured camera view");
        }
        *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some(view);
    }
}

pub(crate) fn note_raw_view(camera: &crate::rrraw::hit::Camera) {
    let mut world_to_view = camera.world_to_view;
    for j in 0..3 {
        world_to_view[3][j] =
            -(0..3).map(|i| f64::from(camera.position[i]) * f64::from(world_to_view[i][j])).sum::<f64>() as f32;
    }
    let view = View {
        world_to_view,
        view_to_world: camera.view_to_world,
        position: camera.position,
        scale: [camera.projection[0][0], camera.projection[1][1]],
        projection: None,
    };
    *VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some(view);
}

pub(crate) fn note_hit_distance(resource: usize) {
    *HIT.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((resource, crate::queue::presented() + 1));
}

pub(crate) fn view() -> Option<View> {
    VIEW.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .copied()
}

fn guide_view(snapshot: Option<View>, noted: Option<View>) -> Option<View> {
    snapshot.or(noted)
}

pub(crate) fn switching(by_rr: bool) -> bool {
    let want = if by_rr { 2 } else { 1 };
    let last = LAST_TAKEN.load(Relaxed);
    last != 0 && last != want
}

pub(crate) fn took(by_rr: bool) {
    let want = if by_rr { 2 } else { 1 };
    let before = LAST_TAKEN.swap(want, Relaxed);
    if before != 0 && before != want {
        let switches = SWITCHES.fetch_add(1, Relaxed) + 1;
        if switches <= 10 || switches.is_multiple_of(100) {
            tracing::info!(
                switches,
                to = if by_rr {
                    "Ray Reconstruction"
                } else {
                    "DLSS SR"
                },
                "DLSS: switched denoiser"
            );
        }
    }
}

pub(crate) fn eval_succeeded() {
    FAILED_IN_A_ROW.store(0, Relaxed);
    USED.fetch_add(1, Relaxed);
}

pub(crate) fn creation_failed() {
    let _ = fallback("NGX could not create the Ray Reconstruction feature");
}

pub(crate) fn release_guides() {
    convert::release_targets();
    reflections::release();
}

pub(crate) fn eval_failed(code: u32) {
    let _ = fallback(&format!(
        "NGX EvaluateFeature refused Ray Reconstruction ({code:#x})"
    ));
    if FAILED_IN_A_ROW.fetch_add(1, Relaxed) + 1 >= GIVE_UP_AFTER && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!(
            "Ray Reconstruction: {GIVE_UP_AFTER} consecutive NGX refusals; falling back to DLSS SR for this run"
        );
    }
}

pub(crate) struct Guides {
    pub albedo: ID3D12Resource,
    pub specular: ID3D12Resource,
    pub normals: ID3D12Resource,
    pub roughness: Option<ID3D12Resource>,
    pub hit: Option<ID3D12Resource>,
    pub reactive: Option<ID3D12Resource>,
    pub specular_mv: Option<ID3D12Resource>,
    pub packed: bool,
    pub converted: bool,
    pub view: Option<View>,
    _held: Vec<crate::resource::Held>,
}

fn fallback(why: &str) -> Option<Guides> {
    FELL_BACK.fetch_add(1, Relaxed);
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != why {
        tracing::warn!(
            used = USED.load(Relaxed),
            fell_back = FELL_BACK.load(Relaxed),
            "Ray Reconstruction: {why}; DLSS SR upscales this frame"
        );
        why.clone_into(&mut last);
    }
    None
}

fn prepared_texture(
    list: &HostList,
    resource: usize,
    name: &str,
    held: &mut Vec<crate::resource::Held>,
    least: [u32; 2],
) -> Result<ID3D12Resource, String> {
    let Some(pinned) = crate::resource::held_texture(resource) else {
        return Err(format!("{name}: texture released"));
    };
    let this = pinned.get();
    held.push(pinned);
    let Some(tex) = crate::dlss::input_resource(list, this) else {
        return Err(format!("{name}: no host copy"));
    };
    let desc = unsafe { tex.GetDesc() };
    if desc.Width < u64::from(least[0]) || desc.Height < least[1] {
        return Err(format!(
            "{name} is {}x{}, smaller than render {}x{}",
            desc.Width, desc.Height, least[0], least[1]
        ));
    }
    list.keep(tex);
    Ok(tex.clone())
}

pub(crate) fn gather(
    list: &HostList,
    render: [u32; 2],
    flags: u32,
    color: Option<&ID3D12Resource>,
    depth: Option<&ID3D12Resource>,
    planes: [f32; 2],
    depth_inverted: bool,
    dispatch: (usize, usize),
) -> Option<Guides> {
    if !ready() {
        return None;
    }
    let map = match map() {
        Ok(map) => map,
        Err(why) => return fallback(&format!("built-in G-buffer map invalid: {why}")),
    };
    if flags & FFX_HDR == 0 {
        return fallback("colour input is not HDR");
    }
    let now = crate::queue::presented() + 1;
    let paired = if gbuffer::pass_match_on() {
        match gbuffer::matched(render, dispatch, FRESH_FRAMES) {
            Ok(Some(bound)) => Some(bound),
            Ok(None) => {
                return fallback("G-buffer pass did not write this dispatch's motion vectors and depth (LEILA_RR_PASS_MATCH)");
            }
            Err(_) => None,
        }
    } else {
        None
    };
    let bound = if let Some(bound) = paired {
        bound
    } else if let Some(bound) = gbuffer::latest_for(render) {
        bound
    } else if let Some(other) = gbuffer::latest() {
        return fallback(&format!(
            "G-buffer size {}x{} != render {}x{}",
            other.size[0], other.size[1], render[0], render[1]
        ));
    } else {
        return fallback(&format!(
            "G-buffer {} not yet seen",
            gbuffer::pass_key(&map.pass)
        ));
    };
    if now.saturating_sub(bound.frame) > FRESH_FRAMES {
        return fallback(&format!(
            "G-buffer {} not bound in the last {FRESH_FRAMES} frames",
            gbuffer::pass_key(&map.pass)
        ));
    }
    let mut held = Vec::new();
    let raw = crate::rrraw::state::boot_mode();
    let improved = quality().hit_distance && !raw_reflections() && !raw;
    let (mut hit_tex, taken) = if improved {
        reflections::take(list, now, render)
    } else {
        (None, None)
    };
    let view = guide_view(taken, view());
    let noted = if improved || raw { None } else { *HIT.lock().unwrap_or_else(|e| e.into_inner()) };
    if let Some((res, frame)) = noted
        && now.saturating_sub(frame) <= FRESH_FRAMES
        && let Ok(tex) = prepared_texture(list, res, "specular hit distance", &mut held, [1, 1])
        && matches!(unsafe { tex.GetDesc() }.Format.0 as u32, 41 | 54)
    {
        hit_tex = Some(tex);
    }
    let mut slot_tex = |slot: usize, name: &str| -> Result<ID3D12Resource, String> {
        let &addr = bound
            .slots
            .get(slot)
            .ok_or_else(|| format!("{name}: slot {slot} missing"))?;
        prepared_texture(list, addr, name, &mut held, render)
    };
    if map.converts() {
        let mut cache: Vec<(usize, ID3D12Resource)> = Vec::new();
        let mut get_slot = |slot: usize, name: &str| -> Result<ID3D12Resource, String> {
            if let Some((_, t)) = cache.iter().find(|(s, _)| *s == slot) {
                return Ok(t.clone());
            }
            let t = slot_tex(slot, name)?;
            cache.push((slot, t.clone()));
            Ok(t)
        };
        let albedo_in = match get_slot(map.albedo, "albedo") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let normals_in = match get_slot(map.normals, "normals") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let rough_in = match get_slot(map.roughness_slot(), "roughness") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let specular_in = match get_slot(map.specular, "specular") {
            Ok(t) => t,
            Err(why) => return fallback(&why),
        };
        let inputs = [
            convert::Input {
                texture: &albedo_in,
                view_format: map.pass[map.albedo],
            },
            convert::Input {
                texture: &normals_in,
                view_format: map.pass[map.normals],
            },
            convert::Input {
                texture: &rough_in,
                view_format: map.pass[map.roughness_slot()],
            },
            convert::Input {
                texture: &specular_in,
                view_format: map.pass[map.specular],
            },
        ];
        if let Some(why) = map.plain_normals_refused(convert::view_format(&inputs[1]).0 as u32) {
            return fallback(&format!("normals: {why}"));
        }
        let specular_mv = map
            .specular_motion
            .and_then(|slot| slot_tex(slot, "specular motion vectors").ok())
            .filter(|t| matches!(unsafe { t.GetDesc() }.Format.0, 16 | 34));
        let direct_hit = crate::perf_flags::opt_rr_hit_direct()
            && improved
            && hit_tex
                .as_ref()
                .is_some_and(|t| convert::direct_hit_texture(t, render));
        let made = match convert::record(
            list,
            render,
            convert::Kinds::of(map),
            &inputs,
            if direct_hit { None } else { hit_tex.as_ref() },
            color,
            view,
            depth.map(|texture| convert::DepthGuide {
                texture,
                planes,
                inverted: depth_inverted,
            }),
            hit_fill(),
            raw,
        ) {
            Ok(m) => m,
            Err(why) => return fallback(&why),
        };
        let [albedo, specular, normals, hit_out, reactive_out] = made;
        let hit = if direct_hit { hit_tex } else { hit_tex.map(|_| hit_out) };
        return Some(Guides {
            albedo,
            specular,
            normals,
            roughness: None,
            hit,
            reactive: color.map(|_| reactive_out),
            specular_mv,
            packed: true,
            converted: true,
            view,
            _held: held,
        });
    }
    let albedo = match slot_tex(map.albedo, "albedo") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let specular = match slot_tex(map.specular, "specular") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let normals = match slot_tex(map.normals, "normals") {
        Ok(t) => t,
        Err(why) => return fallback(&why),
    };
    let roughness = match map.roughness {
        Roughness::Packed => None,
        Roughness::Slot(s) | Roughness::Gloss(s) => match slot_tex(s, "roughness") {
            Ok(t) => Some(t),
            Err(why) => return fallback(&why),
        },
    };
    let specular_mv = map
        .specular_motion
        .and_then(|s| slot_tex(s, "specular motion vectors").ok());
    let hit = hit_tex.filter(|t| {
        let desc = unsafe { t.GetDesc() };
        desc.Width >= u64::from(render[0]) && desc.Height >= render[1]
    });
    Some(Guides {
        albedo,
        specular,
        normals,
        roughness,
        hit,
        reactive: None,
        specular_mv,
        packed: map.roughness == Roughness::Packed,
        converted: false,
        view,
        _held: held,
    })
}

#[cfg(test)]
pub(crate) fn test_convert(
    list: &HostList, size: [u32; 2], surface: &ID3D12Resource, color: &ID3D12Resource, raw: bool,
) -> Result<ID3D12Resource, String> {
    let kinds = convert::Kinds::of(&Map::parse(BUILT_IN)?);
    let inputs = std::array::from_fn(|_| convert::Input { texture: surface, view_format: 28 });
    let [_, _, _, _, mask] = convert::record(list, size, kinds, &inputs, None, Some(color), None, None, false, raw)?;
    Ok(mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ray_reconstruction_is_not_ready_on_a_host_that_is_not_nvidias() {
        assert!(ready_from(true, true, true, false));
        assert!(
            !ready_from(true, false, true, false),
            "an AMD or other host"
        );
        assert!(!ready_from(false, true, true, false), "not asked for");
        assert!(
            !ready_from(true, true, false, false),
            "NGX has no such feature"
        );
        assert!(
            !ready_from(true, true, true, true),
            "given up after refusals"
        );
    }

    #[test]
    fn built_in_map_matches_default_gbuffer() {
        let map = Map::parse(BUILT_IN).unwrap();
        assert_eq!(map.pass, vec![29, 28, 28, 28, 34, 28]);
        assert_eq!((map.albedo, map.specular, map.normals), (0, 2, 1));
        assert_eq!(
            (map.normals_kind, map.specular_kind, map.roughness),
            (Normals::Oct24, Specular::F0Squared, Roughness::Gloss(1))
        );
        assert!(map.converts());
        assert_eq!(map.roughness_slot(), 1);
    }

    #[test]
    fn switching_triggers_reset_only_when_changing_mode() {
        LAST_TAKEN.store(0, Relaxed);
        assert!(!switching(true) && !switching(false));
        took(false);
        assert!(!switching(false));
        assert!(switching(true));
        took(true);
        assert!(!switching(true));
        assert!(switching(false));
        LAST_TAKEN.store(0, Relaxed);
    }

    #[test]
    fn rr_running_needs_the_dlss_upscaler_and_not_a_sr_fallback() {
        use crate::dlss::{DITTO, DLSS, FSR, OWN};
        assert!(running_from(true, DLSS, 0), "before the first evaluation");
        assert!(running_from(true, DLSS, 2), "last evaluation was RR");
        assert!(!running_from(true, DLSS, 1), "last evaluation was SR fallback");
        for upscaler in [OWN, FSR, DITTO, 99] {
            assert!(!running_from(true, upscaler, 2), "upscaler {upscaler}");
        }
        assert!(!running_from(false, DLSS, 2));
    }

    #[test]
    fn raw_denoiser_words_select_each_category() {
        assert_eq!(RawDenoisers::parse(None), RawDenoisers::default());
        for off in ["", " ", "0", "off", "false", "no", ", ,"] {
            assert_eq!(RawDenoisers::parse(Some(off)), RawDenoisers::default(), "{off:?}");
        }
        assert_eq!(
            RawDenoisers::parse(Some("reflections")),
            RawDenoisers { reflections: true, shadows: false }
        );
        assert_eq!(
            RawDenoisers::parse(Some(" SHADOWS ")),
            RawDenoisers { reflections: false, shadows: true }
        );
        assert_eq!(
            RawDenoisers::parse(Some("reflections, shadows")),
            RawDenoisers { reflections: true, shadows: true }
        );
        assert_eq!(
            RawDenoisers::parse(Some("all")),
            RawDenoisers { reflections: true, shadows: true }
        );
        assert_eq!(
            RawDenoisers::parse(Some("reflections,unknown")),
            RawDenoisers { reflections: true, shadows: false }
        );
    }

    #[test]
    fn default_rr_preset_is_f() {
        assert_eq!(model_hint(None), 6);
        for id in [0, 4, 5, 6] {
            assert_eq!(model_hint(Some(id)), id);
        }
        for id in [1, 2, 3, 7, 13, u32::MAX] {
            assert_eq!(model_hint(Some(id)), 6);
        }
    }

    #[test]
    fn camera_prefilter_accepts_exactly_what_the_full_validation_accepts() {
        fn bits(view: Option<View>) -> Option<Vec<u32>> {
            view.map(|v| {
                let mut out = Vec::new();
                for m in [v.world_to_view, v.view_to_world] {
                    out.extend(m.iter().flatten().map(|f| f.to_bits()));
                }
                out.extend(v.position.iter().chain(&v.scale).map(|f| f.to_bits()));
                if let Some(p) = &v.projection {
                    out.extend(p.iter().flatten().map(|f| f.to_bits()));
                }
                out
            })
        }
        let mut valid = vec![0u32; 51];
        for i in [0, 5, 10, 15, 16, 21, 32, 37, 42, 47] {
            valid[i] = 1.0f32.to_bits();
        }
        assert!(View::of_constants(&valid).is_some());
        let mut negative_zero = valid.clone();
        for i in [3, 7, 11, 12, 13, 14, 44, 45, 46] {
            negative_zero[i] = (-0.0f32).to_bits();
        }
        assert!(View::of_constants(&negative_zero).is_some());
        assert_eq!(bits(View::of_constants(&negative_zero)), bits(View::of_constants_full(&negative_zero)));
        for i in 0..51 {
            for value in [0u32, 1, 0x8000_0000, 0x3f80_0000, 0xbf80_0000, 0x7fc0_0000, 0x3f00_0000] {
                let mut words = valid.clone();
                words[i] = value;
                assert_eq!(
                    bits(View::of_constants(&words)),
                    bits(View::of_constants_full(&words)),
                    "word {i} = {value:#x}"
                );
            }
        }
        assert!(View::of_constants(&valid[..50]).is_none());
    }

    #[test]
    fn view_world_to_view_maps_camera_position_to_origin() {
        let r = [
            [0.0f32, -1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let inv = [
            [0.0f32, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let pos = [12.5f32, -34.25, 7.75];
        let mut words = vec![0u32; 51];
        for row in 0..4 {
            for col in 0..4 {
                words[row * 4 + col] = r[row][col].to_bits();
                words[32 + row * 4 + col] = inv[row][col].to_bits();
            }
        }
        words[16] = 1.0f32.to_bits();
        words[21] = 1.0f32.to_bits();
        words[48] = pos[0].to_bits();
        words[49] = pos[1].to_bits();
        words[50] = pos[2].to_bits();

        let view = View::of_constants(&words).expect("valid camera constants");
        let p = [pos[0], pos[1], pos[2], 1.0f32];
        let mut transformed = [0.0f32; 4];
        for j in 0..4 {
            transformed[j] = (0..4).map(|i| p[i] * view.world_to_view[i][j]).sum();
        }
        for (actual, expected) in transformed.iter().zip([0.0f32, 0.0, 0.0, 1.0]) {
            assert!((actual - expected).abs() < 1e-5, "got {transformed:?}");
        }
    }

    #[test]
    fn guide_camera_prefers_the_snapshot_and_falls_back_to_the_noted_one() {
        let camera = |x: f32| View {
            world_to_view: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, 0.0, 0.0, 1.0]],
            view_to_world: [[1.0; 4]; 4],
            position: [x, 0.0, 0.0],
            scale: [1.0, 1.0],
            projection: None,
        };
        let (snapshot, noted) = (camera(1.0), camera(2.0));
        assert_eq!(guide_view(Some(snapshot), Some(noted)), Some(snapshot));
        assert_eq!(guide_view(None, Some(noted)), Some(noted));
        assert_eq!(guide_view(None, None), None);
    }
}
