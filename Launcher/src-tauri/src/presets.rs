use crate::config::{Config, Graphics, Options};
use crate::enhancements::{self, Feature};
use crate::launch::Shared;
use crate::system::Specs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use tauri::State;

pub const CUSTOM: &str = "custom";

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub gives_up: &'static str,
    pub for_whom: &'static str,
    pub detail: &'static str,
    pub console: &'static str,
    pub upscaling: &'static str,
    pub texture_detail: u32,
    pub rt_shadows: bool,
    pub frame_gen: Option<&'static str>,
    pub fps_cap: Option<u32>,
}

pub static PRESETS: [Preset; 5] = [
    Preset {
        id: "very-low-memory",
        name: "Low",
        description: "The lightest setup. Based on the Series S picture, with less detail in the world and softer textures, so the game fits small graphics cards.",
        gives_up: "some sharpness, texture detail, view distance, grass, reflections and frame generation.",
        for_whom: "Graphics cards with 4 GB of video memory or less, laptops without a separate graphics card, and PCs with less than 12 GB of memory.",
        detail: "low",
        console: "series-s",
        upscaling: "performance",
        texture_detail: 2,
        rt_shadows: false,
        frame_gen: Some("off"),
        fps_cap: None,
    },
    Preset {
        id: "low-memory",
        name: "Medium",
        description: "The Series S world with a softer picture and lighter textures. View distance, grass and reflections stay as on the console.",
        gives_up: "some sharpness, some texture detail and frame generation.",
        for_whom: "Graphics cards with about 6 GB of video memory, or bigger ones that need more speed.",
        detail: "medium",
        console: "series-s",
        upscaling: "performance",
        texture_detail: 2,
        rt_shadows: false,
        frame_gen: Some("off"),
        fps_cap: None,
    },
    Preset {
        id: "console",
        name: "High (Series S)",
        description: "The Xbox Series S picture with textures one step lower, so it fits 8 GB cards. This is the setup Leila was tested with.",
        gives_up: "one step of texture detail.",
        for_whom: "Most gaming PCs, with 8 GB of video memory and 16 GB of memory.",
        detail: "medium",
        console: "series-s",
        upscaling: "console",
        texture_detail: 1,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
    },
    Preset {
        id: "console-sharp",
        name: "Ultra (Series X)",
        description: "The Xbox Series X picture, sharper than Series S, with full-size textures. It asks a lot more of your PC.",
        gives_up: "",
        for_whom: "Strong PCs: RTX 40 or 50 class cards with 12 GB of video memory or more, and 32 GB of memory.",
        detail: "medium",
        console: "series-x",
        upscaling: "console",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
    },
    Preset {
        id: "slow-processor",
        name: "Slower processor",
        description: "The Series S picture with fewer things drawn far away and a steady 30 frames per second, so an older processor can keep up.",
        gives_up: "some view distance, grass, small objects far away and reflections, and any frame rate above 30.",
        for_whom: "Older or smaller processors, with 4 cores or fewer.",
        detail: "low",
        console: "series-s",
        upscaling: "console",
        texture_detail: 1,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: Some(30),
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Facts {
    pub shared_memory: bool,
    pub memory_gb: u32,
    pub video_memory_gb: Option<u32>,
    pub rtx_series: Option<u32>,
    pub x3d: bool,
    pub slow_processor: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Saved {
    pub chosen: String,
    pub kept_frame_gen: Option<String>,
    pub kept_fps_cap: Option<u32>,
    pub undo: Option<Box<Undo>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Undo {
    pub options: Options,
    pub chosen: String,
    pub kept_frame_gen: Option<String>,
    pub kept_fps_cap: Option<u32>,
    #[serde(default)]
    pub look: BTreeSet<Feature>,
}

impl Undo {
    pub fn of(options: &Options, saved: &Saved) -> Undo {
        Undo {
            options: options.clone(),
            chosen: saved.chosen.clone(),
            kept_frame_gen: saved.kept_frame_gen.clone(),
            kept_fps_cap: saved.kept_fps_cap,
            look: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub label: &'static str,
    pub value: String,
    pub lower: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub gives_up: &'static str,
    pub for_whom: &'static str,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub current: String,
    pub chosen: String,
    pub recommended: String,
    pub reason: String,
    pub can_undo: bool,
    pub moved_to: Option<&'static str>,
}

fn standard() -> &'static Preset {
    PRESETS.iter().find(|p| p.id == "console").unwrap_or(&PRESETS[2])
}

pub fn find(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.001
}

fn same_detail(a: &Graphics, b: &Graphics) -> bool {
    near(a.detail_distance, b.detail_distance)
        && near(a.grass, b.grass)
        && near(a.small_objects, b.small_objects)
        && a.decorations == b.decorations
        && near(a.texture_sharpness, b.texture_sharpness)
        && a.full_volumetrics == b.full_volumetrics
        && a.long_shadows == b.long_shadows
        && a.particle_shadows == b.particle_shadows
        && a.tinted_shadows == b.tinted_shadows
        && a.ambient_occlusion == b.ambient_occlusion
        && a.water_reflections == b.water_reflections
        && a.screen_reflections == b.screen_reflections
        && a.motion_blur == b.motion_blur
        && (!a.motion_blur || near(a.motion_blur_strength, b.motion_blur_strength))
        && a.sharpen == b.sharpen
        && (!a.sharpen || near(a.sharpen_strength, b.sharpen_strength))
        && a.tree_tessellation == b.tree_tessellation
        && a.damage_models == b.damage_models
}

pub fn matches(p: &Preset, o: &Options) -> bool {
    same_detail(&o.graphics, &Graphics::preset(p.detail))
        && o.console == p.console
        && o.upscaler != "off"
        && o.dlss == p.upscaling
        && o.texture_detail == p.texture_detail
        && o.rt_shadows == p.rt_shadows
        && o.kept_mips_mb.is_none()
        && matches!(o.stream_budget_mb, None | Some(0))
        && near(o.sharpening, Options::default().sharpening)
        && o.dlss_model == Options::default().dlss_model
}

pub fn current(o: &Options) -> &'static str {
    PRESETS.iter().find(|p| matches(p, o)).map_or(CUSTOM, |p| p.id)
}

fn release<T: PartialEq>(now: &mut T, held: Option<T>, kept: &mut Option<T>) {
    if let Some(k) = kept.take() {
        if held.as_ref() == Some(&*now) {
            *now = k;
        }
    }
}

fn hold<T: PartialEq + Clone>(now: &mut T, wanted: Option<T>, kept: &mut Option<T>) {
    if let Some(w) = wanted {
        if *now != w {
            *kept = Some(now.clone());
            *now = w;
        }
    }
}

pub fn apply(p: &Preset, o: &mut Options, saved: &mut Saved) {
    let before = find(&saved.chosen);
    release(&mut o.frame_gen, before.and_then(|b| b.frame_gen).map(str::to_string), &mut saved.kept_frame_gen);
    release(&mut o.fps_cap, before.and_then(|b| b.fps_cap), &mut saved.kept_fps_cap);
    hold(&mut o.frame_gen, p.frame_gen.map(str::to_string), &mut saved.kept_frame_gen);
    hold(&mut o.fps_cap, p.fps_cap, &mut saved.kept_fps_cap);
    let mut graphics = Graphics::preset(p.detail);
    graphics.gamma = o.graphics.gamma;
    graphics.fsr_sharpness = o.graphics.fsr_sharpness;
    o.graphics = graphics;
    o.preset = p.detail.into();
    o.console = p.console.into();
    if o.upscaler == "off" {
        o.upscaler = "auto".into();
    }
    o.dlss = p.upscaling.into();
    o.texture_detail = p.texture_detail;
    o.rt_shadows = p.rt_shadows;
    o.sharpening = Options::default().sharpening;
    o.dlss_model = Options::default().dlss_model;
    o.kept_mips_mb = None;
    if o.stream_budget_mb.is_some() {
        o.stream_budget_mb = Some(0);
    }
    saved.chosen = p.id.into();
}

pub fn upgrade(cfg: &mut Config, from: u32, specs: &Specs) {
    if from >= crate::config::SETTINGS_VERSION {
        return;
    }
    let before = Undo::of(&cfg.options, &cfg.presets);
    let mut o = cfg.options.clone();
    o.pipeline_wait = 0;
    if o.validate().is_err() {
        o = Options::default();
    }
    o.stream_budget_mb = Some(0);
    let mut saved = Saved::default();
    let preset = recommend(&crate::hardware::facts_of(specs)).0;
    let moved = !matches(preset, &cfg.options) || !enhancements::look(cfg).is_empty() || preset.frame_gen.is_some_and(|f| f != cfg.options.frame_gen);
    apply(preset, &mut o, &mut saved);
    saved.undo = Some(Box::new(before));
    if choose(cfg, o, saved).is_ok() {
        cfg.settings_version = crate::config::SETTINGS_VERSION;
        cfg.presets.moved = moved;
    }
}

pub fn recommend(f: &Facts) -> (&'static Preset, String) {
    let vram = f.video_memory_gb;
    let (id, because) = if f.shared_memory {
        ("very-low-memory", "your graphics share the PC's memory instead of having their own".to_string())
    } else if f.memory_gb < 12 {
        ("very-low-memory", format!("your PC has only {} GB of memory", f.memory_gb))
    } else if let Some(gb) = vram.filter(|&gb| gb <= 4) {
        ("very-low-memory", format!("your graphics card has only {gb} GB of video memory"))
    } else if let Some(gb) = vram.filter(|&gb| gb < 8) {
        ("low-memory", format!("your graphics card has {gb} GB of video memory, less than the 8 GB the console picture needs"))
    } else if f.slow_processor {
        ("slow-processor", "your processor has few cores for the game's busy streets".to_string())
    } else if vram.is_some_and(|gb| gb >= 12) && f.memory_gb >= 30 && f.rtx_series.is_some_and(|s| s >= 4) && f.x3d {
        ("console-sharp", "your PC is strong enough for the sharper Series X picture".to_string())
    } else {
        ("console", "your PC can show the game exactly as the console does".to_string())
    };
    let preset = find(id).unwrap_or(standard());
    (preset, format!("Recommended for your PC: {}, because {because}.", preset.name))
}

fn line(label: &'static str, value: &str, lower: bool) -> Line {
    Line { label, value: value.into(), lower }
}

fn lines(p: &Preset) -> Vec<Line> {
    let base = standard();
    let detail = match p.detail {
        "medium" => "As on console",
        "low" => "Lower",
        "max" => "Lowest",
        _ => "Higher",
    };
    let upscaling = match p.upscaling {
        "console" => "As tested",
        "ultraquality" => "Ultra Quality",
        "dlaa" => "Native",
        "balanced" => "Balanced",
        "performance" => "Performance",
        "ultraperformance" => "Ultra Performance",
        _ => "Quality",
    };
    let textures = ["Full", "One step lower", "Two steps lower"][p.texture_detail.min(2) as usize];
    let frames = match p.frame_gen {
        None => "Your choice",
        Some("off") => "Off",
        Some(_) => "On",
    };
    let rate = p.fps_cap.map_or("Your choice".to_string(), |n| format!("Steady {n}"));
    vec![
        line("Console picture", if p.console == "series-x" { "Series X" } else { "Series S" }, false),
        line("World detail", detail, p.detail != base.detail),
        line("Upscaling quality", upscaling, p.upscaling != base.upscaling),
        line("Textures", textures, p.texture_detail > base.texture_detail),
        line("Ray-traced shadows", if p.rt_shadows { "On" } else { "Off" }, p.rt_shadows != base.rt_shadows),
        line("Frame generation", frames, p.frame_gen.is_some()),
        line("Frame rate", &rate, p.fps_cap.is_some()),
    ]
}

pub fn list() -> Vec<Info> {
    let mut out: Vec<Info> = PRESETS
        .iter()
        .map(|p| Info { id: p.id, name: p.name, description: p.description, gives_up: p.gives_up, for_whom: p.for_whom, lines: lines(p) })
        .collect();
    out.push(Info {
        id: CUSTOM,
        name: "Custom",
        description: "Your own mix: single settings were changed after a preset was picked. Pick a preset to go back to a known setup.",
        gives_up: "",
        for_whom: "",
        lines: Vec::new(),
    });
    out
}

pub fn status(cfg: &Config, specs: &Specs) -> Status {
    let (o, saved) = (&cfg.options, &cfg.presets);
    let plain = enhancements::look(cfg).is_empty();
    let (recommended, reason) = recommend(&crate::hardware::facts_of(specs));
    Status { current: if plain { current(o) } else { CUSTOM }.into(), chosen: saved.chosen.clone(), recommended: recommended.id.into(), reason, can_undo: saved.undo.is_some(), moved_to: find(&saved.chosen).filter(|_| saved.moved).map(|p| p.name) }
}

#[tauri::command]
pub fn presets_list() -> Vec<Info> {
    list()
}

#[tauri::command]
pub async fn presets_status(options: Options) -> Status {
    status(&Config { options, ..Config::load() }, crate::specs())
}

#[tauri::command]
pub fn presets_apply(id: String, options: Options, shared: State<Arc<Shared>>) -> Result<Options, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy {
        return Err(shared.busy_text("Close the game first, then choose a preset."));
    }
    if crate::launch::game_running() {
        return Err("Close the game first, then choose a preset.".into());
    }
    let preset = find(&id).ok_or("That preset does not exist.")?;
    options.validate()?;
    let cfg = Config::try_update(|cfg| {
        let before = Undo::of(&options, &cfg.presets);
        let (mut next, mut saved) = (options, cfg.presets.clone());
        apply(preset, &mut next, &mut saved);
        saved.undo = Some(Box::new(before));
        choose(cfg, next, saved)
    })?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
}

pub fn choose(cfg: &mut Config, options: Options, mut saved: Saved) -> Result<(), String> {
    let mut before = saved.undo.take().unwrap_or_else(|| Box::new(Undo::of(&cfg.options, &cfg.presets)));
    before.look = enhancements::look(cfg);
    enhancements::set_look(cfg, &BTreeSet::new())?;
    saved.undo = Some(before);
    saved.moved = false;
    cfg.options = options;
    cfg.presets = saved;
    Ok(())
}

pub fn go_back(cfg: &mut Config) -> Result<(), String> {
    let look = cfg.presets.undo.as_ref().map(|u| u.look.clone()).ok_or("There is nothing to undo.")?;
    enhancements::set_look(cfg, &look)?;
    let old = undo(&mut cfg.presets).ok_or("There is nothing to undo.")?;
    cfg.options = usable(old, &cfg.options);
    Ok(())
}

fn usable(old: Options, now: &Options) -> Options {
    if old.validate().is_ok() {
        return old;
    }
    let (Ok(serde_json::Value::Object(old)), Ok(mut kept)) = (serde_json::to_value(&old), serde_json::to_value(now)) else { return now.clone() };
    for (key, value) in old {
        let mut next = kept.clone();
        next[key.as_str()] = value;
        if serde_json::from_value::<Options>(next.clone()).is_ok_and(|o| o.validate().is_ok()) {
            kept = next;
        }
    }
    serde_json::from_value::<Options>(kept).ok().filter(|o| o.validate().is_ok()).unwrap_or_else(|| now.clone())
}

pub fn undo(saved: &mut Saved) -> Option<Options> {
    let u = saved.undo.take()?;
    saved.moved = false;
    saved.chosen = u.chosen;
    saved.kept_frame_gen = u.kept_frame_gen;
    saved.kept_fps_cap = u.kept_fps_cap;
    Some(u.options)
}

#[tauri::command]
pub fn presets_keep() -> Result<(), String> {
    Config::update(|cfg| cfg.presets.moved = false).map(|_| ())
}

#[tauri::command]
pub fn presets_undo(shared: State<Arc<Shared>>) -> Result<Options, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy {
        return Err(shared.busy_text("Close the game first, then undo."));
    }
    if crate::launch::game_running() {
        return Err("Close the game first, then undo.".into());
    }
    let cfg = Config::try_update(go_back)?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::Gpu;

    fn text(o: &Options) -> String {
        serde_json::to_string(o).unwrap()
    }

    fn pc(cpu: &str, threads: usize, ram: u64, gpu: &str, vram: u64) -> Specs {
        Specs {
            cpu: cpu.into(),
            cores: threads / 2,
            threads,
            avx2: true,
            avx512: false,
            avx2_half: false,
            ram_mb: ram,
            gpu: Some(Gpu { name: gpu.into(), vram_mb: vram, vendor: "NVIDIA".into(), device_id: 0, shared_mb: 0, integrated: false }),
            os: "Windows 11".into(),
            os_build: 26200,
            hybrid: false,
            on_battery: false,
            battery_saver: false,
            page_file: None,
            platform: Default::default(),
        }
    }

    #[test]
    fn a_new_install_is_on_console() {
        assert_eq!(current(&Options::default()), "console");
    }

    #[test]
    fn every_preset_is_found_again_after_it_is_applied() {
        for p in &PRESETS {
            let mut o = Options::default();
            apply(p, &mut o, &mut Saved::default());
            assert_eq!(current(&o), p.id);
        }
    }

    #[test]
    fn console_brings_everything_back() {
        let mut o = Options::default();
        o.frame_gen = "dlss".into();
        o.graphics.gamma = 18;
        let before = text(&o);
        let mut saved = Saved::default();
        for id in ["low-memory", "very-low-memory", "slow-processor", "console-sharp", "console"] {
            apply(find(id).unwrap(), &mut o, &mut saved);
        }
        assert_eq!(text(&o), before);
        assert_eq!(saved.kept_frame_gen, None);
        assert_eq!(saved.kept_fps_cap, None);
    }

    #[test]
    fn a_lighter_preset_holds_frame_generation_off_and_keeps_the_brightness() {
        let mut o = Options::default();
        o.frame_gen = "fsr".into();
        o.graphics.gamma = 20;
        let mut saved = Saved::default();
        apply(find("low-memory").unwrap(), &mut o, &mut saved);
        assert_eq!((o.frame_gen.as_str(), o.dlss.as_str(), o.texture_detail, o.graphics.gamma), ("off", "performance", 2, 20));
        assert_eq!(saved.kept_frame_gen.as_deref(), Some("fsr"));
    }

    #[test]
    fn a_single_changed_setting_is_custom() {
        let mut o = Options::default();
        o.graphics.grass = 0.8;
        assert_eq!(current(&o), CUSTOM);
        let mut o = Options::default();
        o.upscaler = "off".into();
        assert_eq!(current(&o), CUSTOM);
        let mut o = Options::default();
        o.graphics.gamma = 22;
        o.frame_gen = "off".into();
        o.fps_cap = 60;
        o.resolution = "1440".into();
        o.reflex = "off".into();
        o.fullscreen = false;
        o.mouse_sensitivity = 2.0;
        assert_eq!(current(&o), "console");
        for change in [
            (|o: &mut Options| o.sharpening = 0.6) as fn(&mut Options),
            |o| o.graphics.full_volumetrics = true,
            |o| o.dlss_model = "K".into(),
            |o| o.texture_detail = 0,
            |o| o.dlss = "quality".into(),
        ] {
            let mut o = Options::default();
            change(&mut o);
            assert_eq!(current(&o), CUSTOM);
        }
    }

    #[test]
    fn settings_from_an_older_version_move_to_the_recommended_preset_once() {
        let mut cfg: Config = serde_json::from_str(r#"{"options":{"preset":"low","dlss":"performance","frameGen":"off","resolution":"1440","invertMouse":true,"pipelineWait":8,"streamBudgetMb":3000,"rtLights":true}}"#).unwrap();
        cfg.install_dir = std::env::temp_dir().join(format!("leila-upgrade-{}", std::process::id()));
        let old = cfg.options.clone();
        let s = pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 4060", 8_000);
        upgrade(&mut cfg, 0, &s);
        assert_eq!(status(&cfg, &s).current, "console");
        let o = &cfg.options;
        assert_eq!((o.resolution.as_str(), o.invert_mouse, o.pipeline_wait, o.stream_budget_mb, o.frame_gen.as_str()), ("1440", true, 0, Some(0), "off"));
        assert_eq!(status(&cfg, &s).moved_to, Some("High (Series S)"));
        cfg.options.dlss = "quality".into();
        let from = cfg.settings_version;
        upgrade(&mut cfg, from, &s);
        assert_eq!(cfg.options.dlss, "quality");
        go_back(&mut cfg).unwrap();
        assert_eq!(text(&cfg.options), text(&old));
        assert_eq!(status(&cfg, &s).moved_to, None);
    }

    #[test]
    fn nothing_is_said_when_the_update_changes_nothing() {
        let mut cfg = Config { install_dir: std::env::temp_dir().join(format!("leila-upgrade-same-{}", std::process::id())), ..Default::default() };
        let s = pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 4060", 8_000);
        upgrade(&mut cfg, 0, &s);
        assert_eq!((status(&cfg, &s).current.as_str(), status(&cfg, &s).moved_to), ("console", None));
    }

    #[test]
    fn undo_leaves_out_what_this_version_refuses() {
        let now = Options::default();
        let mut old = Options { invert_mouse: true, resolution: "1440".into(), dlss: "gone".into(), pipeline_wait: 40, ..Options::default() };
        old.graphics.gamma = 22;
        let back = usable(old.clone(), &now);
        back.validate().unwrap();
        assert_eq!((back.invert_mouse, back.resolution.as_str(), back.graphics.gamma), (true, "1440", 22));
        assert_eq!((back.dlss.as_str(), back.pipeline_wait), ("console", 0));
        old.graphics.gamma = 99;
        assert_eq!(usable(old, &now).graphics.gamma, now.graphics.gamma);
    }

    #[test]
    fn the_pc_picks_the_recommendation() {
        let pick = |s: &Specs| recommend(&crate::hardware::facts_of(s)).0.id;
        assert_eq!(pick(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce GTX 1650", 4_000)), "very-low-memory");
        assert_eq!(pick(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 2060", 6_000)), "low-memory");
        assert_eq!(pick(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 2060 SUPER", 8_000)), "console");
        assert_eq!(pick(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 4060", 7_900)), "console");
        assert_eq!(pick(&pc("Intel Core i3", 8, 32_000, "NVIDIA GeForce RTX 4070", 12_000)), "slow-processor");
        assert_eq!(pick(&pc("AMD Ryzen 7 7800X3D 8-Core Processor", 16, 32_000, "NVIDIA GeForce RTX 4070 SUPER", 12_000)), "console-sharp");
        assert_eq!(pick(&pc("AMD Ryzen 5 5600", 12, 32_000, "NVIDIA GeForce RTX 3080", 10_000)), "console");
        assert_eq!(pick(&pc("Intel Core i5", 12, 8_000, "NVIDIA GeForce RTX 3060", 12_000)), "very-low-memory");
        let mut igpu = pc("AMD Ryzen 7 7840U", 16, 32_000, "AMD Radeon 780M", 2_000);
        igpu.gpu.as_mut().unwrap().integrated = true;
        assert_eq!(pick(&igpu), "very-low-memory");
        let mut unknown = pc("AMD Ryzen 5 5600", 12, 32_000, "", 0);
        unknown.gpu = None;
        assert_eq!(pick(&unknown), "console");
        let (_, reason) = recommend(&crate::hardware::facts_of(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 2060", 6_000)));
        assert_eq!(reason, "Recommended for your PC: Medium, because your graphics card has 6 GB of video memory, less than the 8 GB the console picture needs.");
    }

    #[test]
    fn the_console_preset_is_the_measured_setup() {
        let mut o = Options::default();
        o.dlss = "quality".into();
        o.texture_detail = 0;
        o.rt_shadows = true;
        apply(find("console").unwrap(), &mut o, &mut Saved::default());
        assert_eq!((o.console.as_str(), o.dlss.as_str(), o.texture_detail, o.rt_shadows, o.preset.as_str()), ("series-s", "console", 1, false, "medium"));
        assert_eq!(crate::launch::render_scale(&o.dlss), "0.72");
    }

    #[test]
    fn undo_brings_back_the_settings_before_the_preset() {
        let mut saved = Saved::default();
        let mut o = Options::default();
        o.graphics.grass = 0.8;
        let before = text(&o);
        saved.undo = Some(Box::new(Undo { options: o.clone(), chosen: String::new(), kept_frame_gen: None, kept_fps_cap: None, look: BTreeSet::new() }));
        apply(find("very-low-memory").unwrap(), &mut o, &mut saved);
        let back = undo(&mut saved).unwrap();
        assert_eq!(text(&back), before);
        assert!(saved.undo.is_none());
        assert!(undo(&mut saved).is_none());
    }
}
