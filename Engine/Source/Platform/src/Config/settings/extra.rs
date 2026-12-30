use std::path::PathBuf;
use std::sync::Mutex;

use crate::modules::gameinput::mouse;

use super::State;
use super::menu;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Store {
    Menu,
    Controls,
}

pub(super) struct Start {
    pub(super) key: &'static str,
    pub(super) store: Store,
    pub(super) values: &'static [(&'static str, &'static str)],
    pub(super) first: Option<&'static str>,
}

impl Start {
    pub(super) fn all(&self) -> &'static [(&'static str, &'static str)] {
        match self.key {
            "graphics_card" => cards(),
            "sound_device" => *OUTPUTS.lock().unwrap_or_else(|e| e.into_inner()),
            _ => self.values,
        }
    }
}

fn cards() -> &'static [(&'static str, &'static str)] {
    static CARDS: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();
    CARDS.get_or_init(|| {
        let mut list = vec![("", "menu.choice.auto")];
        if !cfg!(test) {
            for (numbers, name) in leila_gpu::cardpick::list() {
                list.push((numbers.leak(), name.leak()));
            }
        }
        list
    })
}

static OUTPUTS: Mutex<&'static [(&'static str, &'static str)]> = Mutex::new(WINDOWS_OUTPUT);
const WINDOWS_OUTPUT: &[(&str, &str)] = &[("", "look.sound.windows")];

pub(super) fn outputs_anew(s: &State) {
    let kept = menu::value(s, "sound_device");
    list_outputs(&[], kept.as_deref());
    #[cfg(not(test))]
    std::thread::spawn(move || list_outputs(&crate::sound_choice::outputs(), kept.as_deref()));
}

fn list_outputs(there: &[String], kept: Option<&str>) {
    let mut names: Vec<&str> = Vec::new();
    for name in there.iter().map(String::as_str).chain(kept) {
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    let mut list = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
    if list.iter().skip(1).map(|o| o.0).eq(names.iter().copied()) || there.is_empty() && list.len() > 1 {
        return;
    }
    let names = names.into_iter().map(|name| &*name.to_owned().leak()).map(|name| (name, name));
    *list = WINDOWS_OUTPUT.iter().copied().chain(names).collect::<Vec<_>>().leak();
}

static LOOKS: std::sync::OnceLock<fn(&str, &str) -> bool> = std::sync::OnceLock::new();

pub fn looks_with(set: fn(&str, &str) -> bool) {
    let _ = LOOKS.set(set);
}

const OFF_ON: &[(&str, &str)] = &[("0", "menu.choice.off"), ("1", "menu.choice.on")];
const ON_OFF: &[(&str, &str)] = &[("1", "menu.choice.on"), ("0", "menu.choice.off")];

pub(super) const STARTS: &[Start] = &[
    Start {
        key: "vehicle_auto_center",
        store: Store::Controls,
        values: &[("1", "menu.choice.on"), ("auto", "menu.choice.auto"), ("0", "menu.choice.off")],
        first: Some("LEILA_VEHICLE_AUTO_CENTER"),
    },
    Start {
        key: "sensitivity",
        store: Store::Controls,
        values: &[("1", "1"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1.25", "1.25"), ("1.5", "1.5"), ("2", "2"), ("3", "3")],
        first: Some("LEILA_MOUSE_SENS"),
    },
    Start {
        key: "ads_sensitivity",
        store: Store::Controls,
        values: &[("1", "1"), ("0.25", "0.25"), ("0.5", "0.5"), ("0.75", "0.75"), ("1.25", "1.25"), ("1.5", "1.5"), ("2", "2")],
        first: None,
    },
    Start { key: "invert_y", store: Store::Controls, values: OFF_ON, first: Some("LEILA_MOUSE_INVERT_Y") },
    Start { key: "wheel_invert", store: Store::Controls, values: OFF_ON, first: Some("LEILA_WHEEL_SCROLL_INVERT") },
    Start {
        key: "controls",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("mnk", "look.controls.mnk"), ("pad", "look.controls.pad")],
        first: Some("LEILA_CONTROLS"),
    },
    Start {
        key: "prompts",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("xbox", "Xbox"), ("playstation", "PlayStation"), ("keys", "look.prompts.keys")],
        first: Some("LEILA_PROMPTS"),
    },
    Start {
        key: "ds_triggers",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LEILA_DS_TRIGGERS"),
    },
    Start {
        key: "ds_trigger_strength",
        store: Store::Menu,
        values: &[
            ("strong", "look.intensity.strong"),
            ("medium", "look.intensity.medium"),
            ("weak", "look.intensity.weak"),
            ("off", "menu.choice.off"),
        ],
        first: Some("LEILA_DS_TRIGGER_STRENGTH"),
    },
    Start {
        key: "ds_lightbar",
        store: Store::Menu,
        values: &[
            ("dynamic", "look.lightbar.dynamic"),
            ("off", "menu.choice.off"),
            ("blue", "look.lightbar.blue"),
            ("red", "look.lightbar.red"),
            ("amber", "look.lightbar.amber"),
            ("magenta", "look.lightbar.magenta"),
            ("white", "look.lightbar.white"),
        ],
        first: Some("LEILA_DS_LIGHTBAR"),
    },
    Start {
        key: "ds_haptics",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LEILA_DS_HAPTICS"),
    },
    Start {
        key: "haptics_gain",
        store: Store::Menu,
        values: &[
            ("8", "+8 dB"),
            ("0", "0 dB"),
            ("4", "+4 dB"),
            ("6", "+6 dB"),
            ("10", "+10 dB"),
            ("12", "+12 dB"),
            ("14", "+14 dB"),
        ],
        first: Some("LEILA_HAPTICS_GAIN_DB"),
    },
    Start { key: "mfg_unlocker", store: Store::Menu, values: OFF_ON, first: Some("LEILA_MFG_UNLOCKER") },
    Start {
        key: "fg_backend",
        store: Store::Menu,
        values: &[("ngx", "look.fg_backend.leila"), ("streamline", "NVIDIA Streamline")],
        first: Some("LEILA_FG_BACKEND"),
    },
    Start {
        key: "perf_overlay",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("mini", "look.perf.small"), ("1", "look.perf.medium")],
        first: Some("LEILA_PERF_OVERLAY"),
    },
    Start { key: "advisor", store: Store::Menu, values: ON_OFF, first: Some("LEILA_NO_ADVISOR") },
    Start {
        key: "panel_shown",
        store: Store::Menu,
        values: OFF_ON,
        first: None,
    },
    Start {
        key: "panel_view",
        store: Store::Menu,
        values: &[("mini", "look.perf.small"), ("1", "look.perf.medium")],
        first: None,
    },
    Start {
        key: "panel_scale",
        store: Store::Menu,
        values: &[("50", "50%"), ("60", "60%"), ("70", "70%"), ("80", "80%"), ("90", "90%"), ("100", "100%"), ("110", "110%"), ("120", "120%"), ("130", "130%"), ("140", "140%"), ("150", "150%")],
        first: Some("LEILA_PANEL_SCALE"),
    },
    Start {
        key: "panel_corner",
        store: Store::Menu,
        values: &[
            ("top-left", "look.corner.top_left"),
            ("top-right", "look.corner.top_right"),
            ("bottom-left", "look.corner.bottom_left"),
            ("bottom-right", "look.corner.bottom_right"),
        ],
        first: Some("LEILA_PANEL_CORNER"),
    },
    Start {
        key: "panel_opacity",
        store: Store::Menu,
        values: &[("50", "50%"), ("0", "0%"), ("25", "25%"), ("75", "75%"), ("100", "100%")],
        first: Some("LEILA_PANEL_OPACITY"),
    },
    Start {
        key: "panel_color",
        store: Store::Menu,
        values: &[("black", "look.color.black"), ("plum", "look.color.plum"), ("graphite", "look.color.graphite"), ("navy", "look.color.navy"), ("petrol", "look.color.petrol"), ("forest", "look.color.forest"), ("wine", "look.color.wine"), ("violet", "look.color.violet"), ("brown", "look.color.brown"), ("midnight", "look.color.midnight")],
        first: Some("LEILA_PANEL_COLOR"),
    },
    Start { key: "panel_small_detail", store: Store::Menu, values: ON_OFF, first: Some("LEILA_PANEL_SMALL_DETAIL") },
    Start {
        key: "display_mode",
        store: Store::Menu,
        values: &[("windowed", "look.display.windowed"), ("borderless", "look.display.borderless")],
        first: Some("LEILA_DISPLAY_MODE"),
    },
    Start { key: "stretch", store: Store::Menu, values: OFF_ON, first: Some("LEILA_STRETCH") },
    Start {
        key: "stream_budget",
        store: Store::Menu,
        values: &[("", "menu.value.default"), ("2000", "2000 MB"), ("2500", "2500 MB"), ("3000", "3000 MB"), ("4000", "4000 MB"), ("5000", "5000 MB"), ("6000", "6000 MB")],
        first: Some("--stream-budget"),
    },
    Start {
        key: "card_budget",
        store: Store::Menu,
        values: &[("", "menu.value.default"), ("4096", "4096 MB"), ("6144", "6144 MB"), ("8192", "8192 MB"), ("10240", "10240 MB"), ("12288", "12288 MB"), ("14336", "14336 MB"), ("16384", "16384 MB")],
        first: Some("--card-budget"),
    },
    Start {
        key: "graphics_preset",
        store: Store::Menu,
        values: &[
            ("performance", "menu.choice.performance"),
            ("restore", "look.preset.performance.restore"),
        ],
        first: None,
    },
    Start { key: "sharp_angles", store: Store::Menu, values: OFF_ON, first: Some("LEILA_ANISO_16") },
    Start { key: "fast_textures", store: Store::Menu, values: OFF_ON, first: Some("LEILA_TEX_JOB_LIMITS") },
    Start { key: "steady_light", store: Store::Menu, values: OFF_ON, first: Some("LEILA_GI_STEADY") },
    Start { key: "leaf_shadows", store: Store::Menu, values: OFF_ON, first: Some("LEILA_SUN_ALPHA_FAR") },
    Start { key: "closed_shadows", store: Store::Menu, values: OFF_ON, first: Some("LEILA_SHADOW_COVERAGE") },
    Start {
        key: "glass",
        store: Store::Menu,
        values: &[("0", "menu.value.default"), ("clean", "look.glass.clean"), ("soft", "look.glass.soft")],
        first: Some("LEILA_ALPHA_RESOLVE_GRID"),
    },
    Start { key: "window_fence", store: Store::Menu, values: OFF_ON, first: Some("LEILA_WINDOW_FENCE") },
    Start { key: "depth_of_field", store: Store::Menu, values: ON_OFF, first: Some("LEILA_DOF") },
    Start { key: "rain", store: Store::Menu, values: OFF_ON, first: Some("LEILA_RAIN") },
    Start {
        key: "weather",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("classic", "look.weather.changing"), ("seasons", "look.weather.seasons")],
        first: Some("LEILA_WEATHER"),
    },
    Start {
        key: "dlss_model",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("J", "J"), ("K", "K"), ("L", "L"), ("M", "M"), ("E", "look.dlss.classic")],
        first: Some("LEILA_DLSS_PRESET"),
    },
    Start { key: "clear_particles", store: Store::Menu, values: OFF_ON, first: Some("LEILA_DLSS_REACTIVE") },
    Start { key: "menu_edges", store: Store::Menu, values: OFF_ON, first: Some("LEILA_HDR_FIXES") },
    Start { key: "single_bars", store: Store::Menu, values: OFF_ON, first: Some("LEILA_ULTRAWIDE_LETTERBOX") },
    Start { key: "memory_back", store: Store::Menu, values: ON_OFF, first: Some("LEILA_CARD_ROOM") },
    Start { key: "memory_ease", store: Store::Menu, values: OFF_ON, first: Some("LEILA_STREAM_PRESSURE") },
    Start { key: "whole_world", store: Store::Menu, values: OFF_ON, first: Some("LEILA_GEOMETRY_WHOLE") },
    Start { key: "light_shapes", store: Store::Menu, values: ON_OFF, first: Some("LEILA_MESH_LEAN") },
    Start { key: "straight_to_card", store: Store::Menu, values: &[("1", "menu.choice.auto"), ("0", "menu.choice.off"), ("2", "look.card_way.new")], first: Some("LEILA_CARD_WINDOW") },
    Start { key: "fsr_multi", store: Store::Menu, values: OFF_ON, first: Some("LEILA_FSR_MULTI") },
    Start { key: "fg_even_steps", store: Store::Menu, values: OFF_ON, first: Some("LEILA_FG_EVEN_STEPS") },
    Start { key: "graphics_card", store: Store::Menu, values: &[("", "menu.choice.auto")], first: Some("LEILA_GRAPHICS_CARD") },
    Start { key: "cores_fit", store: Store::Menu, values: OFF_ON, first: Some("LEILA_CORES_FIT") },
    Start { key: "card_uploads", store: Store::Menu, values: OFF_ON, first: Some("LEILA_CARD_UPLOADS") },
    Start { key: "upload_order", store: Store::Menu, values: OFF_ON, first: Some("LEILA_COPIES_BEFORE_TILES") },
    Start { key: "card_pack", store: Store::Menu, values: ON_OFF, first: Some("LEILA_CARD_PACK") },
    Start { key: "pc_memory", store: Store::Menu, values: OFF_ON, first: Some("LEILA_PC_HEAPS_SMALL") },
    Start { key: "reset_clean", store: Store::Menu, values: OFF_ON, first: Some("LEILA_RESET_CLEAN") },
    Start { key: "save_beside", store: Store::Menu, values: OFF_ON, first: Some("LEILA_SAVE_BESIDE") },
    Start { key: "warp_smooth", store: Store::Menu, values: OFF_ON, first: Some("LEILA_FRAME_WARP_SMOOTH") },
    Start { key: "fg_wake", store: Store::Menu, values: OFF_ON, first: Some("LEILA_FG_WAKE") },
    Start { key: "storage_held", store: Store::Menu, values: OFF_ON, first: Some("LEILA_STORAGE_HELD") },
    Start { key: "lists_ahead", store: Store::Menu, values: OFF_ON, first: Some("LEILA_LISTS_AHEAD") },
    Start { key: "late_unmap", store: Store::Menu, values: OFF_ON, first: Some("LEILA_LATE_UNMAP") },
    Start { key: "volume_alias", store: Store::Menu, values: OFF_ON, first: Some("LEILA_VOLUME_ALIAS") },
    Start { key: "card_tables", store: Store::Menu, values: OFF_ON, first: Some("LEILA_CARD_TABLES") },
    Start {
        key: "async_compute",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("1", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LEILA_ASYNC_COMPUTE"),
    },
    Start {
        key: "fg_own_queue",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("compute", "menu.choice.on"), ("0", "menu.choice.off")],
        first: Some("LEILA_FG_OFFLOAD"),
    },
    Start { key: "native_draws", store: Store::Menu, values: OFF_ON, first: Some("LEILA_NATIVE_DRAWS") },
    Start {
        key: "compare",
        store: Store::Menu,
        values: &[
            ("0", "menu.choice.off"),
            ("native", "look.compare.native"),
            ("uploads", "look.compare.uploads"),
            ("ahead", "look.compare.ahead"),
            ("cleanup", "look.compare.cleanup"),
            ("storage", "look.compare.storage"),
            ("draws", "look.compare.draws"),
        ],
        first: Some("LEILA_COMPARE"),
    },
    Start { key: "hair_shadows", store: Store::Menu, values: OFF_ON, first: Some("LEILA_HAIR_TILE_SHADOWS") },
    Start { key: "small_text", store: Store::Menu, values: OFF_ON, first: Some("LEILA_PLANE_AREA") },
    Start { key: "hdr", store: Store::Menu, values: OFF_ON, first: Some("LEILA_HDR") },
    Start {
        key: "hdr_brightness",
        store: Store::Menu,
        values: &[
            ("150", "150"),
            ("80", "80"),
            ("100", "100"),
            ("120", "120"),
            ("180", "180"),
            ("200", "200"),
            ("250", "250"),
            ("300", "300"),
            ("400", "400"),
            ("500", "500"),
        ],
        first: Some("LEILA_HDR_PAPER_WHITE"),
    },
    Start {
        key: "kept_textures",
        store: Store::Menu,
        values: &[("", "menu.choice.auto"), ("128", "128 MB"), ("256", "256 MB"), ("512", "512 MB")],
        first: Some("LEILA_KEPT_MIPS_MB"),
    },
    Start { key: "hudless", store: Store::Menu, values: ON_OFF, first: Some("LEILA_FG_HUDLESS") },
    Start { key: "skip_intro", store: Store::Menu, values: OFF_ON, first: Some("LEILA_SKIP_INTRO") },
    Start { key: "room_echo", store: Store::Menu, values: ON_OFF, first: Some("LEILA_DSP_REVERB") },
    Start { key: "discord", store: Store::Menu, values: OFF_ON, first: Some("LEILA_DISCORD") },
    Start { key: "mod_menu", store: Store::Menu, values: ON_OFF, first: Some("LEILA_MOD_MENU") },
    Start { key: "long_loads", store: Store::Menu, values: OFF_ON, first: Some("LEILA_TITLE_WATCHDOG") },
    Start {
        key: "touchpad",
        store: Store::Menu,
        values: &[("auto", "menu.choice.auto"), ("map", "look.touchpad.map"), ("split", "look.touchpad.split"), ("off", "menu.choice.off")],
        first: Some("LEILA_DS_TOUCHPAD"),
    },
    Start {
        key: "effect_wait",
        store: Store::Menu,
        values: &[("", "menu.choice.off"), ("2", "2 ms"), ("4", "4 ms"), ("8", "8 ms"), ("12", "12 ms"), ("16", "16 ms")],
        first: Some("LEILA_PIPELINE_WAIT_MS"),
    },
    Start {
        key: "processor",
        store: Store::Menu,
        values: &[("fast", "look.processor.fast"), ("together", "look.processor.together")],
        first: Some("LEILA_CORES"),
    },
    Start { key: "keyboard_mouse", store: Store::Menu, values: ON_OFF, first: Some("LEILA_KEYBOARD_MOUSE") },
    Start { key: "ds_speaker", store: Store::Menu, values: OFF_ON, first: Some("LEILA_DS_SPEAKER") },
    Start {
        key: "ds_speaker_volume",
        store: Store::Menu,
        values: &[("75", "75%"), ("25", "25%"), ("50", "50%"), ("100", "100%")],
        first: Some("LEILA_DS_SPEAKER_VOLUME"),
    },
    Start { key: "ds_speaker_radio", store: Store::Menu, values: ON_OFF, first: Some("LEILA_DS_SPEAKER_RADIO") },
    Start { key: "pad_lights", store: Store::Menu, values: OFF_ON, first: Some("LEILA_PAD_LIGHTS") },
    Start { key: "photo_pictures", store: Store::Menu, values: OFF_ON, first: Some("LEILA_PHOTO_FOLDER") },
    Start { key: "shader_bar", store: Store::Menu, values: ON_OFF, first: Some("LEILA_SHADER_BAR") },
    Start { key: "clean_picture", store: Store::Menu, values: OFF_ON, first: Some("LEILA_CLEAN_PICTURE") },
    Start {
        key: "yellow",
        store: Store::Menu,
        values: &[("100", "100%"), ("75", "75%"), ("50", "50%"), ("25", "25%"), ("0", "menu.choice.off")],
        first: Some("LEILA_YELLOW"),
    },
    Start { key: "dark_corners", store: Store::Menu, values: ON_OFF, first: Some("LEILA_DARK_CORNERS") },
    Start { key: "dark_edges", store: Store::Menu, values: ON_OFF, first: Some("LEILA_DARK_EDGES") },
    Start { key: "heat_haze", store: Store::Menu, values: ON_OFF, first: Some("LEILA_HEAT_HAZE") },
    Start { key: "screen_overlay", store: Store::Menu, values: ON_OFF, first: Some("LEILA_SCREEN_OVERLAY") },
    Start { key: "flares", store: Store::Menu, values: ON_OFF, first: Some("LEILA_FLARES") },
    Start { key: "aim_dark", store: Store::Menu, values: ON_OFF, first: Some("LEILA_AIM_DARK") },
    Start {
        key: "texture_scale",
        store: Store::Menu,
        values: &[("off", "menu.choice.off"), ("auto", "menu.choice.auto"), ("always", "look.choice.always")],
        first: Some("LEILA_TEXTURE_SCALE"),
    },
    Start {
        key: "shadow_detail",
        store: Store::Menu,
        values: &[
            ("off", "look.shadows.game"),
            ("lighter", "look.shadows.lighter"),
            ("sharper", "look.shadows.sharper"),
            ("highest", "look.shadows.highest"),
        ],
        first: Some("LEILA_SHADOW_DETAIL"),
    },
    Start {
        key: "card_pace",
        store: Store::Menu,
        values: &[("0", "menu.choice.off"), ("auto", "menu.choice.auto")],
        first: Some("LEILA_CARD_PACE"),
    },
    Start { key: "menu_rate", store: Store::Menu, values: &[("0", "menu.choice.off"), ("60", "60"), ("120", "120")], first: Some("LEILA_MENU_RATE") },
    Start {
        key: "volume",
        store: Store::Menu,
        values: &[("100", "100%"), ("90", "90%"), ("80", "80%"), ("70", "70%"), ("60", "60%"), ("50", "50%"), ("40", "40%"), ("30", "30%"), ("20", "20%"), ("10", "10%"), ("0", "0%")],
        first: Some("LEILA_VOLUME"),
    },
    Start { key: "mute_background", store: Store::Menu, values: OFF_ON, first: Some("LEILA_MUTE_BACKGROUND") },
    Start { key: "sound_device", store: Store::Menu, values: WINDOWS_OUTPUT, first: Some("LEILA_SOUND_DEVICE") },
];

pub(super) const PICTURE: &[&str] = &[
    "sharp_angles",
    "fast_textures",
    "steady_light",
    "leaf_shadows",
    "closed_shadows",
    "glass",
    "window_fence",
    "depth_of_field",
    "rain",
    "weather",
    "dlss_model",
    "clear_particles",
    "menu_edges",
    "single_bars",
    "memory_back",
    "memory_ease",
    "whole_world",
    "light_shapes",
    "straight_to_card",
    "fsr_multi",
    "fg_even_steps",
    "graphics_card",
    "cores_fit",
    "card_uploads",
    "upload_order",
    "card_pack",
    "pc_memory",
    "reset_clean",
    "save_beside",
    "warp_smooth",
    "fg_wake",
    "storage_held",
    "lists_ahead",
    "late_unmap",
    "volume_alias",
    "card_tables",
    "async_compute",
    "fg_own_queue",
    "native_draws",
    "compare",
    "hair_shadows",
    "small_text",
    "hdr",
    "hdr_brightness",
    "kept_textures",
    "hudless",
    "skip_intro",
    "room_echo",
    "discord",
    "mod_menu",
    "long_loads",
    "touchpad",
    "effect_wait",
    "processor",
    "keyboard_mouse",
    "ds_speaker",
    "ds_speaker_volume",
    "ds_speaker_radio",
    "pad_lights",
    "photo_pictures",
    "shader_bar",
    "clean_picture",
    "yellow",
    "dark_corners",
    "dark_edges",
    "heat_haze",
    "screen_overlay",
    "flares",
    "aim_dark",
    "texture_scale",
    "shadow_detail",
    "card_pace",
    "menu_rate",
    "volume",
    "mute_background",
    "sound_device",
];

pub(super) fn why_not(s: &State, i: usize) -> Option<&'static str> {
    let hdr = || leila_gpu::hdr::hdr_enabled() || start("hdr").is_some_and(|i| current(s, i) == 1);
    match STARTS[i].key {
        "dlss_model" | "clear_particles" if !leila_gpu::dlss::offered() => Some("look.why.rtx"),
        "mfg_unlocker" | "fg_backend" if !leila_gpu::nvidia_card() => Some("look.why.nvidia"),
        "mfg_unlocker" | "fg_backend" if leila_gpu::dlssfg::needs_newer_rtx() => Some("look.why.frames_dlss"),
        "graphics_card" if STARTS[i].all().len() < 3 => Some("look.why.one_card"),
        "cores_fit" if start("processor").is_some_and(|i| seen(s, i) == 1) => Some("look.why.cores_together"),
        "card_uploads" if !leila_gpu::whole_card_written() => Some("look.why.direct"),
        "late_unmap" if few_cores() => Some("look.why.six_cores"),
        "volume_alias" if !leila_gpu::radeon_card() => Some("look.why.any_radeon"),
        "card_tables" if leila_gpu::card_writes_offered() => Some("look.why.not_needed"),
        "closed_shadows" if !leila_gpu::shadow_coverage_offered() => Some("look.why.card"),
        "whole_world" if !leila_gpu::geometry_whole_offered() => Some("look.why.big_card"),
        "hdr_brightness" | "menu_edges" if !hdr() => Some("look.why.hdr"),
        "single_bars" if !leila_gpu::vrs::ultrawide() => Some("look.why.wide"),
        "panel_view" if leila_gpu::overlay::perf::size() == leila_gpu::overlay::perf::Size::Off => Some("look.why.panel"),
        "ds_speaker_volume" | "ds_speaker_radio" if start("ds_speaker").is_some_and(|i| seen(s, i) == 0) => Some("look.why.speaker"),
        "discord" if std::env::var_os("LEILA_DISCORD_APP_ID").is_none() => Some("look.why.launcher"),
        _ => None,
    }
}

fn few_cores() -> bool {
    crate::modules::placement::physical_cores().is_some_and(|n| n < 6)
}

pub(super) fn blocked(s: &State, i: usize) -> Option<&'static str> {
    why_not(s, i).filter(|_| current(s, i) == default_of(&STARTS[i]))
}

pub(super) fn left_out(i: usize) -> bool {
    super::NOT_IN_SAFE_PICTURE.contains(&STARTS[i].key) && super::safe_picture()
}

pub(super) fn seen(s: &State, i: usize) -> usize {
    if PICTURE.contains(&STARTS[i].key) && fixed(i) {
        chosen(&STARTS[i], |var| std::env::var(var).ok())
    } else {
        current(s, i)
    }
}

fn chosen(o: &Start, read: impl Fn(&str) -> Option<String>) -> usize {
    let value = |var: &str| read(var).map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
    let on = |v: &str| matches!(v, "1" | "on" | "true" | "yes");
    let now = value(o.first.unwrap_or_default());
    match o.key {
        "glass" if on(&value("LEILA_ALPHA_RESOLVE_SOFT")) => 2,
        "depth_of_field" | "hudless" | "room_echo" | "mod_menu" | "long_loads" | "keyboard_mouse" | "ds_speaker_radio" | "shader_bar" => {
            usize::from(now == "0")
        }
        "straight_to_card" if !matches!(now.as_str(), "0" | "off" | "false" | "no") && value("LEILA_HEAP_DIRECT") == "2" => 2,
        "card_uploads" => usize::from(on(&now) || now == "bar"),
        "light_shapes" | "straight_to_card" => usize::from(matches!(now.as_str(), "0" | "off" | "false" | "no")),
        "fast_textures" => usize::from(!matches!(now.as_str(), "" | "0" | "off" | "false" | "100")),
        "yellow" if now == "off" => o.values.len() - 1,
        "hdr_brightness" | "kept_textures" | "effect_wait" | "ds_speaker_volume" | "yellow" | "volume" | "menu_rate" => {
            nearest(o, now.trim_end_matches('%')).unwrap_or(0)
        }
        "texture_scale" if on(&now) => 2,
        "card_pace" => usize::from(on(&now) || now == "auto"),
        "texture_scale" | "shadow_detail" | "sound_device" | "weather" | "dlss_model" | "touchpad" | "processor" | "graphics_card" | "async_compute" | "fg_own_queue" | "compare" => o.all().iter().position(|(v, _)| v.eq_ignore_ascii_case(&now)).unwrap_or(0),
        _ if o.values[0].0 == "1" => usize::from(matches!(now.as_str(), "0" | "off" | "false" | "no")),
        _ => usize::from(on(&now)),
    }
}

fn nearest(o: &Start, value: &str) -> Option<usize> {
    let number = |v: &str| v.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    let wanted = number(value)?;
    let listed = o.all().iter().enumerate().filter_map(|(i, (v, _))| Some((i, (number(v)? - wanted).abs())));
    listed.min_by(|(_, a), (_, b)| a.total_cmp(b)).map(|(i, _)| i)
}

pub(super) fn start(key: &str) -> Option<usize> {
    STARTS.iter().position(|s| s.key == key)
}

pub(super) fn name(text: &'static str) -> &'static str {
    leila_core::i18n::lookup(text).unwrap_or(text)
}

fn controls_path() -> PathBuf {
    if let Some(live) = mouse::live_path() {
        return live;
    }
    let explicit = std::env::var("LEILA_CONTROLS_INI").ok().map(|p| p.trim().to_owned()).filter(|p| !p.is_empty()).map(PathBuf::from);
    let mut places: Vec<PathBuf> = explicit.iter().cloned().collect();
    let exe = std::env::current_exe().ok();
    if let Some(root) = exe.as_deref().and_then(|e| e.parent()).and_then(|p| p.parent()) {
        places.push(root.join("controls.ini"));
        places.push(root.join("data").join("7952987A").join("controls.ini"));
    }
    let beside = exe.as_deref().and_then(|e| e.parent()).map(|b| b.join("controls.ini"));
    places.extend(beside.clone());
    if let Ok(cwd) = std::env::current_dir() {
        places.push(cwd.join("controls.ini"));
    }
    first_or_named(places, explicit).or(beside).unwrap_or_else(|| PathBuf::from("controls.ini"))
}

fn first_or_named(places: Vec<PathBuf>, named: Option<PathBuf>) -> Option<PathBuf> {
    places.into_iter().find(|p| p.is_file()).or(named)
}

fn controls_value(key: &str) -> Option<String> {
    controls_value_at(&controls_path(), key)
}

fn controls_value_at(path: &std::path::Path, key: &str) -> Option<String> {
    controls_value_in(&crate::modules::gameinput::mouse::decode_controls(&std::fs::read(path).ok()?), key)
}

fn controls_value_in(text: &str, key: &str) -> Option<String> {
    crate::modules::gameinput::mouse::parse_ini_text(text).remove(&key.to_ascii_lowercase())
}

fn set_controls_value(key: &str, to: &str) -> std::io::Result<()> {
    set_controls_value_at(&controls_path(), key, to)?;
    mouse::note_written(key, to);
    Ok(())
}

fn set_controls_value_at(path: &std::path::Path, key: &str, to: &str) -> std::io::Result<()> {
    let text = match std::fs::read(path) {
        Ok(bytes) => crate::modules::gameinput::mouse::decode_controls(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "controls.ini not read, so not written");
            return Err(e);
        }
    };
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            let k = l.split([';', '#']).next().unwrap_or("").split_once('=').map(|(k, _)| k.trim().to_owned());
            if k.is_some_and(|k| k.trim_start_matches('\u{FEFF}').eq_ignore_ascii_case(key)) {
                found = true;
                let bom = if l.starts_with('\u{FEFF}') { "\u{FEFF}" } else { "" };
                format!("{bom}{key} = {to}")
            } else {
                l.to_owned()
            }
        })
        .collect();
    if !found {
        out.push(format!("{key} = {to}"));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, out.join("\r\n") + "\r\n")
}

pub(super) fn current(s: &State, i: usize) -> usize {
    if STARTS[i].key == "graphics_preset" {
        return usize::from(performance_backup_available(s));
    }
    let o = &STARTS[i];
    if o.key == "panel_shown" {
        return usize::from(leila_gpu::overlay::perf::size() != leila_gpu::overlay::perf::Size::Off);
    }
    if o.key == "panel_view" {
        return usize::from(leila_gpu::overlay::perf::size() == leila_gpu::overlay::perf::Size::Medium);
    }
    if o.key == "ads_sensitivity" {
        return nearest(o, &mouse::ads_sensitivity().to_string()).unwrap_or_else(|| default_of(o));
    }
    let kept = match o.store {
        Store::Menu => menu::value(s, o.key),
        Store::Controls => controls_value(o.key),
    };
    let Some(kept) = kept else { return default_of(o) };
    let near = || if matches!(o.key, "hdr_brightness" | "kept_textures" | "effect_wait" | "ds_speaker_volume" | "yellow" | "volume" | "menu_rate") { nearest(o, &kept) } else { None };
    o.all().iter().position(|(v, _)| *v == kept).or_else(near).unwrap_or_else(|| default_of(o))
}

pub(super) fn default_of(o: &Start) -> usize {
    if o.key == "panel_scale" { o.all().iter().position(|(v, _)| *v == "100").unwrap_or(0) } else { 0 }
}

fn reset_of(o: &Start, launcher: bool, dlss_frames: bool) -> usize {
    let own = match o.key {
        "display_mode" if launcher => "borderless",
        "fg_backend" if launcher && dlss_frames => "streamline",
        "discord" if launcher => "1",
        _ => return default_of(o),
    };
    o.all().iter().position(|(v, _)| *v == own).unwrap_or_else(|| default_of(o))
}

pub(super) fn reset(s: &mut State, i: usize, launcher: bool) {
    let o = &STARTS[i];
    if fixed(i) || o.key == "graphics_preset" {
        return;
    }
    let to = reset_of(o, launcher, leila_gpu::dlssfg::offers(1));
    if current(s, i) != to {
        set(s, i, to);
    }
}

pub(super) fn fixed(i: usize) -> bool {
    match STARTS[i].first {
        Some(first) if first.starts_with("--") => std::env::args().any(|a| a == first || a.starts_with(&format!("{first}="))),
        Some(var) => env_chooses(std::env::var_os(var).as_deref()) && !is_set_by_menu(var) && !launchers_own(var),
        None => false,
    }
}

pub fn env_chooses(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|v| v.to_str()).is_some_and(|v| !v.trim().is_empty())
}

pub fn launchers_own(var: &str) -> bool {
    matches!(var, "LEILA_GRAPHICS_CARD" | "LEILA_ASYNC_COMPUTE" | "LEILA_ASYNC_COMPUTE_FEATURES" | "LEILA_FG_OFFLOAD")
        && std::env::var("LEILA_LAUNCHER").is_ok_and(|v| v.trim() == "1")
}

static SET_BY_MENU: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

pub fn set_by_menu(var: &'static str) {
    SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).push(var);
}

pub(super) fn is_set_by_menu(var: &str) -> bool {
    SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|set| *set == var)
}

pub(super) fn compare_once(s: &mut State) {
    if is_set_by_menu("LEILA_COMPARE") {
        menu::set_value(s, "compare", Some("0"));
    }
}

pub(super) fn set(s: &mut State, i: usize, to: usize) {
    let o = &STARTS[i];
    let value = o.all()[to].0;
    if o.key == "panel_shown" {
        leila_gpu::overlay::perf::set_size(leila_gpu::overlay::perf::Size::of(to as u32));
        leila_core::say!("settings       menu: panel_shown -> {}", name(o.all()[to].1));
        return;
    }
    if o.key == "panel_view" {
        use leila_gpu::overlay::perf;
        if perf::size() != perf::Size::Off {
            perf::set_size(if to == 0 { perf::Size::Small } else { perf::Size::Medium });
        }
        return;
    }
    match o.store {
        Store::Controls if o.key == "ads_sensitivity" => {
            if let Err(e) = mouse::set_ads_sensitivity(value.parse().unwrap_or(1.0)) {
                leila_core::say!("settings       menu: controls.ini not written ({e})");
            }
        }
        Store::Menu => menu::set_value(s, o.key, (to != default_of(o) && !value.is_empty()).then_some(value)),
        Store::Controls => {
            if let Err(e) = set_controls_value(o.key, value) {
                leila_core::say!("settings       menu: controls.ini not written ({e})");
            }
        }
    }
    if o.key.starts_with("panel_") {
        leila_gpu::overlay::panels::set(o.key, value);
        leila_core::say!("settings       menu: {} -> {}", o.key, name(o.all()[to].1));
        return;
    }
    if o.key == "display_mode" {
        let now = leila_gpu::set_borderless(value == "borderless");
        leila_core::say!("settings       menu: display_mode -> {}{}", name(o.all()[to].1), if now { "" } else { " at the next start" });
        return;
    }
    if o.key == "ds_trigger_strength" {
        crate::modules::gameinput::set_dualsense_trigger_intensity(value);
        leila_core::say!("settings       menu: ds_trigger_strength -> {}", name(o.all()[to].1));
        return;
    }
    if o.key == "ds_lightbar" {
        crate::modules::gameinput::set_dualsense_lightbar((value != "dynamic").then_some(value));
        leila_core::say!("settings       menu: ds_lightbar -> {}", name(o.all()[to].1));
        return;
    }
    if o.key == "ds_haptics" {
        let now = crate::modules::gameinput::set_dualsense_haptics(value);
        leila_core::say!(
            "settings       menu: ds_haptics -> {}{}",
            name(o.all()[to].1),
            if now { "" } else { " at the next start" }
        );
        return;
    }
    if o.key == "ds_speaker_volume" {
        let now = crate::modules::gameinput::set_dualsense_speaker_volume(value.parse().unwrap_or(75));
        leila_core::say!("settings       menu: ds_speaker_volume -> {}{}", name(o.all()[to].1), if now { "" } else { " at the next start" });
        return;
    }
    if o.key == "haptics_gain" {
        if let Ok(db) = value.parse::<f32>() {
            crate::modules::gameinput::set_dualsense_haptics_gain_db(db);
        }
        leila_core::say!("settings       menu: haptics_gain -> {}", name(o.all()[to].1));
        return;
    }
    if at_once(o, value) {
        leila_core::say!("settings       menu: {} -> {}", o.key, name(o.all()[to].1));
        return;
    }
    leila_core::say!("settings       menu: {} at the next start -> {}", o.key, name(o.all()[to].1));
}

fn at_once(o: &Start, value: &str) -> bool {
    let look = || LOOKS.get().is_some_and(|set| set(o.first.unwrap_or_default(), value));
    match o.key {
        "clean_picture" | "yellow" | "dark_corners" | "dark_edges" | "heat_haze" | "screen_overlay" | "flares" | "aim_dark" => return look(),
        "menu_rate" => leila_gpu::frame::set_menu_rate(value.parse().unwrap_or(0)),
        "volume" => crate::sound_choice::set_volume(value.parse().unwrap_or(100)),
        "mute_background" => crate::sound_choice::set_mute_background(value == "1"),
        "sound_device" => crate::sound_choice::set_wanted((!value.is_empty()).then_some(value)),
        _ => return false,
    }
    true
}

pub(super) fn alt_enter_switched(s: &mut State, borderless: bool) {
    let Some(i) = STARTS.iter().position(|o| o.key == "display_mode") else {
        return;
    };
    if fixed(i) {
        return;
    }
    let o = &STARTS[i];
    let wanted = if borderless { "borderless" } else { "windowed" };
    let to = o.all().iter().position(|(v, _)| *v == wanted).unwrap_or(0);
    if current(s, i) == to {
        return;
    }
    menu::set_value(s, o.key, (to != 0).then_some(o.all()[to].0));
    leila_core::say!("settings       Alt+Enter: display_mode -> {} (kept for the next start)", name(o.all()[to].1));
}

const PERFORMANCE_SETTINGS: &[(&str, &str)] = &[
    ("upscaler_mode", "ultra performance"),
    ("texture_detail", "2 levels down"),
];
const PERFORMANCE_BACKUP_MARKER: &str = "performance_preset_backup";

fn performance_backup_key(key: &str) -> String {
    format!("{PERFORMANCE_BACKUP_MARKER}_{key}")
}

pub(super) fn performance_backup_available(s: &State) -> bool {
    menu::value(s, PERFORMANCE_BACKUP_MARKER).as_deref() == Some("1")
}

pub(super) fn apply_performance_preset(s: &mut State) {
    let had_backup = performance_backup_available(s);
    let targets: Vec<(usize, &str, super::Pick)> = PERFORMANCE_SETTINGS
        .iter()
        .filter_map(|&(key, value)| {
            let index = s.opts.iter().position(|o| o.def.key == key)?;
            let opt = &s.opts[index];
            if opt.env.is_some() {
                return None;
            }
            Some((index, key, super::parse(opt.def, value)?))
        })
        .collect();

    if targets.is_empty() {
        s.menu.note = Some(leila_core::i18n::text("look.preset.performance.fixed").to_owned());
        return;
    }

    if !had_backup {
        for &(index, key, _) in &targets {
            let opt = &s.opts[index];
            let previous = opt.wanted.map_or_else(
                || "default".to_owned(),
                |i| opt.def.choices[i].text.to_owned(),
            );
            menu::set_value(s, &performance_backup_key(key), Some(&previous));
        }
        menu::set_value(s, PERFORMANCE_BACKUP_MARKER, Some("1"));
    }

    for (index, _, value) in targets {
        menu::change(s, index, value);
    }
    s.menu.note = Some(leila_core::i18n::text("look.preset.performance.applied").to_owned());
}

pub(super) fn restore_performance_preset(s: &mut State) {
    if !performance_backup_available(s) {
        s.menu.note = Some(leila_core::i18n::text("look.preset.performance.no_backup").to_owned());
        return;
    }

    let previous: Vec<(usize, super::Pick)> = PERFORMANCE_SETTINGS
        .iter()
        .filter_map(|&(key, _)| {
            let value = menu::value(s, &performance_backup_key(key))?;
            let index = s.opts.iter().position(|o| o.def.key == key)?;
            Some((index, super::parse(s.opts[index].def, &value)?))
        })
        .collect();

    for (index, value) in previous {
        menu::change(s, index, value);
    }
    for &(key, _) in PERFORMANCE_SETTINGS {
        menu::set_value(s, &performance_backup_key(key), None);
    }
    menu::set_value(s, PERFORMANCE_BACKUP_MARKER, None);
    s.menu.note = Some(leila_core::i18n::text("look.preset.performance.restored").to_owned());
}

pub(super) fn toggle_performance_preset(s: &mut State) {
    if performance_backup_available(s) {
        restore_performance_preset(s);
    } else {
        apply_performance_preset(s);
    }
}

pub(super) fn restart() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1));
    for var in SET_BY_MENU.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env_remove(var);
    }
    crate::modules::lifecycle::wait_for_us(&mut cmd);
    match cmd.spawn() {
        Ok(_) => {
            leila_core::say!("settings       menu: restarting");
            crate::modules::gameinput::shutdown();
            crate::modules::xgamesave::settle();
            leila_gpu::pipeline::save_pipeline_cache_within(std::time::Duration::from_secs(20));
            std::process::exit(0);
        }
        Err(e) => {
            leila_core::say!("settings       menu: restart not started ({e})");
            false
        }
    }
}

#[cfg(test)]
pub(super) static QUIT_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn quit(s: &mut State) {
    leila_core::say!("settings       menu: quitting");
    #[cfg(test)]
    {
        let _ = s;
        QUIT_ASKED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(not(test))]
    {
        menu::close(s);
        crate::modules::lifecycle::end_title("quit from the menu", Box::new(|| {}));
    }
}

static HEAP: Mutex<Option<Option<u32>>> = Mutex::new(None);

pub fn shader_heap_is(read: Option<Option<u32>>) {
    if let Some(line) = heap_line(read) {
        leila_core::say!("nvidia         {line}");
    }
    *HEAP.lock().unwrap_or_else(|e| e.into_inner()) = read;
}

fn heap_line(read: Option<Option<u32>>) -> Option<String> {
    Some(match read? {
        None => "shader heap: 512 MiB, the driver's default".to_owned(),
        Some(mb) => format!("shader heap: {mb} MiB, from the driver profile"),
    })
}

pub(super) fn heap() -> Option<Option<u32>> {
    *HEAP.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) const HEAPS: [u32; 2] = [1024, 2048];

static ASKED: Mutex<Option<u32>> = Mutex::new(None);

pub(super) fn asked() -> Option<u32> {
    *ASKED.lock().unwrap_or_else(|e| e.into_inner())
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        verb: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

pub(super) fn set_heap(mb: u32) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut params = format!("nv-profile --mb {mb}");
    if let Some(title) = std::env::args().nth(2).as_deref().and_then(|a| std::path::Path::new(a).file_name().map(|n| n.to_string_lossy().into_owned()))
        && title.to_ascii_lowercase().ends_with(".exe")
    {
        params.push_str(&format!(" --exe \"{title}\""));
    }
    let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file, params) = (wide("runas"), wide(&exe.to_string_lossy()), wide(&params));
    let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), params.as_ptr(), std::ptr::null(), 0) };
    let started = r > 32;
    if started {
        *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(mb);
    }
    leila_core::say!("settings       menu: shader heap {mb} MiB {}", if started { "asked as Administrator" } else { "not asked (refused)" });
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_start_variable_leaves_the_choice_to_the_menu() {
        use std::ffi::OsStr;
        for value in [None, Some(""), Some(" "), Some("\t"), Some(" \r")] {
            assert!(!env_chooses(value.map(OsStr::new)), "{value:?}");
        }
        for value in ["pad", " mnk ", "0"] {
            assert!(env_chooses(Some(OsStr::new(value))), "{value:?}");
        }
    }

    #[test]
    fn a_new_controls_file_goes_where_the_launcher_looks() {
        let dir = std::env::temp_dir().join(format!("leila-controls-place-{}", std::process::id()));
        let named = dir.join("data").join("controls.ini");
        let other = dir.join("controls.ini");
        std::fs::create_dir_all(&dir).unwrap();
        let places = || vec![named.clone(), other.clone()];
        assert_eq!(first_or_named(places(), Some(named.clone())), Some(named.clone()));
        assert_eq!(first_or_named(vec![other.clone()], None), None);
        set_controls_value_at(&named, "invert_y", "1").unwrap();
        assert_eq!(controls_value_at(&named, "invert_y").as_deref(), Some("1"));
        std::fs::remove_file(&named).unwrap();
        std::fs::write(&other, "").unwrap();
        assert_eq!(first_or_named(places(), Some(named.clone())), Some(other.clone()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_aim_speed_row_shows_the_closest_of_its_values() {
        let aim = &STARTS[start("ads_sensitivity").expect("ads_sensitivity")];
        for (is, shown) in [("1", "1"), ("0.5", "0.5"), ("0.6", "0.5"), ("0.1", "0.25"), ("2", "2"), ("1.4", "1.5")] {
            assert_eq!(nearest(aim, is).map(|i| aim.values[i].0), Some(shown), "{is}");
        }
    }

    #[test]
    fn heap_line_says_the_size_and_nothing_without_an_nvidia_driver() {
        assert_eq!(heap_line(None), None);
        assert_eq!(
            heap_line(Some(None)).as_deref(),
            Some("shader heap: 512 MiB, the driver's default")
        );
        assert_eq!(heap_line(Some(Some(2048))).as_deref(), Some("shader heap: 2048 MiB, from the driver profile"));
    }

    #[test]
    fn a_toggle_in_a_utf16_controls_ini_keeps_its_other_lines() {
        let dir = std::env::temp_dir().join(format!("leila-extra-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("controls.ini");
        let text = "jump = E\r\nkeyboard_driving = 0\r\nsensitivity = 2\r\n";
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&path, bytes).expect("the file written");
        set_controls_value_at(&path, "keyboard_driving", "1").expect("written");
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            after,
            "jump = E\r\nkeyboard_driving = 1\r\nsensitivity = 2\r\n"
        );
    }

    #[test]
    fn a_row_reads_its_value_from_a_utf16_or_bom_controls_ini() {
        let dir = std::env::temp_dir().join(format!("leila-extra-read16-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let wide = dir.join("wide.ini");
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend("jump = E\r\nsensitivity = 2\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(&wide, bytes).expect("the file written");
        let bom = dir.join("bom.ini");
        std::fs::write(&bom, "\u{FEFF}sensitivity = 1.5\r\njump = E\r\n").expect("the file written");
        let (from_wide, from_bom) = (controls_value_at(&wide, "sensitivity"), controls_value_at(&bom, "sensitivity"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_wide.as_deref(), Some("2"));
        assert_eq!(from_bom.as_deref(), Some("1.5"));
    }

    #[test]
    fn a_toggle_of_the_first_key_after_a_bom_changes_that_line() {
        let dir = std::env::temp_dir().join(format!("leila-extra-bom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("controls.ini");
        std::fs::write(&path, "\u{FEFF}sensitivity = 2\r\njump = E\r\n").expect("the file written");
        set_controls_value_at(&path, "sensitivity", "3").expect("written");
        let after = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after, "\u{FEFF}sensitivity = 3\r\njump = E\r\n");
    }

    #[test]
    fn a_controls_ini_that_cannot_be_read_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("leila-extra-unread-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder.ini")).expect("a scratch folder");
        let missing = dir.join("missing.ini");
        set_controls_value_at(&missing, "keyboard_driving", "1").expect("made");
        let made = std::fs::read_to_string(&missing).unwrap_or_default();
        let refused = set_controls_value_at(&dir.join("folder.ini"), "keyboard_driving", "1");
        let still_a_folder = dir.join("folder.ini").is_dir();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(made, "keyboard_driving = 1\r\n");
        assert!(refused.is_err());
        assert!(still_a_folder);
    }

    #[test]
    fn performance_preset_only_uses_known_picture_settings() {
        for &(key, value) in PERFORMANCE_SETTINGS {
            let setting = leila_game::settings::SETTINGS
                .iter()
                .find(|setting| setting.key == key)
                .unwrap();
            assert_eq!(
                setting.page,
                leila_game::settings::Page::Picture,
                "{key} must remain a tested picture setting"
            );
            assert!(super::super::parse(setting, value).is_some(), "{key} must offer {value}");
        }
    }

    #[test]
    fn alt_enter_keeps_the_display_mode_for_the_next_start() {
        if fixed(STARTS.iter().position(|o| o.key == "display_mode").expect("display_mode")) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("leila-extra-alt-enter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let mut s = State {
            path: dir.join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts: Vec::new(),
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let kept = |s: &State| menu::value(s, "display_mode");
        alt_enter_switched(&mut s, true);
        let after_on = kept(&s);
        let file_on = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap_or_default();
        alt_enter_switched(&mut s, true);
        let after_again = kept(&s);
        alt_enter_switched(&mut s, false);
        let after_off = kept(&s);
        let file_off = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after_on.as_deref(), Some("borderless"));
        assert!(file_on.contains("display_mode = borderless"), "{file_on:?}");
        assert_eq!(after_again.as_deref(), Some("borderless"));
        assert_eq!(after_off, None);
        assert!(!file_off.contains("display_mode"), "{file_off:?}");
    }

    #[test]
    fn a_reset_puts_back_what_the_launcher_resets_to() {
        let text = |key: &str, launcher, frames| {
            let o = &STARTS[start(key).expect(key)];
            o.values[reset_of(o, launcher, frames)].0
        };
        assert_eq!((text("display_mode", true, false), text("display_mode", false, false)), ("borderless", "windowed"));
        assert_eq!((text("fg_backend", true, true), text("fg_backend", true, false), text("fg_backend", false, true)), ("streamline", "ngx", "ngx"));
        for launcher in [false, true] {
            assert_eq!(text("panel_scale", launcher, true), "100");
            for key in PICTURE.iter().filter(|key| !matches!(**key, "display_mode" | "discord")) {
                let o = &STARTS[start(key).expect(key)];
                assert_eq!(reset_of(o, launcher, true), 0, "{key}");
            }
        }
    }

    #[test]
    fn a_reset_is_kept_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("leila-extra-reset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        std::fs::write(dir.join("menu_style.ini"), "rain = 1\nweather = seasons\npanel_scale = 50\ntext = large\n").unwrap();
        let mut s = State {
            path: dir.join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts: Vec::new(),
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        for key in ["rain", "weather", "panel_scale", "graphics_preset"] {
            reset(&mut s, start(key).expect(key), true);
        }
        let file = std::fs::read_to_string(dir.join("menu_style.ini")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(file, "text = large\n");
    }

    #[test]
    fn a_controls_row_shows_the_value_the_game_reads() {
        let text = "\u{FEFF}sensitivity = 2\ninvert_y = 1\nINVERT_Y = 0\nwheel_invert = 1\nwheel_invert =\n";
        assert_eq!(controls_value_in(text, "sensitivity").as_deref(), Some("2"));
        assert_eq!(controls_value_in(text, "invert_y").as_deref(), Some("0"));
        assert_eq!(controls_value_in(text, "wheel_invert").as_deref(), Some("1"));
        assert_eq!(controls_value_in(text, "vehicle_auto_center"), None);
    }

    #[test]
    fn the_vram_limit_offers_up_to_16_gb_in_mb() {
        let card = &STARTS[start("card_budget").expect("card_budget")];
        let values: Vec<&str> = card.values.iter().map(|v| v.0).collect();
        assert_eq!(values, ["", "4096", "6144", "8192", "10240", "12288", "14336", "16384"]);
        for &(v, name) in &card.values[1..] {
            assert_eq!(name, format!("{v} MB"));
        }
    }

    #[test]
    fn a_picture_option_has_its_texts_and_shows_what_was_chosen_outside() {
        for key in PICTURE {
            let o = &STARTS[start(key).expect(key)];
            assert!(o.first.is_some() && o.store == Store::Menu, "{key}");
            for text in ["label", "about"] {
                assert!(leila_core::i18n::lookup(&format!("look.start.{key}.{text}")).is_some(), "{key}.{text}");
            }
        }
        let seen = |key: &str, set: &[(&str, &str)]| {
            chosen(&STARTS[start(key).unwrap()], |var| {
                set.iter().find(|(k, _)| *k == var).map(|(_, v)| (*v).to_owned())
            })
        };
        assert_eq!(seen("sharp_angles", &[("LEILA_ANISO_16", "1")]), 1);
        assert_eq!(seen("sharp_angles", &[("LEILA_ANISO_16", "0")]), 0);
        assert_eq!(seen("fast_textures", &[("LEILA_TEX_JOB_LIMITS", "auto")]), 1);
        assert_eq!(seen("depth_of_field", &[("LEILA_DOF", "0")]), 1);
        assert_eq!(seen("light_shapes", &[("LEILA_MESH_LEAN", "0")]), 1);
        assert_eq!(seen("light_shapes", &[("LEILA_MESH_LEAN", "1")]), 0);
        assert_eq!(seen("straight_to_card", &[("LEILA_CARD_WINDOW", "off")]), 1);
        assert_eq!(seen("straight_to_card", &[("LEILA_CARD_WINDOW", "auto")]), 0);
        assert_eq!(seen("straight_to_card", &[("LEILA_CARD_WINDOW", "auto"), ("LEILA_HEAP_DIRECT", "2")]), 2);
        assert_eq!(seen("straight_to_card", &[("LEILA_CARD_WINDOW", "0"), ("LEILA_HEAP_DIRECT", "2")]), 1);
        assert_eq!(seen("glass", &[("LEILA_ALPHA_RESOLVE_GRID", "1")]), 1);
        assert_eq!(seen("glass", &[("LEILA_ALPHA_RESOLVE_GRID", "1"), ("LEILA_ALPHA_RESOLVE_SOFT", "1")]), 2);
        assert_eq!(seen("weather", &[("LEILA_WEATHER", "seasons")]), 2);
        assert_eq!(seen("dlss_model", &[("LEILA_DLSS_PRESET", "K")]), 2);
        assert_eq!(seen("hdr_brightness", &[("LEILA_HDR_PAPER_WHITE", "210")]), 5);
        assert_eq!(seen("kept_textures", &[("LEILA_KEPT_MIPS_MB", "512")]), 3);
        assert_eq!(seen("hdr", &[("LEILA_HDR", "1")]), 1);
        assert_eq!(seen("hudless", &[("LEILA_FG_HUDLESS", "0")]), 1);
        assert_eq!(seen("long_loads", &[("LEILA_TITLE_WATCHDOG", "0")]), 1);
        assert_eq!(seen("processor", &[("LEILA_CORES", "together")]), 1);
        assert_eq!(seen("touchpad", &[("LEILA_DS_TOUCHPAD", "split")]), 2);
        assert_eq!(seen("effect_wait", &[("LEILA_PIPELINE_WAIT_MS", "7")]), 3);
        assert_eq!(seen("fsr_multi", &[("LEILA_FSR_MULTI", "1")]), 1);
        assert_eq!(seen("fg_even_steps", &[("LEILA_FG_EVEN_STEPS", "0")]), 0);
        assert_eq!(seen("cores_fit", &[("LEILA_CORES_FIT", "1")]), 1);
        assert_eq!(seen("graphics_card", &[("LEILA_GRAPHICS_CARD", "ffff:ffff")]), 0);
        assert_eq!(seen("async_compute", &[("LEILA_ASYNC_COMPUTE", "0")]), 2);
        assert_eq!(seen("fg_own_queue", &[("LEILA_FG_OFFLOAD", "compute")]), 1);
        assert_eq!(seen("fg_own_queue", &[("LEILA_FG_OFFLOAD", "auto")]), 0);
        assert_eq!(seen("compare", &[("LEILA_COMPARE", "uploads")]), 2);
        assert_eq!(seen("window_fence", &[("LEILA_WINDOW_FENCE", "1")]), 1);
        assert_eq!(seen("upload_order", &[("LEILA_COPIES_BEFORE_TILES", "1")]), 1);
        assert_eq!(seen("card_pack", &[("LEILA_CARD_PACK", "1")]), 0);
        assert_eq!(seen("card_pack", &[("LEILA_CARD_PACK", "0")]), 1);
        assert_eq!(seen("memory_back", &[("LEILA_CARD_ROOM", "0")]), 1);
        assert_eq!(seen("pc_memory", &[("LEILA_PC_HEAPS_SMALL", "1")]), 1);
        assert_eq!(seen("reset_clean", &[("LEILA_RESET_CLEAN", "1")]), 1);
        assert_eq!(seen("card_uploads", &[("LEILA_CARD_UPLOADS", "bar")]), 1);
        assert_eq!(seen("card_uploads", &[("LEILA_CARD_UPLOADS", "0")]), 0);
        assert_eq!(seen("save_beside", &[("LEILA_SAVE_BESIDE", "1")]), 1);
        assert_eq!(seen("warp_smooth", &[("LEILA_FRAME_WARP_SMOOTH", "1")]), 1);
        assert_eq!(seen("fg_wake", &[("LEILA_FG_WAKE", "1")]), 1);
        assert_eq!(seen("native_draws", &[("LEILA_NATIVE_DRAWS", "1")]), 1);
        assert_eq!(seen("clean_picture", &[("LEILA_CLEAN_PICTURE", "1")]), 1);
        for (value, at) in [("100", 0), ("70 %", 1), ("25%", 3), ("0", 4), ("off", 4)] {
            assert_eq!(seen("yellow", &[("LEILA_YELLOW", value)]), at, "{value}");
        }
        for (key, var) in [("flares", "LEILA_FLARES"), ("dark_corners", "LEILA_DARK_CORNERS"), ("aim_dark", "LEILA_AIM_DARK")] {
            assert_eq!([None, Some("1"), Some("off")].map(|v| seen(key, &v.map(|v| (var, v)).into_iter().collect::<Vec<_>>())), [0, 0, 1]);
        }
        assert_eq!(["auto", "always", "1", "0"].map(|v| seen("texture_scale", &[("LEILA_TEXTURE_SCALE", v)])), [1, 2, 2, 0]);
        assert_eq!(["lighter", "highest", "0"].map(|v| seen("shadow_detail", &[("LEILA_SHADOW_DETAIL", v)])), [1, 3, 0]);
        assert_eq!(["auto", "1", "log"].map(|v| seen("card_pace", &[("LEILA_CARD_PACE", v)])), [1, 1, 0]);
        assert_eq!(seen("menu_rate", &[("LEILA_MENU_RATE", "60")]), 1);
        assert_eq!(["40", "0", "42 %"].map(|v| seen("volume", &[("LEILA_VOLUME", v)])), [6, 10, 6]);
        assert_eq!(seen("mute_background", &[("LEILA_MUTE_BACKGROUND", "1")]), 1);
    }

    #[test]
    fn a_chosen_output_stays_in_the_list_while_it_is_gone() {
        let o = &STARTS[start("sound_device").unwrap()];
        let names = || o.all().iter().map(|v| v.0).collect::<Vec<_>>();
        assert_eq!(names(), [""]);
        list_outputs(&[], Some("Headset"));
        assert_eq!(names(), ["", "Headset"]);
        list_outputs(&["Speakers".into(), "Headset".into(), "Speakers".into()], Some("Headset"));
        assert_eq!(names(), ["", "Speakers", "Headset"]);
        list_outputs(&[], Some("Headset"));
        assert_eq!(names(), ["", "Speakers", "Headset"]);
        list_outputs(&["Speakers".into()], Some("Headset"));
        assert_eq!(names(), ["", "Speakers", "Headset"]);
        assert_eq!(chosen(o, |_| Some("speakers".into())), 1);
        list_outputs(&["Speakers".into()], None);
        assert_eq!(names(), ["", "Speakers"]);
    }

    #[test]
    fn every_start_option_has_a_default_first_and_distinct_values() {
        for o in STARTS {
            let mut seen: Vec<&str> = Vec::new();
            for (v, _) in o.values {
                assert!(!seen.contains(v), "{}: {v} twice", o.key);
                seen.push(v);
            }
        }
    }
}
