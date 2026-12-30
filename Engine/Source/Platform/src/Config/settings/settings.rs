mod compared;
mod extra;
mod file;
mod flip;
mod look;
mod menu;
pub mod pause;
mod preset;
mod share;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use leila_game::hooks::SettingsManager;
use leila_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Setting, Target, When, size, size_of};

pub use menu::{
    BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, TOGGLE, UP, from_pad,
    close_for_mod_menu, input_with_state, is_open,
};
#[cfg(test)]
pub(crate) use menu::{SWALLOW_MAX, Swallow};

type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    wanted: Pick,
    running: Pick,
    queued: Option<Pick>,
    kept: bool,
    title: Option<f64>,
    env: Option<(String, f64)>,
    host: Option<f64>,
}

const NO_ROOM: &str = "the graphics card is almost full";

impl Opt {
    fn when_with(&self, live: bool, fits: impl FnOnce() -> bool) -> When {
        match self.when_free(live) {
            When::Reset if self.queued.is_none() && ((self.kept && self.wanted != self.running) || !fits()) => {
                When::Start(NO_ROOM)
            }
            w => w,
        }
    }

    fn when(&self, live: bool) -> When {
        self.when_with(live, || self.lowers(self.wanted) || leila_gpu::afterreset::fits())
    }

    fn lowers(&self, to: Pick) -> bool {
        let value = |pick: Pick| pick.map(|i| self.def.choices[i].value).or(self.title);
        let (Some(to), Some(now)) = (value(to), value(self.running)) else { return false };
        if self.def.key == "decoration_texture_shift" { to > now } else { to < now }
    }

    fn written(&self) -> Option<f64> {
        if self.def.key == "reflection_quality" && crate::rr_boot::armed() {
            return Some(3.0);
        }
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
            .or(self.host)
            .or_else(|| self.preset_value())
    }

    fn preset_value(&self) -> Option<f64> {
        if leila_gpu::rr::quality().path_like {
            rt_default_with(self.def.key, rt_safe_levels(), rt_safe_guides())
        } else {
            None
        }
    }

    fn when_free(&self, live: bool) -> When {
        if rt_safe_levels() {
            if self.def.key == "rt_local_shadows" && rt_local_booted_off() {
                return When::Start("started off: their pool is made once, at boot");
            }
            if matches!(
                self.def.key,
                "rt_directional_shadows"
                    | "rt_local_shadows"
                    | "rt_lod_light_shadows"
                    | "rt_dynamic_shadows"
                    | "bvh_quality"
                    | "global_illumination_quality"
                    | "reflection_quality"
                    | "mirror_quality"
                    | "directional_shadow_quality"
                    | "local_shadow_quality"
                    | "shadow_soft_shadows"
            ) {
                return When::Start("ray tracing's shaders and pools are made at the start");
            }
        }
        match self.def.when {
            _ if matches!(self.def.target, Target::Upscaler | Target::RayReconstruction)
                && leila_gpu::rr::filters_locked() =>
            {
                When::Start("RR reflection filters are fixed at launch")
            }
            _ if matches!(self.def.target, Target::HudPlacement | Target::HudScale)
                && leila_gpu::hud_layout::virtual_hud() =>
            {
                if leila_gpu::hud_layout::live() {
                    When::Reset
                } else {
                    When::Start("the experimental HUD frame reset is unavailable")
                }
            }
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale) && !leila_gpu::dlss::live() => {
                When::Start("none of DLSS, FSR, DittoSR or XeSS is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(v) = self.preset_value() => format!("preset ({})", self.number(v)),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    fn display_text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => display_choice(self.def.target, self.def.choices[i].text),
            None if let Some(v) = self.preset_value() => format!("preset ({})", self.number(v)),
            None if let Some(ours) = self.def.target.layer_default() => {
                let default_word = leila_core::i18n::text("menu.value.default");
                let ours_label = match self.def.target {
                    Target::Upscaler | Target::FrameGenerator => {
                        leila_core::i18n::text("menu.default.dlss_or_fsr").to_owned()
                    }
                    _ => display_choice(self.def.target, ours),
                };
                format!("{default_word} ({ours_label})")
            }
            None => {
                let title_word = leila_core::i18n::text("menu.value.title");
                match self.title {
                    Some(v) => format!("{title_word} ({})", self.number(v)),
                    None => title_word.to_owned(),
                }
            }
        }
    }

    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn barred(def: &Setting, choice: usize) -> Option<&'static str> {
    use leila_gpu::dlssfg;
    let value = def.choices[choice].value;
    match def.target {
        Target::FrameGeneration if value >= 1.0 && !dlssfg::makes(0, value as u32) => {
            Some(if dlssfg::card_timed() {
                "look.why.timing"
            } else {
                why_count(dlssfg::offered().ok().map(|(kind, _)| kind), value as u32, dlssfg::fsr_multi())
            })
        }
        Target::FrameGenerator if !dlssfg::offers(value as u32) => {
            Some(if dlssfg::card_timed() { "look.why.timing" } else { why_kind(value as u32) })
        }
        Target::FrameWarp if value == 1.0 && !leila_gpu::nvidia_card() => Some("look.why.nvidia_warp"),
        Target::FrameWarp if value >= 1.0 && dlssfg::shown_by_maker() => Some("look.why.warp_frames"),
        Target::FrameWarp if value == 1.0 && !leila_gpu::frame_warp_file() => Some("look.why.warp_file"),
        Target::Upscaler if value == 1.0 && !leila_gpu::dlss::offered() => Some("look.why.rtx"),
        Target::Upscaler if value == 3.0 && leila_gpu::dlss::is_missing(3) => Some("look.why.ditto"),
        _ => None,
    }
}

fn why_count(kind: Option<leila_gpu::dlssfg::Generator>, added: u32, fsr_multi: bool) -> &'static str {
    use leila_gpu::dlssfg::Generator;
    match kind {
        Some(Generator::Fsr) if added == 2 => "look.why.count_fsr_three",
        Some(Generator::Fsr) if added == 3 && !fsr_multi => "look.why.count_fsr_four",
        Some(Generator::Dlss) => "look.why.count_dlss",
        Some(Generator::Fsr) => "look.why.count_fsr",
        Some(Generator::Xess) => "look.why.count_xess",
        Some(Generator::Ditto) => "look.why.count_ditto",
        _ => "look.why.count_none",
    }
}

fn why_kind(which: u32) -> &'static str {
    match which {
        1 => "look.why.frames_dlss",
        2 => "look.why.frames_fsr",
        4 => "look.why.frames_ditto",
        5 => "look.why.frames_xess",
        _ => "look.why.count_none",
    }
}

fn bar(opt: &Opt, pick: Pick) -> Option<&'static str> {
    pick.filter(|_| pick != opt.wanted).and_then(|i| barred(opt.def, i))
}

fn picks(opt: &Opt) -> Vec<Pick> {
    std::iter::once(None).chain((0..opt.def.choices.len()).map(Some)).collect()
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    manager: Option<&'static SettingsManager>,
    live: bool,
    applied: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static QUEUED: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicBool = AtomicBool::new(false);
const LOD_KEY: &str = "object_detail_distance";
static LOD_WANT: AtomicU32 = AtomicU32::new(0);
static LOD_SCALE_AT: AtomicUsize = AtomicUsize::new(0);
static LOD_SAID: AtomicU8 = AtomicU8::new(0);
static DRAW: Mutex<DrawScale> = Mutex::new(DrawScale::NEW);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

pub(super) fn menu_open() -> bool {
    MENU_OPEN.load(Ordering::Relaxed)
}

pub(super) fn set_menu_open(open: bool) {
    MENU_OPEN.store(open, Ordering::Relaxed);
    leila_gpu::modmenu::SETTINGS_OPEN.store(open, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn set_menu_open_for_test(open: bool) {
    set_menu_open(open);
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn rt_shadow_floors() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_RT_SHADOW_FLOORS"))
}

fn vrr_sync_interval() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_VRR_SYNC_INTERVAL"))
}

fn floor(key: &str, written: Option<f64>, title: Option<f64>, shadows: bool, vrr_sync: bool) -> Option<f64> {
    const RT_SUN_SHADOWS_MIN: f64 = 1.0;
    if shadows && key == "rt_directional_shadows" && written.or(title).is_some_and(|v| v < RT_SUN_SHADOWS_MIN) {
        return Some(RT_SUN_SHADOWS_MIN);
    }
    const SOFT_SHADOWS_DEFAULT: f64 = 0.0;
    if shadows && key == "shadow_soft_shadows" && written.is_none() && title.is_some_and(|v| v > SOFT_SHADOWS_DEFAULT) {
        return Some(SOFT_SHADOWS_DEFAULT);
    }
    if vrr_sync && key == "sync_interval" && written.is_none() && title.is_some_and(|v| v > 1.0) {
        return Some(1.0);
    }
    written
}

fn effective_value(key: &str, written: Option<f64>, title: Option<f64>) -> Option<f64> {
    let vrr_sync = key == "sync_interval" && vrr_sync_interval() && leila_gpu::variable_refresh();
    floor(key, written, title, rt_shadow_floors(), vrr_sync)
}

fn output_size_alias(text: &str) -> &str {
    let t = text.trim();
    if t.eq_ignore_ascii_case("4k") || t.eq_ignore_ascii_case("2160p") {
        "3840x2160"
    } else if t.eq_ignore_ascii_case("1440p") {
        "2560x1440"
    } else if t.eq_ignore_ascii_case("1080p") {
        "1920x1080"
    } else if t.eq_ignore_ascii_case("936p") {
        "1664x936"
    } else if t.eq_ignore_ascii_case("720p") {
        "1280x720"
    } else {
        t
    }
}

static SCREEN: AtomicU64 = AtomicU64::new(0);

pub fn set_screen_size(width: u32, height: u32) {
    if width > 0 && height > 0 {
        SCREEN.store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
    }
}

fn screen_size() -> Option<(u32, u32)> {
    let v = SCREEN.load(Ordering::Relaxed);
    let (w, h) = ((v >> 32) as u32, v as u32);
    (w > 0 && h > 0).then_some((w, h))
}

fn is_auto_resolution(key: &str) -> bool {
    ["auto", "monitor", "screen"].iter().any(|w| key.eq_ignore_ascii_case(w))
}

fn auto_output_size(screen: (u32, u32), series_s: bool) -> Option<(u32, u32)> {
    let (cap_w, cap_h) = if series_s { (1920, 1080) } else { (3840, 2160) };
    let (max_w, max_h) = (screen.0.min(cap_w), screen.1.min(cap_h));
    [(3840, 2160), (2560, 1440), (1920, 1080), (1664, 936), (1280, 720)]
        .into_iter()
        .find(|&(w, h)| w <= max_w && h <= max_h)
}

fn output_size_value(s: &Setting, text: &str) -> Option<f64> {
    let key = output_size_alias(text);
    s.choices
        .iter()
        .find(|c| c.text.eq_ignore_ascii_case(key))
        .map(|c| c.value)
}

fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    let lookup = if matches!(s.target, Target::OutputSize { .. }) {
        output_size_alias(value)
    } else {
        value
    };
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(lookup))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

fn thin_light_free() -> bool {
    static FREE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FREE.get_or_init(|| std::env::var("LEILA_THIN_LIGHT_ABOVE_RETAIL").is_ok_and(|v| v.trim() == "1"))
}

fn held_value(key: &str, written: f64, title: Option<f64>, free: bool) -> f64 {
    if key == "alpha_transmission"
        && !free
        && let Some(title) = title
        && written > title
    {
        return title;
    }
    written
}

fn rt_choice(def: &Setting, raw: &str) -> Option<f64> {
    parse(def, raw.trim()).flatten().map(|i| def.choices[i].value)
}

fn switch_on(var: &str) -> bool {
    std::env::var(var).is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
    })
}

fn rt_safe_levels() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch_on("LEILA_RT_SAFE_LEVELS"))
}

fn rt_safe_guides() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch_on("LEILA_RT_SAFE_GUIDES"))
}

fn rr_hit_guide(hit_distance: bool, skip_spatial: bool, safe_guides: bool) -> bool {
    hit_distance && !(safe_guides && skip_spatial)
}

static RT_LOCAL_BOOT: AtomicU32 = AtomicU32::new(0);

fn rt_local_booted_off() -> bool {
    RT_LOCAL_BOOT.load(Ordering::Relaxed) == 1
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SafeLimits {
    levels: bool,
    sun_free: bool,
    soft_free: bool,
    local_free: bool,
    gi_free: bool,
}

impl SafeLimits {
    fn from_env() -> Self {
        let levels = rt_safe_levels();
        Self {
            levels,
            sun_free: levels && switch_on("LEILA_RT_SUN_ABOVE_LOW"),
            soft_free: levels && switch_on("LEILA_SOFT_SHADOWS_ABOVE_LOW"),
            local_free: levels && switch_on("LEILA_RT_LOCAL_SHADOWS_ABOVE_RETAIL"),
            gi_free: levels && switch_on("LEILA_RT_GI_ULTRA"),
        }
    }

    fn limit(&self, key: &str, written: Option<f64>, title: Option<f64>) -> Option<f64> {
        if !self.levels {
            return written;
        }
        match key {
            "rt_directional_shadows" if !self.sun_free && written.or(title).is_some_and(|v| v > 0.0) => Some(0.0),
            "shadow_soft_shadows" if !self.soft_free && written.or(title).is_some_and(|v| v > 0.0) => Some(0.0),
            "rt_local_shadows" if !self.local_free => match (written, title) {
                (Some(w), Some(t)) if w > t => Some(t),
                _ => written,
            },
            "global_illumination_quality" if !self.gi_free && written.or(title).is_some_and(|v| v >= 3.0) => Some(2.0),
            _ => written,
        }
    }
}

#[cfg(test)]
fn rt_default(key: &str) -> Option<f64> {
    rt_default_with(key, false, false)
}

fn rt_default_with(key: &str, safe_levels: bool, safe_guides: bool) -> Option<f64> {
    if safe_guides && matches!(key, "rr_hit_distance" | "rr_title_reactive") {
        return None;
    }
    match key {
        "ray_reconstruction" | "rr_hit_distance" | "rr_title_reactive" | "rr_short_history"
        | "rt_dynamic_shadows" => Some(1.0),
        "rt_directional_shadows" if safe_levels => None,
        "rt_directional_shadows" => Some(3.0),
        "rt_sample_grid" => Some(75.0),
        _ => None,
    }
}

pub fn start_rt_quality() {
    let guard = state();
    let Some(s) = guard.as_ref() else { return };
    let get = |key: &str| s.opts.iter().find(|o| o.def.key == key).and_then(Opt::written);
    let path_like = get("rt_quality") == Some(1.0);
    let (safe_levels, safe_guides) = (rt_safe_levels(), rt_safe_guides());
    let setting = |key| get(key).or_else(|| if path_like { rt_default_with(key, safe_levels, safe_guides) } else { None });
    let enabled = |key| setting(key) == Some(1.0);
    let skip_spatial = enabled("rr_skip_spatial");
    let asked_hit = enabled("rr_hit_distance");
    let hit_distance = rr_hit_guide(asked_hit, skip_spatial, safe_guides);
    if asked_hit && skip_spatial && safe_guides {
        tracing::info!(
            "RT quality: LEILA_RR_SKIP_SPATIAL bypasses the spatial filter that writes the reflection hit distance; hit distance guide off (LEILA_RT_SAFE_GUIDES)"
        );
    }
    leila_gpu::rr::configure(leila_gpu::rr::Quality {
        short_history: enabled("rr_short_history"),
        skip_spatial,
        hit_distance,
        title_reactive: enabled("rr_title_reactive"),
        path_like,
        model: get("rr_preset").map(|v| v as u32),
        sample_grid: match setting("rt_sample_grid") {
            Some(75.0) => leila_gpu::rr::SampleGrid::ThreeQuarters,
            Some(100.0) => leila_gpu::rr::SampleGrid::Native,
            _ => leila_gpu::rr::SampleGrid::Off,
        },
    });
    if leila_gpu::rr::quality().path_like {
        ours(Target::RayReconstruction, get("ray_reconstruction"));
    }
}

fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env.filter(|var| !extra::is_set_by_menu(var))?;
    env_with(s, var, &|name| std::env::var(name).ok())
}

fn env_with(s: &Setting, var: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<(String, f64)> {
    if matches!(s.target, Target::OutputSize { .. }) {
        for name in ["LEILA_NATIVE_OUTPUT", "LEILA_NATIVE_SIZE", var] {
            let Some(raw) = lookup(name) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_auto_resolution(trimmed) {
                let Some(screen) = screen_size() else {
                    tracing::warn!(
                        "settings: {var}={} - the primary display's size could not be read; left at the title's",
                        trimmed
                    );
                    return None;
                };
                let series_s = leila_gpu::console::current() == leila_gpu::console::Console::SeriesS;
                let Some((w, h)) = auto_output_size(screen, series_s) else {
                    tracing::warn!(
                        "settings: {var}={} - no standard output size fits the {}x{} display; left at the title's",
                        trimmed,
                        screen.0,
                        screen.1
                    );
                    return None;
                };
                leila_core::say!(
                    "resolution     {var}={} on the {}x{} display: {w}x{h} (capped to the console profile's default)",
                    trimmed,
                    screen.0,
                    screen.1
                );
                let key = format!("{w}x{h}");
                return s
                    .choices
                    .iter()
                    .find(|c| c.text.eq_ignore_ascii_case(&key))
                    .map(|c| (trimmed.to_owned(), c.value));
            }
            if let Some(value) = output_size_value(s, trimmed) {
                return Some((trimmed.to_owned(), value));
            }
            tracing::warn!(
                "settings: {name}={trimmed} is not a value this option takes, not used"
            );
        }
        return None;
    }
    let text = lookup(var)?;
    if text.trim().is_empty() {
        return None;
    }
    let value = match s.target {
        Target::UpscalerScale => {
            let t = text.trim();
            s.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.33..=1.0).contains(v)))
        }
        Target::RrPreset | Target::RtOption => rt_choice(s, &text),
        Target::Field { .. } if s.key.starts_with("rt_") => rt_choice(s, &text),
        Target::Field { .. } => text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
            .map(f64::from),
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" => Some(3.0),
            "4" => Some(4.0),
            "5" if s.target == Target::FrameGenerator => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::FrameWarpStrength | Target::FrameWarpLead => {
            text.trim().parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v))
        }
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        Target::Exposure => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (-2.0..=2.0).contains(v)),
        },
        Target::HudPlacement | Target::HudScale | Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        Target::AntiLag2 => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(0.0),
            "1" | "on" | "true" | "yes" => Some(1.0),
            _ => None,
        },
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            "5" => Some(4.0),
            "6" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::OutputSize { .. } => output_size_value(s, text.trim()),
        Target::TextureDetail | Target::FirstPerson => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::NvapiCvv | Target::Foveation | Target::FsrRayRegeneration | Target::SmoothReflections | Target::RayReconstruction | Target::FrameWarp => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(0.0),
            "1" | "on" | "true" | "yes" => Some(1.0),
            "native" if s.target == Target::FrameWarp => Some(2.0),
            _ => None,
        },
        Target::RawReflections => match text.trim() {
            t if t == "1" || t.eq_ignore_ascii_case("arm") => Some(1.0),
            _ => Some(0.0),
        },
        Target::FoveationWidth | Target::FoveationTransition => match text.trim() {
            t if t.eq_ignore_ascii_case("auto") => Some(-1.0),
            t => {
                let range = if s.target == Target::FoveationWidth { 0.3..=0.9 } else { 0.0..=0.25 };
                t.parse::<f64>().ok().filter(|v| range.contains(v))
            }
        },
        Target::FoveationEdge | Target::DrawScale | Target::CrowdDensity | Target::TrafficDensity => {
            s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value)
        }
        Target::DlssNr => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(0.0),
            "1" | "on" | "true" | "yes" => Some(1.0),
            _ => None,
        },
        Target::DlssNrLive { field } => match field {
            4 => match text.trim().to_ascii_lowercase().as_str() {
                "a" | "0" => Some(0.0),
                "b" | "1" => Some(1.0),
                "c" | "2" => Some(2.0),
                _ => None,
            },
            5 => match text.trim().to_ascii_lowercase().as_str() {
                "0" | "off" | "false" | "no" => Some(0.0),
                "1" | "on" | "true" | "yes" => Some(1.0),
                _ => None,
            },
            _ => text.trim().parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        Target::AtStart(_) => match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(-1.0),
            "0" | "off" | "false" | "no" if s.choices.len() == 2 => Some(0.0),
            "1" | "on" | "true" | "yes" if s.choices.len() == 2 => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Language => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
                Some(-1.0)
            } else {
                leila_core::i18n::language_tag(trimmed)
                    .and_then(|tag| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(tag)))
                    .map(|c| c.value)
            }
        }
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

fn ours(target: Target, value: Option<f64>) {
    use leila_gpu::reflex::{self, Mode};
    match target {
        Target::FrameWarp => {
            use leila_gpu::frame_warp::{Mode, ask};
            ask(match value {
                Some(1.0) => Mode::Nvidia,
                Some(2.0) => Mode::Native,
                _ => Mode::Off,
            });
        },
        Target::FrameWarpStrength => leila_gpu::frame_warp::ask_strength(value.unwrap_or(1.0)),
        Target::FrameWarpLead => leila_gpu::frame_warp::ask_lead(value),
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::AntiLag2 => leila_gpu::antilag::set(value == Some(1.0)),
        Target::FrameGeneration => {
            leila_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => leila_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => leila_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::Sharpening => leila_gpu::sharpen::ask(value.unwrap_or(0.0)),
        Target::DlssNr => leila_gpu::nr::ask_enabled(value.map(|v| v >= 0.5)),
        Target::DlssNrLive { field } => leila_gpu::nr::ask(field, value),
        Target::Foveation => leila_gpu::vrs::ask_on(value.is_some_and(|v| v >= 0.5)),
        Target::FoveationWidth => leila_gpu::vrs::ask_width(value.filter(|v| *v > 0.0)),
        Target::FoveationTransition => leila_gpu::vrs::ask_transition(value.filter(|v| *v >= 0.0)),
        Target::FoveationEdge => leila_gpu::vrs::ask_edge(value.map(|v| v as u32)),
        Target::Exposure => leila_gpu::planes::ask_exposure(value.unwrap_or(0.0)),
        Target::HudPlacement => leila_gpu::hud_layout::ask_placement(value.unwrap_or(0.0)),
        Target::HudScale => leila_gpu::hud_layout::ask_scale(value.unwrap_or(1.0)),
        Target::FrameGenerator => leila_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::RtOption | Target::RrPreset => {}
        Target::RawReflections => {}
        Target::RayReconstruction => leila_gpu::rr::ask(value.map(|v| v != 0.0)),
        Target::TextureDetail => {
            let (auto, near) = (value == Some(3.0), value == Some(4.0));
            leila_gpu::cardmem::ask_texture_auto(auto);
            leila_gpu::cardmem::ask_texture_near(near);
            leila_gpu::cardmem::ask_texture_drop(match value {
                Some(_) if near => 1,
                Some(v) if !auto => v as u32,
                _ => 0,
            });
        }
        Target::AtStart(_) => {}
        Target::NvapiCvv => leila_gpu::nvapi::ask(value.is_some_and(|v| v >= 0.5)),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        Target::FsrRayRegeneration => leila_gpu::ray_regen::ask(value.is_some_and(|v| v >= 0.5)),
        Target::SmoothReflections => leila_gpu::smooth_reflections::ask(value.is_some_and(|v| v >= 0.5)),
        Target::Language => {
            const LANG_TAGS: [&str; 12] =
                ["en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru", "it", "pt-PT"];
            let tag = match value {
                Some(v) if v >= 0.0 => LANG_TAGS.get(v as usize).copied(),
                _ => None,
            };
            leila_core::i18n::set_language(tag);
        }
        Target::CrowdDensity => crate::population::ask(crate::population::Who::People, value),
        Target::TrafficDensity => crate::population::ask(crate::population::Who::Vehicles, value),
        Target::Field { .. } | Target::OutputSize { .. } | Target::DrawScale => {}
    }
}

fn display_choice(target: Target, text: &str) -> String {
    if target == Target::Language {
        return leila_core::i18n::language_name(text).unwrap_or(text).to_owned();
    }
    if let Some(name) = game_language_name(text) {
        return name.to_owned();
    }
    if target == Target::FrameGenerator {
        return match text {
            "dlss" => "NVIDIA DLSS",
            "fsr" => "AMD FSR",
            "xess" => "Intel XeSS",
            "ditto" => "DittoSR",
            _ => "MVFG (Leila)",
        }
        .to_owned();
    }
    if target == Target::FrameWarp && text != "off" {
        return leila_core::i18n::text(if text == "on" { "look.warp.nvidia" } else { "look.fg_backend.leila" }).to_owned();
    }
    let key = match text {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "low" => Some("menu.choice.low"),
        "medium" => Some("menu.choice.medium"),
        "high" => Some("menu.choice.high"),
        "ultra" => Some("menu.choice.ultra"),
        "native" => Some("menu.choice.native"),
        "ultra quality" => Some("menu.choice.ultra_quality"),
        "console" => Some("menu.choice.console"),
        "quality" => Some("menu.choice.quality"),
        "balanced" => Some("menu.choice.balanced"),
        "performance" => Some("menu.choice.performance"),
        "ultra performance" => Some("menu.choice.ultra_performance"),
        "boost" => Some("menu.choice.boost"),
        "full" => Some("menu.choice.full"),
        "full up close" => Some("menu.choice.full_up_close"),
        "1 level down" => Some("menu.choice.1_level_down"),
        "2 levels down" => Some("menu.choice.2_levels_down"),
        "auto" => Some("menu.choice.auto"),
        "no limit" => Some("menu.choice.no_limit"),
        _ => None,
    };
    key.map_or_else(|| text.to_owned(), |k| leila_core::i18n::text(k).to_owned())
}

fn cap_chosen(o: &Opt) -> bool {
    o.env.is_none() && o.running.is_some_and(|i| o.def.choices[i].value < 1000.0)
}

fn game_language_name(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "en-US" => "English",
        "de-DE" => "Deutsch",
        "fr-FR" => "Fran\u{e7}ais",
        "es-ES" => "Espa\u{f1}ol (Espa\u{f1}a)",
        "es-MX" => "Espa\u{f1}ol (Latinoam\u{e9}rica)",
        "it-IT" => "Italiano",
        "pt-BR" => "Portugu\u{ea}s (Brasil)",
        "pt-PT" => "Portugu\u{ea}s (Portugal)",
        "pl-PL" => "Polski",
        "ru-RU" => "\u{420}\u{443}\u{441}\u{441}\u{43a}\u{438}\u{439}",
        "ja-JP" => "\u{65e5}\u{672c}\u{8a9e}",
        "ko-KR" => "\u{d55c}\u{ad6d}\u{c5b4}",
        "zh-CN" => "\u{7b80}\u{4f53}\u{4e2d}\u{6587}",
        "zh-TW" => "\u{7e41}\u{9ad4}\u{4e2d}\u{6587}",
        _ => return None,
    })
}

fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => leila_gpu::reflex::status(),
        Target::AntiLag2 => leila_gpu::antilag::status(),
        Target::FrameWarp => leila_gpu::frame_warp::status(),
        Target::FrameWarpStrength | Target::FrameWarpLead => String::new(),
        Target::FrameGeneration => leila_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => leila_gpu::dlss::status(),
        Target::Sharpening => leila_gpu::sharpen::status(),
        Target::DlssNr => leila_gpu::nr::status(),
        Target::DlssNrLive { .. } => String::new(),
        Target::Foveation | Target::FoveationWidth | Target::FoveationTransition | Target::FoveationEdge => {
            leila_gpu::vrs::status()
        }
        Target::Exposure => leila_gpu::planes::exposure_status(),
        Target::HudPlacement | Target::HudScale => String::new(),
        Target::FrameGenerator => leila_gpu::dlssfg::status(),
        Target::RayReconstruction => leila_gpu::rr::status(),
        Target::RawReflections => crate::rr_boot::status(),
        Target::RtOption | Target::RrPreset => String::new(),
        Target::TextureDetail => leila_gpu::cardmem::texture_drop_status(),
        Target::NvapiCvv => leila_gpu::nvapi::status(),
        Target::FsrRayRegeneration => leila_gpu::ray_regen::status(),
        Target::SmoothReflections => leila_gpu::smooth_reflections::status().map(|key| leila_core::i18n::text(key).to_owned()).unwrap_or_default(),
        Target::CrowdDensity => crate::population::status(crate::population::Who::People),
        Target::TrafficDensity => crate::population::status(crate::population::Who::Vehicles),
        Target::Language
        | Target::FirstPerson
        | Target::AtStart(_)
        | Target::Field { .. }
        | Target::OutputSize { .. }
        | Target::DrawScale => String::new(),
    }
}

fn why_not(def: &Setting) -> Option<&'static str> {
    match def.target {
        Target::Foveation | Target::FoveationWidth | Target::FoveationTransition | Target::FoveationEdge
            if !leila_gpu::vrs::offered() =>
        {
            Some("look.why.wide")
        }
        Target::FsrRayRegeneration if !leila_gpu::ray_regen::shown() => Some("look.why.rx9000"),
        Target::AntiLag2 if !leila_gpu::antilag::shown() => Some("look.why.radeon"),
        Target::DlssNr if leila_gpu::dlss::offered() && !leila_gpu::nr::file_found() => Some("look.why.nr_file"),
        Target::RawReflections if !leila_gpu::dlss::rr_available() => Some("look.why.rtx"),
        Target::NvapiCvv if leila_gpu::nvidia_card() && !leila_gpu::full_window_helps() => Some("look.why.small_data"),
        _ => why_not_by_card(def.key, leila_gpu::dlss::offered(), leila_gpu::nvidia_card()),
    }
}

fn why_not_by_card(key: &str, dlss: bool, nvidia: bool) -> Option<&'static str> {
    match key {
        "rt_quality" | "ray_reconstruction" | "rt_sample_grid" if !dlss => Some("look.why.rtx"),
        "reflex" | "nvapi_cvv" if !nvidia => Some("look.why.nvidia"),
        _ if !dlss && (key.starts_with("rr_") || key.starts_with("dlss_nr")) => Some("look.why.rtx"),
        _ => None,
    }
}

pub use extra::{env_chooses, launchers_own, looks_with, set_by_menu, shader_heap_is};

fn menu_path(settings: &Path) -> PathBuf {
    settings.with_file_name("menu_style.ini")
}

fn read_text(path: &Path) -> std::io::Result<String> {
    let text = crate::modules::gameinput::mouse::decode_controls(&std::fs::read(path)?);
    Ok(match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_owned(),
        None => text,
    })
}

fn menu_values(settings: &Path) -> std::collections::BTreeMap<String, String> {
    let text = read_text(&menu_path(settings)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect()
}

pub fn menu_value(settings: &Path, key: &str) -> Option<String> {
    menu_values(settings).remove(key)
}

pub const LAYER_KEYS: &[&str] = &[
    "pipeline_cache_dir",
    "keep_graphics_pipelines",
    "ray_tracing",
    "stream_budget",
    "card_budget",
    "preset",
];

const NO_RT_DEFAULTS: &[(&str, f64)] = &[
    ("rt_directional_shadows", 0.0),
    ("rt_local_shadows", 0.0),
    ("rt_lod_light_shadows", 0.0),
    ("rt_dynamic_shadows", 0.0),
    ("directional_screen_space_shadow_quality", 0.0),
    ("shadow_soft_shadows", 0.0),
    ("directional_shadow_quality", 3.0),
    ("global_illumination_quality", 0.0),
    ("reflection_quality", 0.0),
];

fn ray_tracing_off(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
}

fn no_inline_rt() -> bool {
    leila_gpu::inline_rt_switched_off() || !leila_gpu::host_inline_rt()
}

const RT_LOW_DEFAULTS: &[(&str, f64)] = &[
    ("rt_directional_shadows", 0.0),
    ("rt_local_shadows", 0.0),
    ("rt_lod_light_shadows", 0.0),
    ("rt_dynamic_shadows", 0.0),
    ("global_illumination_quality", 0.0),
    ("reflection_quality", 0.0),
];

fn rt_low_pick(def: &Setting) -> Option<usize> {
    let v = RT_LOW_DEFAULTS.iter().find(|(key, _)| *key == def.key).map(|&(_, v)| v)?;
    def.choices.iter().position(|c| (c.value - v).abs() < 1e-4)
}

fn running_pick(def: &Setting, wanted: Pick, env: bool, rt_low: bool) -> Pick {
    wanted.or_else(|| (rt_low && !env).then(|| rt_low_pick(def)).flatten())
}

pub fn layer_value(settings: &Path, key: &str) -> Option<String> {
    let text = read_text(settings).ok()?;
    let value = layer_value_in(&text, key)?;
    if value.contains('\u{FFFD}') {
        tracing::warn!(
            "settings: {} `{key}` has a byte that is not text in UTF-8 or UTF-16, so it is not used",
            settings.display()
        );
        return None;
    }
    Some(value)
}

fn start_value(text: &str, key: &str) -> Option<f64> {
    let preset = preset::select(std::env::var("LEILA_PRESET").ok().as_deref(), layer_value_in(text, "preset").as_deref())
        .and_then(|name| preset::lookup(&name))
        .map(|(_, rows)| rows)
        .unwrap_or_default();
    let def = SETTINGS.iter().find(|s| s.key == key)?;
    let number = |value: &str| parse(def, value).flatten().map(|i| def.choices[i].value);
    env(def)
        .map(|(_, v)| v)
        .or_else(|| number(&layer_value_in(text, key)?))
        .or_else(|| number(preset.iter().find(|row| row.0 == key)?.1))
}

pub fn start_choice(settings: &Path, key: &str) -> Option<String> {
    let value = start_value(&read_text(settings).unwrap_or_default(), key)?;
    let def = SETTINGS.iter().find(|s| s.key == key)?;
    Some(def.choices.iter().find(|c| (c.value - value).abs() < 1e-4).map_or_else(|| value.to_string(), |c| c.text.to_owned()))
}

pub fn any_ultra(settings: &Path) -> bool {
    let text = read_text(settings).unwrap_or_default();
    SETTINGS.iter().any(|def| {
        def.choices
            .iter()
            .find(|c| c.text == "ultra")
            .is_some_and(|c| start_value(&text, def.key) == Some(c.value))
    })
}

pub const NOT_IN_SAFE_PICTURE: &[&str] = &[
    "async_compute",
    "native_draws",
    "compare",
    "sharp_angles",
    "steady_light",
    "leaf_shadows",
    "closed_shadows",
    "glass",
    "clear_particles",
    "menu_edges",
    "hair_shadows",
    "small_text",
];

pub fn safe_picture() -> bool {
    std::env::var("LEILA_SHADER_REPLACE").is_ok_and(|v| v.trim() == "0")
}

pub fn raw_reflections_at_start(settings: &Path) -> bool {
    let Ok(text) = read_text(settings) else { return false };
    !ray_tracing_off(std::env::var("LEILA_RT").ok().as_deref())
        && !ray_tracing_off(layer_value_in(&text, "ray_tracing").as_deref())
        && raw_reflections_with(&|key| start_value(&text, key))
}

fn raw_reflections_with(value: &dyn Fn(&str) -> Option<f64>) -> bool {
    let on = |key: &str| value(key) == Some(1.0);
    let reconstruction = value("ray_reconstruction").map_or_else(|| on("rt_quality"), |v| v != 0.0);
    on("raw_reflections") && reconstruction && value("upscaler").is_none_or(|v| v == 1.0)
}

fn layer_value_in(text: &str, key: &str) -> Option<String> {
    let file = file::File::parse(text);
    let mut value = None;
    for e in file.entries() {
        if e.key == key {
            value = Some(e.value.to_owned());
        }
    }
    value
}

#[cfg(test)]
mod layer_tests {
    use super::{LAYER_KEYS, SETTINGS, file, layer_value, layer_value_in, menu_value};

    #[test]
    fn a_layer_key_is_read_as_written_whatever_its_section() {
        let text = "[picture]\nresolution = default\n\n[layer]\npipeline_cache_dir = D:\\leila cache\\pipelines ; mine\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some(r"D:\leila cache\pipelines"));
    }

    #[test]
    fn the_last_line_of_a_layer_key_counts_and_a_missing_key_is_none() {
        let text = "pipeline_cache_dir = D:\\a\npipeline_cache_dir = default\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some("default"));
        assert_eq!(layer_value_in("[picture]\n", "pipeline_cache_dir"), None);
    }

    #[test]
    fn a_settings_file_that_is_not_utf8_is_read() {
        let dir = std::env::temp_dir().join(format!("leila-settings-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let settings = dir.join("settings.ini");
        let utf16 = |text: &str| {
            let mut bytes = vec![0xFF, 0xFE];
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            bytes
        };

        let text = "keep_graphics_pipelines = 0\r\npipeline_cache_dir = D:\\cache\r\n";
        std::fs::write(&settings, utf16(text)).unwrap();
        let from_utf16 = (
            layer_value(&settings, "keep_graphics_pipelines"),
            layer_value(&settings, "pipeline_cache_dir"),
        );

        std::fs::write(&settings, b"; r\xE9glages\npipeline_cache_dir = D:\\cache\n").unwrap();
        let beside_a_code_page_comment = layer_value(&settings, "pipeline_cache_dir");

        std::fs::write(&settings, b"pipeline_cache_dir = D:\\cach\xE9\n").unwrap();
        let a_code_page_path = layer_value(&settings, "pipeline_cache_dir");

        std::fs::write(dir.join("menu_style.ini"), utf16("console = series-s\n")).unwrap();
        let menu = menu_value(&settings, "console");

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_utf16, (Some("0".to_owned()), Some(r"D:\cache".to_owned())));
        assert_eq!(beside_a_code_page_comment.as_deref(), Some(r"D:\cache"));
        assert_eq!(a_code_page_path, None);
        assert_eq!(menu.as_deref(), Some("series-s"));
    }

    #[test]
    fn layer_keys_are_no_menu_options_and_the_default_file_has_each() {
        let text = file::default_text();
        for key in LAYER_KEYS {
            assert!(SETTINGS.iter().all(|s| s.key != *key), "{key} is also an option");
            assert_eq!(layer_value_in(&text, key).as_deref(), Some("default"), "{key}");
        }
    }

    #[test]
    fn the_defaults_without_ray_tracing_are_options_and_their_values() {
        for &(key, value) in super::NO_RT_DEFAULTS {
            let s = SETTINGS.iter().find(|s| s.key == key).unwrap_or_else(|| panic!("{key} is no option"));
            assert!(s.choices.iter().any(|c| c.value == value), "{key}: {value} is not one of its values");
        }
    }

    #[test]
    fn ray_tracing_is_turned_off_by_off_only() {
        for (text, off) in [
            ("ray_tracing = off\n", true),
            ("ray_tracing = OFF ; old card\n", true),
            ("ray_tracing = 0\n", true),
            ("ray_tracing = default\n", false),
            ("ray_tracing = auto\n", false),
            ("[picture]\n", false),
        ] {
            assert_eq!(
                super::ray_tracing_off(super::layer_value_in(text, "ray_tracing").as_deref()),
                off,
                "{text}"
            );
        }
    }
}

pub fn chosen_console(settings: &Path) -> Option<bool> {
    match menu_value(settings, "console")?.as_str() {
        "series-s" => Some(true),
        "series-x" => Some(false),
        _ => None,
    }
}

static CONSOLE_FROM_COMMAND_LINE: AtomicBool = AtomicBool::new(false);

pub fn console_from_command_line(given: bool) {
    CONSOLE_FROM_COMMAND_LINE.store(given, Ordering::Relaxed);
}

fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

pub fn requested_resolution() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    for o in &s.opts {
        if matches!(o.def.target, Target::OutputSize { .. }) {
            let val = o
                .env
                .as_ref()
                .map(|(_, v)| *v)
                .or_else(|| o.running.map(|i| o.def.choices[i].value));
            if let Some(v) = val {
                return Some(size_of(v));
            }
        }
    }
    None
}

pub fn write_waiting_import(settings: &Path) {
    share::write_waiting(settings);
}

pub fn start_text(key: &str) -> Option<String> {
    let guard = state();
    let o = guard.as_ref()?.opts.iter().find(|o| o.def.key == key)?;
    let v = o.written()?;
    Some(match o.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
        Some(c) => c.text.to_owned(),
        None => "auto".to_owned(),
    })
}

pub fn start_on(key: &str) -> bool {
    start_text(key).as_deref() == Some("on")
}

pub fn load(path: PathBuf) {
    load_file(path.clone());
    let applied = state().as_mut().is_some_and(share::apply_pending);
    if applied {
        load_file(path);
    }
}

fn load_file(path: PathBuf) {
    let text = match read_text(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => leila_core::say!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    for (i, line) in text.lines().enumerate() {
        if line.contains('\u{FFFD}') {
            tracing::warn!(
                "settings: {} line {}: a byte that is not text in UTF-8 or UTF-16, read as U+FFFD (a change in the menu saves it that way)",
                path.display(),
                i + 1
            );
        }
    }
    let file = file::File::parse(&text);
    if ray_tracing_off(layer_value_in(&text, "ray_tracing").as_deref()) {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        leila_gpu::turn_off_inline_rt();
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            leila_core::say!("ray tracing    off (settings.ini ray_tracing = off): every ray of the title misses");
        }
    }
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            kept: false,
            title: None,
            env: env(def),
            host: None,
        })
        .collect();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        if LAYER_KEYS.contains(&e.key) {
            continue;
        }
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let env_preset = std::env::var("LEILA_PRESET").ok();
    let file_preset = layer_value_in(&text, "preset");
    if let Some(name) = preset::select(env_preset.as_deref(), file_preset.as_deref()) {
        match preset::lookup(&name) {
            Some((canonical, rows)) => {
                let applied = preset::apply(rows, &mut opts);
                leila_core::say!(
                    "settings       preset {canonical}: {}",
                    if applied.is_empty() {
                        "every option it names is set in the file or the environment".to_owned()
                    } else {
                        format!("{} left at default set: {}", applied.len(), applied.join(", "))
                    }
                );
            }
            None => tracing::warn!(
                "settings: `{name}` is not a preset ({}); ignored",
                preset::NAMES.join(", ")
            ),
        }
    }
    let rt_low = leila_core::switch::on("LEILA_RT_LOW");
    if rt_low {
        leila_core::say!(
            "settings       LEILA_RT_LOW=1: the title's ray-traced settings run at their lowest level where the file leaves them at default"
        );
    }
    for o in &mut opts {
        o.running = running_pick(o.def, o.wanted, o.env.is_some(), rt_low);
        if o.def.target != Target::Language || o.written().is_some() {
            ours(o.def.target, o.written());
        }
    }
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    leila_core::say!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.len(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        if let Some(value) = o.written() {
            let (width, height) = size_of(value);
            leila_gpu::set_present_size(width, height);
        }
        let given = match (&o.env, o.running) {
            (Some((_, v)), _) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            (None, Some(i)) => format!("{} from {}", o.def.choices[i].text, path.display()),
            (None, None) => "the title's own, its saved setting".to_owned(),
        };
        leila_core::say!("resolution     the title's output size this run: {given}");
    }
    let menu = menu::Menu::load(&path);
    compared::install(&path);
    *state() = Some(State {
        path,
        file,
        opts,
        menu,
        manager: None,
        live: false,
        applied: false,
    });
    if let Some(s) = state().as_mut() {
        extra::compare_once(s);
    }
    leila_gpu::on_alt_enter(alt_enter_switched);
    #[cfg(windows)]
    {
        leila_gpu::on_presenter_message(Some(
            crate::modules::gameinput::mouse::handle_window_message,
        ));
    }
}

fn alt_enter_switched(borderless: bool) {
    if let Some(s) = state().as_mut() {
        extra::alt_enter_switched(s, borderless);
    }
}

pub fn hooked(manager: &'static SettingsManager, live: bool) {
    LIVE.store(live, Ordering::Relaxed);
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        leila_gpu::on_report(count::report);
    }
}

pub fn live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

pub fn lod_scale_at(at: usize) {
    LOD_SCALE_AT.store(at, Ordering::Relaxed);
}

fn lod_option(key: &str) -> bool {
    key == LOD_KEY
}

fn lod_want(want: Option<f64>) {
    LOD_WANT.store(want.map_or(0, |v| (v as f32).to_bits()), Ordering::Relaxed);
}

fn note_lod(o: &Opt) {
    if lod_option(o.def.key) {
        lod_want(o.written());
    }
}

const DRAW_KEYS: [&str; 3] = [LOD_KEY, "grass_lod", "small_cull_threshold"];

fn draw_scaled(key: &str, base: f64, scale: f64) -> f64 {
    const LEAST: f64 = 0.25;
    const MOST: f64 = 4.0;
    if key == "small_cull_threshold" {
        (base / scale).min(MOST.max(base))
    } else {
        (base * scale).max(LEAST.min(base))
    }
}

struct DrawScale {
    put: [Option<(u32, u32)>; DRAW_KEYS.len()],
    used: bool,
}

impl DrawScale {
    const NEW: DrawScale = DrawScale { put: [None; DRAW_KEYS.len()], used: false };

    fn target(key: &str) -> Option<Target> {
        SETTINGS.iter().find(|d| d.key == key).map(|d| d.target)
    }

    unsafe fn undo(&self, block: *mut u8) {
        for (key, put_in) in DRAW_KEYS.iter().zip(self.put) {
            let (Some((base, scaled)), Some(target)) = (put_in, Self::target(key)) else { continue };
            unsafe {
                if get(block, target).is_some_and(|v| (v as f32).to_bits() == scaled) {
                    put(block, target, f64::from(f32::from_bits(base)));
                }
            }
        }
    }

    unsafe fn apply(&mut self, block: *mut u8, scale: f64) -> Option<f64> {
        let on = scale < 1.0;
        self.used |= on;
        if !self.used {
            return None;
        }
        let mut hold = None;
        for (key, put_in) in DRAW_KEYS.iter().zip(&mut self.put) {
            let Some(target) = Self::target(key) else { continue };
            let Some(base) = (unsafe { get(block, target) }) else { continue };
            let v = if on { draw_scaled(key, base, scale) } else { base };
            *put_in = on.then(|| ((base as f32).to_bits(), (v as f32).to_bits()));
            if on {
                unsafe { put(block, target, v) };
            }
            if lod_option(key) {
                hold = Some(v);
            }
        }
        hold
    }
}

fn draw_scale(opts: &[Opt]) -> f64 {
    opts.iter().find(|o| o.def.target == Target::DrawScale).and_then(Opt::written).unwrap_or(1.0)
}

unsafe fn draw_scale_in(block: *mut u8, opts: &[Opt]) {
    let mut draw = DRAW.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = unsafe { draw.apply(block, draw_scale(opts)) } {
        lod_want(Some(v));
    }
}

unsafe fn draw_scale_out(block: *mut u8) {
    unsafe { DRAW.lock().unwrap_or_else(|e| e.into_inner()).undo(block) };
}

fn lod_hold(want: u32, at: usize) -> Option<u32> {
    if want == 0 || at == 0 {
        return None;
    }
    let was = unsafe { (at as *const u32).read_volatile() };
    if was == want {
        return None;
    }
    unsafe { (at as *mut u32).write_volatile(want) };
    Some(was)
}

fn lod_say(said: &AtomicU8) -> bool {
    let n = said.load(Ordering::Relaxed);
    if n >= 16 {
        return false;
    }
    said.store(n + 1, Ordering::Relaxed);
    true
}

pub fn lod_scale_once() {
    let want = LOD_WANT.load(Ordering::Relaxed);
    let Some(was) = lod_hold(want, LOD_SCALE_AT.load(Ordering::Relaxed)) else {
        return;
    };
    if lod_say(&LOD_SAID) {
        tracing::info!(
            "settings: object detail distance put back to {} (the title's LOD start-up stored {})",
            f32::from_bits(want),
            f32::from_bits(was)
        );
    }
}

#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use leila_game::hooks::SettingsManager;

    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::FrameWarp
            | Target::FrameWarpStrength
            | Target::FrameWarpLead
            | Target::Upscaler
            | Target::Sharpening
            | Target::DlssNr
            | Target::DlssNrLive { .. }
            | Target::Foveation
            | Target::FoveationWidth
            | Target::FoveationTransition
            | Target::FoveationEdge
            | Target::HudPlacement
            | Target::HudScale
            | Target::Exposure
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::RayReconstruction
            | Target::RawReflections
            | Target::RtOption
            | Target::RrPreset
            | Target::TextureDetail
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::FsrRayRegeneration
            | Target::SmoothReflections
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::AtStart(_)
            | Target::Language => None,
        }
    }
}

unsafe fn put(block: *mut u8, target: Target, v: f64) {
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
                if (w, h) != (3840, 2160) {
                    write(block, 0x638, Kind::Bool, 1.0);
                    let active = if leila_gpu::hud_layout::virtual_hud() {
                        leila_gpu::hud_layout::active_virtual_size()
                    } else {
                        None
                    };
                    let legacy = legacy_ui_size(active);
                    write(block, 0x63C, Kind::U32, f64::from(legacy.0));
                    write(block, 0x640, Kind::U32, f64::from(legacy.1));
                }
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::FrameWarp
            | Target::FrameWarpStrength
            | Target::FrameWarpLead
            | Target::Upscaler
            | Target::Sharpening
            | Target::DlssNr
            | Target::DlssNrLive { .. }
            | Target::Foveation
            | Target::FoveationWidth
            | Target::FoveationTransition
            | Target::FoveationEdge
            | Target::HudPlacement
            | Target::HudScale
            | Target::Exposure
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::RayReconstruction
            | Target::RawReflections
            | Target::RtOption
            | Target::RrPreset
            | Target::TextureDetail
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::FsrRayRegeneration
            | Target::SmoothReflections
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::AtStart(_)
            | Target::Language => {}
        }
    }
}

pub unsafe fn applying(block: *mut u8) {
    let no_rt = no_inline_rt();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    if first && no_rt {
        let mut given = Vec::new();
        for o in s.opts.iter_mut().filter(|o| o.env.is_none() && o.running.is_none()) {
            if let Some(&(_, v)) = NO_RT_DEFAULTS.iter().find(|(k, _)| *k == o.def.key) {
                o.host = Some(v);
                given.push(format!("{} {}", o.def.key, o.number(v)));
            }
        }
        leila_core::say!(
            "settings       no inline ray tracing on this run: {}",
            if given.is_empty() {
                "every setting for it is set in the file".to_owned()
            } else {
                format!("put in where the file says default: {}", given.join(", "))
            }
        );
    }
    unsafe { draw_scale_out(block) };
    let safe = SafeLimits::from_env();
    let mut ours = Vec::new();
    for o in &mut s.opts {
        note_lod(o);
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        let written = o.written();
        if o.def.key == "frame_rate" {
            let rate = written.unwrap_or(was);
            leila_gpu::frame::set_setting_rate(rate.clamp(0.0, 1000.0) as u32);
        }
        let effective = effective_value(o.def.key, written, Some(was));
        let retail = o.title.unwrap_or(was);
        let title_for = if o.def.key == "rt_local_shadows" { Some(retail) } else { Some(was) };
        let held = safe.limit(o.def.key, effective, title_for);
        if first && o.def.key == "rt_local_shadows" {
            let boot = held.or(title_for).unwrap_or(was);
            RT_LOCAL_BOOT.store(if boot <= 0.0 { 1 } else { 2 }, Ordering::Relaxed);
        }
        match held {
            None => {
                if !safe.levels || first || o.title.is_none() {
                    o.title = Some(was);
                }
            }
            Some(raw) => {
                if first || o.title.is_none() {
                    o.title = Some(was);
                }
                let v = held_value(o.def.key, raw, o.title, thin_light_free());
                if v != raw {
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        leila_core::say!(
                            "settings       {} held at the title's own ({}): above it faces fill with coloured noise (LEILA_THIN_LIGHT_ABOVE_RETAIL=1 lets it run)",
                            o.def.key,
                            o.number(v)
                        )
                    });
                }
                unsafe { put(block, o.def.target, v) };
                if o.def.key == "frame_rate" {
                    leila_gpu::frame::ask_frame_rate(v as u32);
                }
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("LEILA_FRAME_RATE") && o.env.is_some() && was != v {
                    leila_core::say!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (LEILA_FRAME_RATE)"
                    );
                }
            }
        }
    }
    unsafe { draw_scale_in(block, &s.opts) };
    if first && draw_scale(&s.opts) < 1.0 {
        ours.push(format!("draw_scale {}%", (draw_scale(&s.opts) * 100.0).round()));
    }
    for o in s.opts.iter().filter(|o| o.def.key == "frame_rate") {
        if let Some(cap) = unsafe { get(block, o.def.target) } {
            leila_gpu::frame::hold_cap(cap_chosen(o));
            leila_gpu::frame::set_cap(cap as u32);
        }
    }
    if first {
        leila_core::say!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    unsafe { count::entered(manager) };
}

pub unsafe fn asking(manager: usize) {
    unsafe { hand_over(manager) };
    lod_scale_once();
    crate::rr_raw::frame();
    crate::rtultra::frame();
}

fn held_back(o: &Opt, rested: bool) -> bool {
    !rested && o.queued.is_some() && o.def.when == When::Reset
}

unsafe fn hand_over(manager: usize) {
    #[cfg(feature = "diagnostics")]
    count::asked();
    let flipping = leila_gpu::flip::settings_wait();
    if !QUEUED.load(Ordering::Acquire) && !flipping {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    let flipping = flipping && flip::queue(s);
    if !flipping && !QUEUED.load(Ordering::Acquire) {
        return;
    }
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    unsafe { draw_scale_out(block) };
    let mut given = Vec::new();
    let safe = SafeLimits::from_env();
    let rested = leila_gpu::afterreset::rested();
    let mut waits = false;
    for o in &mut s.opts {
        if held_back(o, rested) {
            waits = true;
            continue;
        }
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        note_lod(o);
        if o.def.key == "frame_rate" {
            leila_gpu::frame::hold_cap(cap_chosen(o));
        }
        if o.def.target == Target::DrawScale {
            given.push(format!("{}={}", o.def.key, o.number(o.written().unwrap_or(1.0))));
        } else if o.def.target.in_block() {
            let written = o.written();
            if o.def.key == "frame_rate" {
                let rate = written.or(o.title);
                if let Some(rate) = rate {
                    leila_gpu::frame::set_setting_rate(rate.clamp(0.0, 1000.0) as u32);
                }
            }
            let effective = effective_value(o.def.key, written, o.title);
            if let Some(v) = safe.limit(o.def.key, effective, o.title).or(o.title) {
                let v = held_value(o.def.key, v, o.title, thin_light_free());
                unsafe { put(block, o.def.target, v) };
                if o.def.key == "frame_rate" && effective.is_some() {
                    leila_gpu::frame::ask_frame_rate(v as u32);
                }
                given.push(format!("{}={}", o.def.key, o.number(v)));
            }
        }
    }
    unsafe { draw_scale_in(block, &s.opts) };
    QUEUED.store(waits, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        if flipping {
            flip::report(&given, true);
        }
        return;
    }
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    if flipping {
        flip::report(&given, changed & 1 != 0);
    }
    leila_core::say!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

fn legacy_ui_size(active_virtual: Option<(u32, u32)>) -> (u32, u32) {
    active_virtual.unwrap_or((3840, 2160))
}

fn thread() -> String {
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    use leila_game::settings::{BLOCK_SIZE, Kind, Page, SETTINGS, Setting, Target, When, size_of};

    use super::{
        DRAW_KEYS, DrawScale, draw_scale, draw_scaled, LOD_KEY, LOD_WANT, Opt, Pick, SafeLimits, State, applying, auto_output_size, cap_chosen, env, env_with, file, floor,
        get, held_value, is_auto_resolution, legacy_ui_size, lod_hold, lod_say, menu, note_lod, parse, put,
        rr_hit_guide, rt_default_with, state,
    };

    fn reset_option(wanted: Pick) -> Opt {
        let def = SETTINGS.iter().find(|s| s.key == "water_quality").filter(|s| s.when == When::Reset);
        let def = def.or_else(|| SETTINGS.iter().find(|s| s.when == When::Reset && s.target.in_block())).expect("one is there");
        Opt { def, wanted, running: None, queued: None, kept: false, title: None, env: None, host: None }
    }

    #[test]
    fn a_frame_reset_without_room_waits_for_the_next_start() {
        let mut o = reset_option(Some(0));
        assert_eq!(o.when_with(true, || true), When::Reset);
        assert_eq!(o.when_with(true, || false), When::Start(super::NO_ROOM));
        o.kept = true;
        assert_eq!(o.when_with(true, || true), When::Start(super::NO_ROOM));
        o.running = Some(o.def.choices.len() - 1);
        let rising = o.def.choices[0].value < o.def.choices[o.def.choices.len() - 1].value;
        assert!(rising && o.lowers(Some(0)) && !o.lowers(o.running));
        (o.running, o.title) = (Some(0), Some(-1.0));
        assert!(!o.lowers(Some(1)) && o.lowers(None));
        (o.running, o.title) = (None, None);
        assert!(!o.lowers(Some(0)), "nothing is known of the title's own");
        o.wanted = None;
        assert_eq!(o.when_with(true, || true), When::Reset);
        (o.kept, o.queued) = (false, Some(Some(0)));
        assert_eq!(o.when_with(true, || false), When::Reset);
        o.def = SETTINGS.iter().find(|s| s.when == When::Now && s.target.in_block()).expect("one is there");
        o.queued = None;
        assert_eq!(o.when_with(true, || panic!("asked")), When::Now);
        assert_ne!(super::file::when_localized(When::Start(super::NO_ROOM)), "");
    }

    #[test]
    fn only_changes_that_reset_wait_for_the_last_one() {
        let mut o = reset_option(Some(0));
        assert!(!super::held_back(&o, false));
        o.queued = Some(Some(0));
        assert!(super::held_back(&o, false) && !super::held_back(&o, true));
        o.def = SETTINGS.iter().find(|s| s.when == When::Now && s.target.in_block()).expect("one is there");
        assert!(!super::held_back(&o, false));
    }

    #[test]
    fn alpha_transmission_is_held_at_the_titles_own_unless_freed() {
        assert_eq!(held_value("alpha_transmission", 3.0, Some(2.0), false), 2.0);
        assert_eq!(held_value("alpha_transmission", 3.0, Some(2.0), true), 3.0);
        assert_eq!(held_value("alpha_transmission", 2.0, Some(3.0), false), 2.0);
        assert_eq!(held_value("alpha_transmission", 3.0, None, false), 3.0);
        assert_eq!(held_value("lighting_quality", 3.0, Some(2.0), false), 3.0);
    }

    #[test]
    fn optional_shadow_floors_raise_sun_shadows_and_default_soft_shadows_to_low() {
        assert_eq!(floor("rt_directional_shadows", None, Some(0.0), false, false), None);
        assert_eq!(floor("shadow_soft_shadows", None, Some(2.0), false, false), None);
        assert_eq!(floor("rt_directional_shadows", None, Some(0.0), true, false), Some(1.0));
        assert_eq!(floor("rt_directional_shadows", Some(0.0), Some(0.0), true, false), Some(1.0));
        assert_eq!(floor("rt_directional_shadows", Some(2.0), Some(0.0), true, false), Some(2.0));
        assert_eq!(floor("shadow_soft_shadows", None, Some(2.0), true, false), Some(0.0));
        assert_eq!(floor("shadow_soft_shadows", Some(1.0), Some(2.0), true, false), Some(1.0));
        assert_eq!(floor("shadow_soft_shadows", None, Some(0.0), true, false), None);
    }

    #[test]
    fn optional_vrr_sync_interval_changes_only_the_default_at_a_time() {
        assert_eq!(floor("sync_interval", None, Some(2.0), false, true), Some(1.0));
        assert_eq!(floor("sync_interval", None, Some(2.0), false, false), None);
        assert_eq!(floor("sync_interval", Some(2.0), Some(2.0), false, true), Some(2.0));
        assert_eq!(floor("sync_interval", None, Some(1.0), false, true), None);
        assert_eq!(floor("taa", None, Some(2.0), false, true), None);
    }

    #[test]
    fn output_size_parses_exact_and_shorthand_presets() {
        let res = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let parsed_dims = |raw: &str| {
            parse(res, raw)
                .flatten()
                .map(|idx| size_of(res.choices[idx].value))
        };
        assert_eq!(parsed_dims("2560x1440"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1440p"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1080P"), Some((1920, 1080)));
        assert_eq!(parsed_dims("936p"), Some((1664, 936)));
        assert_eq!(parsed_dims("720p"), Some((1280, 720)));
        assert_eq!(parsed_dims("4k"), Some((3840, 2160)));
        assert_eq!(parsed_dims("2160p"), Some((3840, 2160)));
        assert_eq!(parse(res, "default"), Some(None));
        assert_eq!(parse(res, "800x600"), None);
    }

    #[test]
    fn auto_output_size_matches_the_display_within_the_console_default() {
        assert_eq!(auto_output_size((3840, 2160), false), Some((3840, 2160)));
        assert_eq!(auto_output_size((2560, 1440), false), Some((2560, 1440)));
        assert_eq!(auto_output_size((1920, 1080), false), Some((1920, 1080)));
        assert_eq!(auto_output_size((1366, 768), false), Some((1280, 720)));
        assert_eq!(auto_output_size((3440, 1440), false), Some((2560, 1440)));
        assert_eq!(auto_output_size((1920, 1200), false), Some((1920, 1080)));
        assert_eq!(auto_output_size((3840, 2160), true), Some((1920, 1080)));
        assert_eq!(auto_output_size((1280, 720), true), Some((1280, 720)));
        assert_eq!(auto_output_size((1024, 768), false), None);
        assert!(is_auto_resolution("AUTO") && is_auto_resolution("monitor") && is_auto_resolution("screen"));
        assert!(!is_auto_resolution("auto2") && !is_auto_resolution("1080p"));
    }

    #[test]
    fn an_option_of_another_card_says_what_it_needs() {
        let blocked = |dlss: bool, nvidia: bool| {
            SETTINGS.iter().filter_map(|s| Some((s.key, super::why_not_by_card(s.key, dlss, nvidia)?))).collect::<Vec<_>>()
        };
        assert!(blocked(true, true).is_empty());
        assert_eq!(blocked(true, false), [("reflex", "look.why.nvidia"), ("nvapi_cvv", "look.why.nvidia")]);
        let without = blocked(false, false);
        for key in ["rt_quality", "ray_reconstruction", "rr_preset", "rr_hit_distance", "dlss_nr", "dlss_nr_model"] {
            assert!(without.contains(&(key, "look.why.rtx")), "{key}");
        }
        for key in ["upscaler", "upscaler_mode", "antilag2", "frame_warp", "frame_generation", "global_illumination_quality"] {
            assert!(!without.iter().any(|(k, _)| *k == key), "{key}");
        }
    }

    #[test]
    fn foveation_options_name_the_wide_screen_they_need() {
        if !leila_gpu::vrs::offered() {
            let wide: Vec<_> = SETTINGS.iter().filter(|s| super::why_not(s) == Some("look.why.wide")).map(|s| s.key).collect();
            assert_eq!(wide, ["foveation", "foveation_width", "foveation_transition", "foveation_edge"]);
        }
        let by_key = |key: &str| SETTINGS.iter().find(|s| s.key == key).expect(key);
        assert_eq!(parse(by_key("foveation_edge"), "4x2"), Some(Some(2)));
        assert_eq!(parse(by_key("foveation_width"), "0.6"), Some(Some(2)));
        assert_eq!(parse(by_key("foveation_transition"), "default"), Some(None));
        assert_eq!(parse(by_key("foveation"), "on"), Some(Some(1)));
    }

    #[test]
    fn rt_low_defaults_are_options_at_their_lowest_levels_and_explicit_choices_win() {
        for &(key, value) in super::RT_LOW_DEFAULTS {
            let def = SETTINGS.iter().find(|s| s.key == key).unwrap_or_else(|| panic!("{key} is no option"));
            assert!(def.choices.iter().any(|c| c.value == value), "{key}: {value} is not one of its values");
            assert_eq!(super::rt_low_pick(def), def.choices.iter().position(|c| c.value == value));
        }
        let local = SETTINGS.iter().find(|s| s.key == "rt_local_shadows").unwrap();
        let high = local.choices.iter().position(|c| c.text == "high");
        assert_eq!(super::running_pick(local, high, false, true), high);
        assert_eq!(super::running_pick(local, None, true, true), None);
        assert_eq!(super::running_pick(local, None, false, false), None);
        assert_eq!(super::running_pick(local, None, false, true), super::rt_low_pick(local));
        let other = SETTINGS.iter().find(|s| s.key == "texture_quality").unwrap();
        assert_eq!(super::running_pick(other, None, false, true), None);
    }

    #[test]
    fn rt_environment_is_limited_to_the_menu_choices() {
        let choice = |key: &str, raw: &str| super::rt_choice(SETTINGS.iter().find(|s| s.key == key).unwrap(), raw);
        assert_eq!(choice("rt_quality", " Path-traced-like "), Some(1.0));
        assert_eq!(choice("rt_quality", "1"), Some(1.0));
        assert_eq!(choice("rt_sample_grid", "75%"), Some(75.0));
        assert_eq!(choice("rt_sample_grid", "native"), Some(100.0));
        assert_eq!(choice("rt_sample_grid", "200"), None);
        assert_eq!(choice("rr_preset", "e"), Some(5.0));
        assert_eq!(choice("rr_preset", "M"), None);
        assert_eq!(choice("rt_local_shadows", "0"), Some(0.0));
        assert_eq!(choice("rt_local_shadows", "ultra"), Some(3.0));
        assert_eq!(choice("rt_dynamic_shadows", "3"), None);
        for def in SETTINGS {
            if let Some(v) = super::rt_default(def.key) {
                assert!(def.choices.iter().any(|c| c.value == v), "{}", def.key);
            }
        }
        assert_eq!(super::rt_default("rt_quality"), None);
        assert_eq!(super::rt_default("rr_skip_spatial"), None);
        assert_eq!(super::rt_default("rr_short_history"), Some(1.0));
        assert_eq!(super::rt_default("ray_reconstruction"), Some(1.0));
    }

    #[test]
    fn safe_guides_leave_the_broken_rr_guides_to_explicit_choices() {
        for key in ["rr_hit_distance", "rr_title_reactive"] {
            assert_eq!(rt_default_with(key, false, false), Some(1.0), "{key}");
            assert_eq!(rt_default_with(key, true, false), Some(1.0), "{key}");
            assert_eq!(rt_default_with(key, false, true), None, "{key}");
            assert_eq!(rt_default_with(key, true, true), None, "{key}");
        }
        for key in ["ray_reconstruction", "rr_short_history", "rt_sample_grid", "rt_dynamic_shadows"] {
            assert_eq!(rt_default_with(key, false, true), rt_default_with(key, false, false), "{key}");
        }
        assert!(rr_hit_guide(true, false, true));
        assert!(!rr_hit_guide(true, true, true), "skip_spatial bypasses the filter that writes the distance");
        assert!(rr_hit_guide(true, true, false), "off: the choices run as asked");
        assert!(!rr_hit_guide(false, false, true));
    }

    #[test]
    fn safe_levels_hold_only_the_levels_with_known_artifacts() {
        let off = SafeLimits::default();
        for (key, written, title) in [
            ("rt_directional_shadows", Some(3.0), Some(0.0)),
            ("shadow_soft_shadows", Some(2.0), Some(0.0)),
            ("rt_local_shadows", Some(3.0), Some(0.0)),
            ("global_illumination_quality", Some(3.0), Some(2.0)),
        ] {
            assert_eq!(off.limit(key, written, title), written, "{key} off");
        }
        let safe = SafeLimits { levels: true, ..off };
        assert_eq!(safe.limit("rt_directional_shadows", Some(3.0), Some(0.0)), Some(0.0));
        assert_eq!(safe.limit("rt_directional_shadows", None, Some(2.0)), Some(0.0));
        assert_eq!(safe.limit("rt_directional_shadows", None, Some(0.0)), None);
        assert_eq!(safe.limit("shadow_soft_shadows", Some(2.0), Some(0.0)), Some(0.0));
        assert_eq!(safe.limit("shadow_soft_shadows", None, Some(1.0)), Some(0.0));
        assert_eq!(safe.limit("rt_local_shadows", Some(3.0), Some(0.0)), Some(0.0));
        assert_eq!(safe.limit("rt_local_shadows", Some(2.0), Some(1.0)), Some(1.0));
        assert_eq!(safe.limit("rt_local_shadows", Some(1.0), Some(1.0)), Some(1.0));
        assert_eq!(safe.limit("rt_local_shadows", None, Some(0.0)), None);
        assert_eq!(safe.limit("global_illumination_quality", Some(3.0), Some(2.0)), Some(2.0));
        assert_eq!(safe.limit("global_illumination_quality", None, Some(3.0)), Some(2.0));
        assert_eq!(safe.limit("global_illumination_quality", Some(2.0), Some(2.0)), Some(2.0));
        assert_eq!(safe.limit("reflection_quality", Some(3.0), Some(0.0)), Some(3.0));
        assert_eq!(safe.limit("mirror_quality", Some(3.0), Some(0.0)), Some(3.0));
        assert_eq!(rt_default_with("rt_directional_shadows", true, false), None);
        assert_eq!(rt_default_with("rt_directional_shadows", false, false), Some(3.0));
        let free = SafeLimits { levels: true, sun_free: true, soft_free: true, local_free: true, gi_free: true };
        for (key, written) in [
            ("rt_directional_shadows", Some(3.0)),
            ("shadow_soft_shadows", Some(2.0)),
            ("rt_local_shadows", Some(3.0)),
            ("global_illumination_quality", Some(3.0)),
        ] {
            assert_eq!(free.limit(key, written, Some(0.0)), written, "{key} freed");
        }
    }

    #[test]
    fn local_shadows_boot_state_is_only_off_or_on() {
        super::RT_LOCAL_BOOT.store(0, Ordering::Relaxed);
        assert!(!super::rt_local_booted_off(), "not applied yet");
        super::RT_LOCAL_BOOT.store(1, Ordering::Relaxed);
        assert!(super::rt_local_booted_off());
        super::RT_LOCAL_BOOT.store(2, Ordering::Relaxed);
        assert!(!super::rt_local_booted_off());
        super::RT_LOCAL_BOOT.store(0, Ordering::Relaxed);
    }

    #[test]
    fn frame_warp_is_a_separate_live_opt_in() {
        let def = SETTINGS.iter().find(|s| s.key == "frame_warp").unwrap();
        assert_eq!(def.target, Target::FrameWarp);
        assert_eq!(def.env, Some("LEILA_FRAME_WARP"));
        assert!(!def.target.in_block());
        assert_eq!(def.target.layer_default(), Some("off"));
        assert!(matches!(def.when, super::When::Now));
        for (text, value) in [("off", 0.0), ("0", 0.0), ("on", 1.0), ("1", 1.0), ("native", 2.0)] {
            assert_eq!(parse(def, text).flatten().map(|idx| def.choices[idx].value), Some(value));
        }
        assert_eq!(parse(def, "default"), Some(None));
        assert_eq!(parse(def, "boost"), None);
    }

    #[test]
    fn frame_warp_tuning_has_live_choices_and_can_restore_defaults() {
        for (key, target, variable) in [
            ("frame_warp_strength", Target::FrameWarpStrength, "LEILA_FRAME_WARP_STRENGTH"),
            ("frame_warp_lead", Target::FrameWarpLead, "LEILA_FRAME_WARP_LEAD"),
        ] {
            let def = SETTINGS.iter().find(|s| s.key == key).unwrap();
            assert_eq!(def.target, target);
            assert_eq!(def.env, Some(variable));
            assert!(matches!(def.when, super::When::Now));
            assert!(!def.target.in_block());
            assert_eq!(parse(def, "default"), Some(None));
            for value in ["0", "0.25", "0.5", "1.0"] {
                assert!(parse(def, value).flatten().is_some());
            }
        }
    }

    #[test]
    fn ray_reconstruction_setting_parses_on_and_off() {
        let def = SETTINGS
            .iter()
            .find(|s| s.target == Target::RayReconstruction)
            .expect("ray reconstruction setting exists");
        assert_eq!(def.key, "ray_reconstruction");
        assert_eq!(def.env, Some("LEILA_RAY_RECONSTRUCTION"));
        assert!(!Target::RayReconstruction.in_block());
        assert_eq!(Target::RayReconstruction.layer_default(), Some("off"));
        let value = |raw: &str| parse(def, raw).flatten().map(|idx| def.choices[idx].value);
        assert_eq!(value("on"), Some(1.0));
        assert_eq!(value("off"), Some(0.0));
        assert_eq!(value("ON"), Some(1.0));
        assert_eq!(value("maybe"), None);
    }

    #[test]
    fn raw_reflections_are_an_option_for_the_next_start_and_off_by_default() {
        let def = SETTINGS.iter().find(|s| s.target == Target::RawReflections).expect("raw reflections setting exists");
        assert_eq!(def.key, "raw_reflections");
        assert_eq!(def.env, Some("LEILA_RR_RAW"));
        assert!(matches!(def.when, super::When::Start(_)));
        assert!(!Target::RawReflections.in_block());
        assert_eq!(Target::RawReflections.layer_default(), Some("off"));
        assert_eq!(super::rt_default("raw_reflections"), None);
        let value = |raw: &str| parse(def, raw).flatten().map(|idx| def.choices[idx].value);
        assert_eq!((value("on"), value("off"), value("maybe")), (Some(1.0), Some(0.0), None));
        let env = |raw: &str| super::env_with(def, "LEILA_RR_RAW", &|_| Some(raw.to_owned())).map(|e| e.1);
        for (raw, wanted) in [("1", Some(1.0)), ("arm", Some(1.0)), ("0", Some(0.0)), ("on", Some(0.0)), (" ", None)] {
            assert_eq!(env(raw), wanted, "{raw:?}");
        }
    }

    #[test]
    fn raw_reflections_start_only_with_ray_reconstruction_and_dlss() {
        let asked = |set: &[(&str, f64)]| {
            super::raw_reflections_with(&|key| set.iter().find(|(k, _)| *k == key).map(|&(_, v)| v))
        };
        let (raw, rr) = (("raw_reflections", 1.0), ("ray_reconstruction", 1.0));
        assert!(asked(&[raw, rr]));
        assert!(asked(&[raw, rr, ("upscaler", 1.0)]));
        assert!(asked(&[raw, ("rt_quality", 1.0)]), "the preset has Ray Reconstruction on");
        assert!(!asked(&[]));
        assert!(!asked(&[rr]));
        assert!(!asked(&[raw]));
        assert!(!asked(&[("raw_reflections", 0.0), rr]));
        assert!(!asked(&[raw, ("ray_reconstruction", 0.0), ("rt_quality", 1.0)]));
        for other in [0.0, 2.0, 3.0, 4.0] {
            assert!(!asked(&[raw, rr, ("upscaler", other)]), "upscaler {other}");
        }
    }

    #[test]
    fn dlss_nr_settings_parse_their_choices_and_defaults() {
        let by_key = |key: &str| SETTINGS.iter().find(|s| s.key == key).expect(key);
        let value = |key: &str, raw: &str| {
            let def = by_key(key);
            parse(def, raw).flatten().map(|i| def.choices[i].value)
        };
        let nr = by_key("dlss_nr");
        assert_eq!(nr.target, Target::DlssNr);
        assert_eq!(nr.env, Some("LEILA_DLSS_NR"));
        assert!(!nr.target.in_block());
        assert_eq!(nr.target.layer_default(), Some("off"));
        assert_eq!(value("dlss_nr", "on"), Some(1.0));
        assert_eq!(value("dlss_nr", "off"), Some(0.0));
        for (key, variable, text, number) in [
            ("dlss_nr_intensity", "LEILA_DLSS_NR_INTENSITY", "0.09", 0.09),
            ("dlss_nr_structure", "LEILA_DLSS_NR_STRUCTURE", "0.26", 0.26),
            ("dlss_nr_tone", "LEILA_DLSS_NR_TONE", "0.16", 0.16),
            ("dlss_nr_skin", "LEILA_DLSS_NR_SKIN", "0.18", 0.18),
        ] {
            let def = by_key(key);
            assert_eq!(def.env, Some(variable));
            assert!(matches!(def.target, Target::DlssNrLive { .. }));
            assert_eq!(value(key, text), Some(number));
            assert_eq!(def.target.layer_default(), Some(text));
        }
        assert_eq!(value("dlss_nr_model", "a"), Some(0.0));
        assert_eq!(value("dlss_nr_model", "b"), Some(1.0));
        assert_eq!(value("dlss_nr_model", "c"), Some(2.0));
        assert_eq!(value("dlss_nr_automask", "on"), Some(1.0));
        assert_eq!(value("dlss_nr_automask", "off"), Some(0.0));
        assert_eq!(parse(by_key("dlss_nr_intensity"), "default"), Some(None));
        assert_eq!(by_key("dlss_nr_model").target.layer_default(), Some("C"));
        assert_eq!(by_key("dlss_nr_automask").target.layer_default(), Some("on"));
    }

    #[test]
    fn legacy_ui_size_only_uses_active_virtual_hud() {
        assert_eq!(legacy_ui_size(None), (3840, 2160));
        assert_eq!(legacy_ui_size(Some((5160, 2160))), (5160, 2160));
    }

    #[test]
    fn the_lod_hold_corrects_only_a_differing_value_and_says_it_sixteen_times() {
        let mut cell = 1.0f32.to_bits();
        let at = std::ptr::addr_of_mut!(cell) as usize;
        let read = || unsafe { (at as *const u32).read_volatile() };
        assert_eq!(lod_hold(2.0f32.to_bits(), at), Some(1.0f32.to_bits()));
        assert_eq!(f32::from_bits(read()), 2.0);
        assert_eq!(lod_hold(2.0f32.to_bits(), at), None);
        assert_eq!(lod_hold(0, at), None);
        assert_eq!(f32::from_bits(read()), 2.0);
        assert_eq!(lod_hold(2.0f32.to_bits(), 0), None);
        let said = std::sync::atomic::AtomicU8::new(0);
        for i in 0..16 {
            assert!(lod_say(&said), "line {i}");
        }
        assert_eq!(said.load(Ordering::Relaxed), 16);
        assert!(!lod_say(&said), "sixteen lines a run");
        assert_eq!(said.load(Ordering::Relaxed), 16);
    }

    #[test]
    fn the_lod_hold_follows_an_option_that_exists() {
        let def = SETTINGS.iter().find(|d| d.key == LOD_KEY);
        assert!(def.is_some(), "no option has the LOD hold's key {LOD_KEY:?}");
        let s = lod_setting();
        assert_eq!(s.key, "object_detail_distance");
        assert!(s.target.in_block());
        for text in ["0.5", "0.75", "1"] {
            assert!(s.choices.iter().any(|c| c.text == text), "{text}");
        }
        assert!(SETTINGS.iter().all(|s| s.key != "lod_scale"), "the old key is back as an option");
    }

    #[test]
    fn the_lod_option_key_is_the_one_the_hold_watches() {
        let def = SETTINGS
            .iter()
            .find(|s| super::lod_option(s.key))
            .expect("the LOD option exists under the key the hold watches");
        assert_eq!(def.key, "object_detail_distance");
        assert!(matches!(def.target, Target::Field { at: 0x524, .. }));
        assert!(!super::lod_option("lod_scale"), "the old key is no option's key");
        assert_eq!(leila_game::settings::renamed_key("lod_scale"), Some("object_detail_distance"));
        assert!(SETTINGS.iter().all(|s| s.key != "lod_scale"));
    }

    #[test]
    fn taa_at_default_leaves_the_titles_value_untouched() {
        let taa = SETTINGS
            .iter()
            .find(|s| s.key == "taa")
            .expect("setting exists");
        let values: Vec<f64> = taa.choices.iter().map(|c| c.value).collect();
        assert_eq!(values, [0.0, 1.0, 2.0]);
        const TITLE: f64 = 2.0;
        let apply = |pick: Pick| {
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: vec![Opt {
                    def: taa,
                    wanted: pick,
                    running: pick,
                    queued: None,
                    kept: false,
                    title: None,
                    env: None,
                    host: None,
                }],
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let block = copy.as_mut_ptr().cast::<u8>();
            let after = unsafe {
                put(block, taa.target, TITLE);
                applying(block);
                get(block, taa.target)
            };
            let title = state().take().and_then(|s| s.opts[0].title);
            (after, title)
        };
        assert_eq!(apply(None), (Some(TITLE), Some(TITLE)));
        for (i, c) in taa.choices.iter().enumerate() {
            assert_eq!(apply(Some(i)), (Some(c.value), Some(TITLE)), "taa {}", c.text);
        }
    }

    fn scale_from_env(value: &str) -> Option<(String, f64)> {
        const VAR: &str = "LEILA_TEST_663_UPSCALER_SCALE";
        let def = SETTINGS
            .iter()
            .find(|s| s.target == Target::UpscalerScale)
            .unwrap();
        let s = Setting {
            env: Some(VAR),
            ..*def
        };
        unsafe { std::env::set_var(VAR, value) };
        let got = env(&s);
        unsafe { std::env::remove_var(VAR) };
        got
    }

    fn upscaler_from_env(value: &str) -> Option<(String, f64)> {
        const VAR: &str = "LEILA_TEST_XESS_UPSCALER";
        let def = SETTINGS.iter().find(|s| s.target == Target::Upscaler).unwrap();
        let s = Setting {
            env: Some(VAR),
            ..*def
        };
        unsafe { std::env::set_var(VAR, value) };
        let got = env(&s);
        unsafe { std::env::remove_var(VAR) };
        got
    }

    #[test]
    fn upscaler_env_takes_the_xess_name_and_number() {
        assert_eq!(upscaler_from_env("xess"), Some(("xess".to_owned(), 4.0)));
        assert_eq!(upscaler_from_env("XESS"), Some(("XESS".to_owned(), 4.0)));
        assert_eq!(upscaler_from_env("4"), Some(("4".to_owned(), 4.0)));
        assert_eq!(upscaler_from_env("dittosr"), Some(("dittosr".to_owned(), 3.0)));
        assert_eq!(upscaler_from_env("3"), Some(("3".to_owned(), 3.0)));
        assert_eq!(upscaler_from_env("junk"), None);
    }

    #[test]
    fn a_value_that_cannot_run_is_listed_with_its_reason() {
        let mut opt = super::Opt {
            def: SETTINGS.iter().find(|s| s.key == "frame_generation").unwrap(),
            wanted: None,
            running: None,
            queued: None,
            kept: false,
            title: None,
            env: None,
            host: None,
        };
        assert_eq!(super::picks(&opt).len(), 7);
        assert_eq!(super::bar(&opt, None), None);
        assert_eq!(super::bar(&opt, Some(0)), None);
        assert_eq!(super::bar(&opt, Some(5)), Some("look.why.count_none"));
        opt.wanted = Some(5);
        assert_eq!(super::bar(&opt, Some(5)), None);
        for (which, key) in [(1, "look.why.frames_dlss"), (2, "look.why.frames_fsr"), (4, "look.why.frames_ditto"), (5, "look.why.frames_xess")] {
            assert_eq!(super::why_kind(which), key);
            assert!(leila_core::i18n::lookup(key).is_some(), "{key}");
        }
        use leila_gpu::dlssfg::Generator;
        for kind in [Generator::Dlss, Generator::Fsr, Generator::Mvfg, Generator::Ditto, Generator::Xess] {
            for (added, multi) in [(1, false), (2, false), (3, false), (3, true), (5, true)] {
                assert!(leila_core::i18n::lookup(super::why_count(Some(kind), added, multi)).is_some(), "{kind:?}");
            }
        }
        let fsr = |added, multi| super::why_count(Some(Generator::Fsr), added, multi);
        assert_eq!(fsr(2, false), "look.why.count_fsr_three");
        assert_eq!(fsr(2, true), "look.why.count_fsr_three");
        assert_eq!(fsr(3, false), "look.why.count_fsr_four");
        assert_eq!(fsr(4, true), "look.why.count_fsr");
        for key in ["look.why.timing", "look.why.nvidia_warp", "look.why.warp_frames", "look.why.warp_file", "look.why.nr_file", "look.warp.nvidia", "look.fg_backend.leila"] {
            assert!(leila_core::i18n::lookup(key).is_some(), "{key}");
        }
    }

    fn generator_from_env(value: &str) -> Option<(String, f64)> {
        const VAR: &str = "LEILA_TEST_XESS_FRAME_GENERATOR";
        let def = SETTINGS.iter().find(|s| s.target == Target::FrameGenerator).unwrap();
        let s = Setting {
            env: Some(VAR),
            ..*def
        };
        unsafe { std::env::set_var(VAR, value) };
        let got = env(&s);
        unsafe { std::env::remove_var(VAR) };
        got
    }

    #[test]
    fn frame_generator_env_takes_the_xess_name_and_number() {
        assert_eq!(generator_from_env("xess"), Some(("xess".to_owned(), 5.0)));
        assert_eq!(generator_from_env("5"), Some(("5".to_owned(), 5.0)));
        assert_eq!(generator_from_env("4"), Some(("4".to_owned(), 4.0)));
        assert_eq!(generator_from_env("6"), None);
        assert_eq!(upscaler_from_env("5"), None);
    }

    #[test]
    fn upscaler_scale_env_takes_the_choice_names() {
        assert_eq!(
            scale_from_env("quality"),
            Some(("quality".to_owned(), 2.0 / 3.0))
        );
        assert_eq!(
            scale_from_env(" Ultra Performance "),
            Some(("Ultra Performance".to_owned(), 1.0 / 3.0))
        );
        assert_eq!(scale_from_env("NATIVE"), Some(("NATIVE".to_owned(), 1.0)));
        assert_eq!(scale_from_env("0.75"), Some(("0.75".to_owned(), 0.75)));
        assert_eq!(scale_from_env("0.2"), None);
        assert_eq!(scale_from_env("junk"), None);
        assert_eq!(scale_from_env(""), None);
        assert_eq!(scale_from_env("   "), None);
    }

    fn lod_setting() -> &'static Setting {
        SETTINGS.iter().find(|s| s.key == LOD_KEY).expect("the LOD hold's option exists")
    }

    fn lod_opt(pick: Pick) -> Opt {
        Opt {
            def: lod_setting(),
            wanted: pick,
            running: pick,
            queued: None,
            kept: false,
            title: None,
            env: None,
            host: None,
        }
    }

    #[test]
    fn note_lod_records_the_object_detail_distance_value() {
        struct Restore(u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                LOD_WANT.store(self.0, Ordering::Relaxed);
            }
        }
        let _restore = Restore(LOD_WANT.load(Ordering::Relaxed));
        let s = lod_setting();
        let idx = |text: &str| s.choices.iter().position(|c| c.text == text).unwrap();
        note_lod(&lod_opt(Some(idx("0.75"))));
        assert_eq!(LOD_WANT.load(Ordering::Relaxed), 0.75f32.to_bits());
        note_lod(&lod_opt(Some(idx("1"))));
        assert_eq!(LOD_WANT.load(Ordering::Relaxed), 1.0f32.to_bits());
        note_lod(&lod_opt(None));
        assert_eq!(LOD_WANT.load(Ordering::Relaxed), 0, "default asks for nothing");
        let other: &'static Setting = SETTINGS.iter().find(|s| s.key != LOD_KEY).unwrap();
        note_lod(&Opt {
            def: other,
            wanted: None,
            running: None,
            queued: None,
            kept: false,
            title: None,
            env: None,
            host: None,
        });
        assert_eq!(LOD_WANT.load(Ordering::Relaxed), 0);
    }

    struct Fields(Vec<u128>);

    impl Fields {
        fn new(values: [f64; 3]) -> Fields {
            let mut f = Fields(vec![0u128; BLOCK_SIZE.div_ceil(16)]);
            f.set(values);
            f
        }
        fn block(&mut self) -> *mut u8 {
            self.0.as_mut_ptr().cast()
        }
        fn set(&mut self, values: [f64; 3]) {
            for (key, v) in DRAW_KEYS.iter().zip(values) {
                unsafe { put(self.block(), DrawScale::target(key).unwrap(), v) };
            }
        }
        fn get(&mut self) -> [f32; 3] {
            DRAW_KEYS.map(|key| unsafe { get(self.block(), DrawScale::target(key).unwrap()) }.unwrap() as f32)
        }
        fn round(&mut self, draw: &mut DrawScale, scale: f64, then: impl FnOnce(&mut Fields)) -> Option<f32> {
            unsafe { draw.undo(self.block()) };
            then(self);
            unsafe { draw.apply(self.block(), scale) }.map(|v| v as f32)
        }
    }

    #[test]
    fn draw_scale_arithmetic() {
        assert_eq!(DRAW_KEYS.map(|key| draw_scaled(key, 1.0, 0.5)), [0.5, 0.5, 2.0]);
        assert_eq!(draw_scaled(LOD_KEY, 2.0, 0.75), 1.5);
        assert_eq!(draw_scaled("grass_lod", 0.25, 0.5), 0.25);
        assert_eq!(draw_scaled("grass_lod", 0.1, 0.5), 0.1);
        assert_eq!(draw_scaled("small_cull_threshold", 4.0, 0.5), 4.0);
        assert_eq!(draw_scaled("small_cull_threshold", 8.0, 0.5), 8.0);
        assert_eq!(draw_scaled("small_cull_threshold", 0.0, 0.5), 0.0);
        for def in DRAW_KEYS.map(|key| SETTINGS.iter().find(|d| d.key == key).unwrap()) {
            assert!(matches!(def.target, Target::Field { kind: Kind::F32, .. }), "{}", def.key);
        }
    }

    #[test]
    fn draw_scale_is_never_applied_twice_and_goes_back_exactly() {
        let own = [1.0, f64::from(0.8f32), 1.0];
        let bits = |v: [f32; 3]| v.map(f32::to_bits);
        let (mut draw, mut f) = (DrawScale::NEW, Fields::new(own));
        let untouched = f.0.clone();

        assert_eq!(f.round(&mut draw, 1.0, |_| ()), None);
        assert_eq!((&f.0, draw.used), (&untouched, false));

        for _ in 0..3 {
            assert_eq!(f.round(&mut draw, 0.5, |f| assert_eq!(bits(f.get()), bits(own.map(|v| v as f32)))), Some(0.5));
            assert_eq!(f.get(), [0.5, 0.4, 2.0]);
        }
        assert_eq!(f.round(&mut draw, 0.8, |_| ()), Some(0.8));
        assert_eq!(f.get()[2], 1.25);
        assert_eq!(f.round(&mut draw, 0.5, |f| f.set([2.0, 0.5, 2.0])), Some(1.0));
        assert_eq!(f.get(), [1.0, 0.25, 4.0]);
        f.set([1.5, 0.8, 3.0]);
        assert_eq!(f.round(&mut draw, 0.5, |_| ()), Some(0.75));
        assert_eq!(f.round(&mut draw, 0.5, |f| f.set(own)), Some(0.5));
        for _ in 0..2 {
            assert_eq!(f.round(&mut draw, 1.0, |_| ()), Some(1.0));
            assert_eq!(f.0, untouched);
        }
    }

    #[test]
    fn the_new_settings_default_to_the_titles_own() {
        for (key, count) in [("draw_scale", 6), ("crowd_density", 8), ("traffic_density", 8)] {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            assert_eq!((def.page, def.when, def.choices.len()), (Page::Untested, When::Now, count));
            assert_eq!(def.target.layer_default(), Some("100%"));
            for c in def.choices {
                assert_eq!(c.text, format!("{}%", (c.value * 100.0).round()), "{key}");
            }
            let o = Opt { def, wanted: None, running: None, queued: None, kept: false, title: None, env: None, host: None };
            assert_eq!((o.written(), draw_scale(&[o])), (None, 1.0));
        }
        let def = SETTINGS.iter().find(|d| d.key == "draw_scale").unwrap();
        let half = Opt { def, wanted: Some(0), running: Some(0), queued: None, kept: false, title: None, env: None, host: None };
        assert_eq!(draw_scale(&[half]), 0.5);
    }

    fn resolution_from_env(lookup: &[(&str, Option<&str>)]) -> Option<(String, f64)> {
        let def = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let s = Setting {
            env: Some("LEILA_RESOLUTION"),
            ..*def
        };
        env_with(&s, "LEILA_RESOLUTION", &|name| {
            lookup
                .iter()
                .find(|(n, _)| *n == name)
                .and_then(|(_, v)| v.map(str::to_owned))
        })
    }

    #[test]
    fn a_chosen_frame_rate_limit_is_held_and_no_limit_is_not() {
        let def = SETTINGS.iter().find(|s| s.key == "frame_rate").unwrap();
        let opt = |text: &str, env: Option<(String, f64)>| Opt {
            def,
            wanted: None,
            running: parse(def, text).expect(text),
            queued: None,
            kept: false,
            title: None,
            env,
            host: None,
        };
        for text in ["20", "30", "40", "45", "60", "120", "240"] {
            let o = opt(text, None);
            assert!(cap_chosen(&o), "{text}");
            assert_eq!(o.written(), text.parse().ok());
        }
        assert_eq!(opt("no limit", None).written(), Some(1000.0));
        assert!(!cap_chosen(&opt("no limit", None)));
        assert!(!cap_chosen(&opt("default", None)));
        assert!(!cap_chosen(&opt("45", Some(("45".into(), 45.0)))));
    }

    #[test]
    fn automatic_texture_detail_is_read_from_the_file_and_the_variable() {
        let def = SETTINGS.iter().find(|s| s.key == "texture_detail").unwrap();
        for (text, value) in [("full", 0.0), ("full up close", 4.0), ("1 level down", 1.0), ("2 levels down", 2.0), ("auto", 3.0)] {
            assert_eq!(parse(def, text).flatten().map(|i| def.choices[i].value), Some(value));
            assert_eq!(env_with(def, "LEILA_TEXTURE_DETAIL", &|_| Some(text.to_owned())).map(|(_, v)| v), Some(value));
        }
    }

    #[test]
    fn output_size_env_keeps_its_precedence_for_valid_values() {
        let at = |text: &str| {
            resolution_from_env(&[("LEILA_NATIVE_OUTPUT", Some(text))])
                .expect("LEILA_NATIVE_OUTPUT is used")
                .1
        };
        assert_eq!(
            resolution_from_env(&[
                ("LEILA_NATIVE_OUTPUT", Some("1280x720")),
                ("LEILA_NATIVE_SIZE", Some("2560x1440")),
                ("LEILA_RESOLUTION", Some("1080p")),
            ]),
            Some(("1280x720".to_owned(), at("1280x720")))
        );
        assert_eq!(
            resolution_from_env(&[
                ("LEILA_NATIVE_SIZE", Some("2560x1440")),
                ("LEILA_RESOLUTION", Some("1080p")),
            ]),
            Some(("2560x1440".to_owned(), at("2560x1440")))
        );
        assert_eq!(
            resolution_from_env(&[("LEILA_RESOLUTION", Some("1080p"))]),
            Some(("1080p".to_owned(), at("1080p")))
        );
    }

    #[test]
    fn output_size_env_falls_past_an_invalid_or_blank_value() {
        for bad in ["", "   ", "bogus", "800x600"] {
            assert_eq!(
                resolution_from_env(&[
                    ("LEILA_NATIVE_OUTPUT", Some(bad)),
                    ("LEILA_NATIVE_SIZE", Some("2560x1440")),
                    ("LEILA_RESOLUTION", Some("1080p")),
                ]),
                Some(("2560x1440".to_owned(), at_size(2560, 1440))),
                "LEILA_NATIVE_OUTPUT={bad:?}"
            );
            assert_eq!(
                resolution_from_env(&[
                    ("LEILA_NATIVE_SIZE", Some(bad)),
                    ("LEILA_RESOLUTION", Some(" 720p ")),
                ]),
                Some(("720p".to_owned(), at_size(1280, 720))),
                "LEILA_NATIVE_SIZE={bad:?}"
            );
        }
        assert_eq!(
            resolution_from_env(&[("LEILA_RESOLUTION", Some(" 1440p "))]),
            Some(("1440p".to_owned(), at_size(2560, 1440)))
        );
        assert_eq!(resolution_from_env(&[("LEILA_RESOLUTION", Some(" "))]), None);
    }

    fn at_size(w: u32, h: u32) -> f64 {
        leila_game::settings::size(w, h)
    }

    #[test]
    fn antilag2_takes_its_two_values_by_text_or_number() {
        let def = SETTINGS.iter().find(|s| s.key == "antilag2").expect("the anti-lag option");
        assert_eq!(def.target, Target::AntiLag2);
        assert_eq!(def.env, Some("LEILA_ANTILAG2"));
        assert!(!def.target.in_block());
        assert_eq!(def.target.layer_default(), Some("off"));
        assert!(matches!(def.when, super::When::Now));
        let value = |raw: &str| parse(def, raw).flatten().map(|idx| def.choices[idx].value);
        assert_eq!(value("off"), Some(0.0));
        assert_eq!(value("on"), Some(1.0));
        assert_eq!(value("ON"), Some(1.0));
        assert_eq!(value("0"), Some(0.0));
        assert_eq!(value("1"), Some(1.0));
        assert_eq!(value("boost"), None);
        assert_eq!(value("default"), None);

        const VAR: &str = "LEILA_TEST_ANTILAG2_ENV";
        let s = Setting { env: Some(VAR), ..*def };
        let from_env = |raw: &str| {
            unsafe { std::env::set_var(VAR, raw) };
            let got = env(&s);
            unsafe { std::env::remove_var(VAR) };
            got.map(|(_, v)| v)
        };
        for raw in ["1", "on", "true", "yes"] {
            assert_eq!(from_env(raw), Some(1.0), "{raw}");
        }
        for raw in ["0", "off", "false", "no"] {
            assert_eq!(from_env(raw), Some(0.0), "{raw}");
        }
        assert_eq!(from_env("boost"), None);
    }
}
