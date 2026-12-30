use crate::best::{self, recommend, Wish};
use crate::config::{Config, Graphics, Options};
use crate::enhancements::{self, Feature};
use crate::launch::Shared;
use crate::system::Specs;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tauri::State;

pub const CUSTOM: &str = "custom";
pub const START: &str = "quality";
pub const FULL_TEXTURES_GB: u32 = 8;
pub const ROOMY_GB: u32 = 10;

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub group: &'static str,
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
    pub draw: Option<&'static str>,
    pub streets: Option<&'static str>,
    pub card_gb: u32,
}

pub static PRESETS: [Preset; 13] = [
    Preset {
        id: "max-fps",
        name: "Max FPS",
        group: "speed",
        description: "Speed comes first: a softer picture, simple light, shadows and water, half the draw distance and quiet streets.",
        gives_up: "a lot of sharpness, some texture detail, half of the draw distance, most of the grass, a lot of mirror and water detail, many shadows, and more than half of the people and traffic.",
        for_whom: "PCs that need the most speed, with 8 GB of video memory or more.",
        detail: "max-fps",
        console: "series-s",
        upscaling: "performance",
        texture_detail: 1,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: Some("50%"),
        streets: Some("40%"),
        card_gb: 8,
    },
    Preset {
        id: "performance",
        name: "High FPS",
        group: "speed",
        description: "More speed, with full textures and simpler shadows, mirrors, water and fog.",
        gives_up: "some sharpness, some draw distance, some grass, a lot of mirror and water detail, some shadows and fog, and half of the people and traffic.",
        for_whom: "PCs that need more speed, with 8 GB of video memory or more.",
        detail: "high-fps",
        console: "series-s",
        upscaling: "balanced",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: Some("70%"),
        streets: Some("50%"),
        card_gb: FULL_TEXTURES_GB,
    },
    Preset {
        id: "balanced",
        name: "More FPS",
        group: "speed",
        description: "As sharp as Quality, with lighter shadows, mirrors and water, a slightly shorter draw distance, and fewer people and cars.",
        gives_up: "a little draw distance, some grass, some mirror and water detail, some shadows, and a quarter of the people and traffic.",
        for_whom: "PCs that need a little more speed, with 8 GB of video memory or more.",
        detail: "more-fps",
        console: "series-s",
        upscaling: "quality",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: Some("80%"),
        streets: Some("75%"),
        card_gb: FULL_TEXTURES_GB,
    },
    Preset {
        id: "low-memory",
        name: "6 GB Cards",
        group: "speed",
        description: "A softer picture and light textures, made for cards with 6 GB of video memory.",
        gives_up: "a lot of sharpness and texture detail, some grass, some mirror and water detail, some shadows, and frame generation, which it turns off.",
        for_whom: "Graphics cards with about 6 GB of video memory.",
        detail: "medium",
        console: "series-s",
        upscaling: "performance",
        texture_detail: 2,
        rt_shadows: false,
        frame_gen: Some("off"),
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: 6,
    },
    Preset {
        id: "very-low-memory",
        name: "4 GB Cards",
        group: "speed",
        description: "The lightest textures, little grass and a short draw distance, made for the smallest cards.",
        gives_up: "a lot of sharpness and texture detail, half of the draw distance for objects, most of the grass, some mirror and water detail, some shadows, and frame generation, which it turns off.",
        for_whom: "Cards with 4 GB of video memory or less, graphics built into the processor, and PCs with less than 12 GB of memory.",
        detail: "low",
        console: "series-s",
        upscaling: "performance",
        texture_detail: 2,
        rt_shadows: false,
        frame_gen: Some("off"),
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: 0,
    },
    Preset {
        id: "slow-processor",
        name: "Older Processor",
        group: "speed",
        description: "Fewer things far away and a limit of 30 frames per second, so an older processor has less to do.",
        gives_up: "some texture detail, half of the draw distance for objects, most of the grass, some mirror and water detail, some shadows, and any frame rate above the limit.",
        for_whom: "Older processors and ones with 4 cores or fewer, with 8 GB of video memory or more.",
        detail: "low",
        console: "series-s",
        upscaling: "console",
        texture_detail: 1,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: Some(30),
        draw: None,
        streets: None,
        card_gb: 8,
    },
    Preset {
        id: "quality",
        name: "Quality",
        group: "console",
        description: "The world of the Series S: its detail, light, shadows, people and traffic, with full textures.",
        gives_up: "nothing. The other presets are compared with this one.",
        for_whom: "Most gaming PCs with 8 GB of video memory or more. 10 GB leaves more room.",
        detail: "series-s",
        console: "series-s",
        upscaling: "quality",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: FULL_TEXTURES_GB,
    },
    Preset {
        id: "console",
        name: "Quality Light",
        group: "console",
        description: "Close to Quality, with lighter textures and a few lighter effects, to leave 8 GB cards more room.",
        gives_up: "some texture detail, some grass, some mirror and water detail, ray-traced moving shadows, and smoke and fire shadows.",
        for_whom: "Gaming PCs with 8 GB of video memory or more, and 16 GB of memory.",
        detail: "medium",
        console: "series-s",
        upscaling: "console",
        texture_detail: 1,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: 8,
    },
    Preset {
        id: "console-sharp",
        name: "Ultra (Series X)",
        group: "console",
        description: "The world of the Series X: more grass, clearer road markings, and finer lamp shadows and hair than the Series S.",
        gives_up: "speed and video memory.",
        for_whom: "Strong PCs with 10 GB of video memory or more, and 32 GB of memory.",
        detail: "series-x",
        console: "series-x",
        upscaling: "console",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: ROOMY_GB,
    },
    Preset {
        id: "ps5-pro",
        name: "PS5 Pro",
        group: "console",
        description: "A sharper picture with finer shadows, mirrors, water light and hair, 16x texture filtering, calmer light and cleaner glass. The world stays the size of Quality and textures are one step lighter. Made for cards with 8 GB or more.",
        gives_up: "speed, and some texture detail.",
        for_whom: "Strong PCs with 8 GB of video memory or more. It is Leila's own mix in the style of that console, and it changes only the picture.",
        detail: "ps5-pro",
        console: "series-s",
        upscaling: "quality",
        texture_detail: 1,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: 8,
    },
    Preset {
        id: "sharp",
        name: "Extra Sharp",
        group: "picture",
        description: "The same world as Quality, drawn sharper.",
        gives_up: "some speed.",
        for_whom: "PCs that run Quality with room to spare, with 8 GB of video memory or more.",
        detail: "series-s",
        console: "series-s",
        upscaling: "ultraquality",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: FULL_TEXTURES_GB,
    },
    Preset {
        id: "cinematic",
        name: "Cinematic",
        group: "picture",
        description: "The world of the Series X with finer shadows, water, mirrors and fog, and a limit of 30 frames per second like the console.",
        gives_up: "speed, video memory, and any frame rate above the limit.",
        for_whom: "Strong PCs with 12 GB of video memory or more, for slow and beautiful play.",
        detail: "cinematic",
        console: "series-x",
        upscaling: "console",
        texture_detail: 0,
        rt_shadows: false,
        frame_gen: None,
        fps_cap: Some(30),
        draw: None,
        streets: None,
        card_gb: 12,
    },
    Preset {
        id: "maximum",
        name: "Maximum",
        group: "picture",
        description: "Most options at their highest level, a longer draw distance, and a picture drawn at full size. The first start takes longer.",
        gives_up: "a lot of speed and video memory.",
        for_whom: "Only the strongest PCs, with 16 GB of video memory or more. Leila never suggests this one.",
        detail: "maximum",
        console: "series-x",
        upscaling: "dlaa",
        texture_detail: 0,
        rt_shadows: true,
        frame_gen: None,
        fps_cap: None,
        draw: None,
        streets: None,
        card_gb: 16,
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Facts {
    pub shared_memory: bool,
    pub memory_gb: u32,
    pub video_memory_gb: Option<u32>,
    pub rtx_series: Option<u32>,
    pub slow_processor: bool,
    pub power: u32,
    pub arc: bool,
    pub no_start: bool,
    pub screen: (u32, u32),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Saved {
    pub chosen: String,
    pub kept_frame_gen: Option<String>,
    pub kept_fps_cap: Option<u32>,
    pub undo: Option<Box<Undo>>,
    pub mine: Option<Box<Undo>>,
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
    pub group: &'static str,
    pub description: &'static str,
    pub gives_up: &'static str,
    pub for_whom: &'static str,
    pub lines: Vec<Line>,
    pub levels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub current: String,
    pub chosen: String,
    pub recommended: String,
    pub reason: String,
    pub best: Option<Wish>,
    pub can_undo: bool,
    pub own: bool,
    pub mine: bool,
    pub too_small: BTreeMap<&'static str, String>,
}

fn is_faster(p: &Preset) -> bool {
    ["more-fps", "high-fps", "max-fps"].contains(&p.detail)
}

fn lower_the_faster(o: &mut Options) {
    let before = |p: &Preset| Preset { detail: "series-s", ..*p };
    let Some(p) = PRESETS.iter().find(|p| is_faster(p) && matches(&before(p), o)) else { return };
    o.graphics.levels = graphics(p).levels;
    o.preset = p.detail.into();
}

pub fn graphics(p: &Preset) -> Graphics {
    let mut g = Graphics::preset(p.detail);
    for (key, value) in [("draw_scale", p.draw), ("crowd_density", p.streets), ("traffic_density", p.streets)] {
        if let Some(value) = value {
            g.levels.insert(key.into(), value.into());
        }
    }
    g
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
        && a.levels == b.levels
        && crate::picture::preset_extras(a).eq(crate::picture::preset_extras(b))
}

pub fn matches(p: &Preset, o: &Options) -> bool {
    same_detail(&o.graphics, &graphics(p))
        && o.console == p.console
        && o.upscaler != "off"
        && o.dlss == p.upscaling
        && o.texture_detail == p.texture_detail
        && !o.texture_auto
        && !o.texture_near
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
    let mut next = graphics(p);
    next.gamma = o.graphics.gamma;
    next.fsr_sharpness = o.graphics.fsr_sharpness;
    next.extras.extend(crate::picture::outside_presets(&o.graphics).cloned());
    o.graphics = next;
    o.preset = p.detail.into();
    o.console = p.console.into();
    if o.upscaler == "off" {
        o.upscaler = "auto".into();
    }
    o.dlss = p.upscaling.into();
    o.texture_detail = p.texture_detail;
    o.texture_auto = false;
    o.texture_near = false;
    o.rt_shadows = p.rt_shadows;
    o.sharpening = Options::default().sharpening;
    o.dlss_model = Options::default().dlss_model;
    o.kept_mips_mb = None;
    if o.stream_budget_mb.is_some() {
        o.stream_budget_mb = Some(0);
    }
    saved.chosen = p.id.into();
}

pub fn reset(cfg: &mut Config, f: &Facts) -> Result<(), String> {
    let (mut next, mut saved) = (Config::first().options, Saved::default());
    start(&mut next, &mut saved, f);
    choose(cfg, next, saved, f)
}

pub fn start(o: &mut Options, saved: &mut Saved, f: &Facts) {
    if f.rtx_series.is_some_and(|s| s >= 4) && o.frame_gen == "fsr" {
        o.frame_gen = "dlss".into();
    }
    best::fit(f, best::Wish::Balanced, o, saved);
}

fn same_frames(o: &mut Options) {
    if o.frame_gen == "dlss" && matches!(o.upscaler.as_str(), "fsr" | "xess") {
        o.frame_gen = "fsr".into();
        o.frame_gen_x = 2;
    }
}

pub fn upgrade(cfg: &mut Config) {
    if cfg.settings_version >= crate::config::SETTINGS_VERSION && cfg.options.validate().is_ok() {
        return;
    }
    cfg.options = usable(cfg.options.clone(), &Options::default());
    if cfg.settings_version < 23 {
        same_frames(&mut cfg.options);
        for kept in [&mut cfg.presets.undo, &mut cfg.presets.mine].into_iter().flatten() {
            same_frames(&mut kept.options);
        }
    }
    if cfg.settings_version < 24 {
        crate::launch::same_screen(&mut cfg.options, crate::system::screen());
    }
    if cfg.settings_version < 25 {
        lower_the_faster(&mut cfg.options);
        if let Some(kept) = &mut cfg.presets.undo {
            lower_the_faster(&mut kept.options);
        }
    }
    cfg.settings_version = cfg.settings_version.max(crate::config::SETTINGS_VERSION);
}

pub fn needed_gb(o: &Options) -> u32 {
    if let Some(p) = PRESETS.iter().find(|p| matches(p, o)) {
        return p.card_gb;
    }
    if o.console == "series-x" {
        ROOMY_GB
    } else if o.texture_detail < 2 || o.rt_shadows {
        FULL_TEXTURES_GB
    } else {
        0
    }
}

pub fn too_small(p: &Preset, f: &Facts) -> Option<String> {
    if p.card_gb == 0 {
        return None;
    }
    if f.shared_memory {
        return Some("This may be too much for your PC, because its graphics have no memory of their own.".into());
    }
    let gb = f.video_memory_gb.filter(|&gb| gb < p.card_gb)?;
    Some(format!("Your graphics card has {gb} GB of video memory and this is made for {} GB or more. You can try it, but textures can stay blurry and the game can stutter.", p.card_gb))
}

fn line(label: &'static str, value: &str, lower: bool) -> Line {
    Line { label, value: value.into(), lower }
}

fn lines(p: &Preset) -> Vec<Line> {
    let detail = match p.detail {
        "medium" | "more-fps" => "A little lighter",
        "series-s" | "series-x" => "As on console",
        "maximum" => "Highest",
        "low" | "high-fps" => "Lower",
        "max" | "max-fps" => "Lowest",
        _ => "Higher",
    };
    let upscaling = match p.upscaling {
        "console" => "Default",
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
    let shadows = match p.detail {
        "series-s" | "series-x" => "As on console",
        "cinematic" => "On",
        _ if p.rt_shadows => "On",
        _ => "Off",
    };
    let distance = p.draw.unwrap_or(match p.detail {
        "low" => "Shorter",
        "maximum" => "Farther",
        _ => "As on console",
    });
    let rate = p.fps_cap.map_or("Your choice".to_string(), |n| n.to_string());
    vec![
        line("Console profile", if p.console == "series-x" { "Series X" } else { "Series S" }, false),
        line("World detail", detail, matches!(p.detail, "low" | "max" | "medium") || is_faster(p)),
        line("Draw distance", distance, p.draw.is_some() || p.detail == "low"),
        line("People and traffic", p.streets.unwrap_or("As in the game"), p.streets.is_some()),
        line("Upscaler mode", upscaling, matches!(p.upscaling, "balanced" | "performance" | "ultraperformance")),
        line("Texture detail", textures, p.texture_detail > 0),
        line("Ray-traced moving shadows", shadows, shadows == "Off"),
        line("Frame generation", frames, p.frame_gen.is_some()),
        line("Frame rate limit", &rate, p.fps_cap.is_some()),
    ]
}

pub fn list() -> Vec<Info> {
    let mut out: Vec<Info> = PRESETS
        .iter()
        .map(|p| Info { id: p.id, name: p.name, group: p.group, description: p.description, gives_up: p.gives_up, for_whom: p.for_whom, lines: lines(p), levels: graphics(p).levels })
        .collect();
    out.push(Info {
        id: CUSTOM,
        name: "Custom",
        group: "",
        description: "Your own mix of settings. Pick a preset to go back to a known setup.",
        gives_up: "",
        for_whom: "",
        lines: Vec::new(),
        levels: BTreeMap::new(),
    });
    out
}

pub fn status(cfg: &Config, specs: &Specs) -> Status {
    let (o, saved) = (&cfg.options, &cfg.presets);
    let plain = enhancements::look(cfg).is_empty();
    let facts = crate::hardware::facts_here(specs);
    let plans = best::plans(cfg, &facts, "");
    let best = [Wish::Balanced, Wish::Smoother, Wish::BestPicture, Wish::Lighter, Wish::Lightest].into_iter().find(|w| plans.iter().any(|p| p.on && p.wish == *w));
    let (recommended, reason) = recommend(&facts);
    let too_small = PRESETS.iter().filter_map(|p| Some((p.id, too_small(p, &facts)?))).collect();
    Status { current: if plain { current(o) } else { CUSTOM }.into(), chosen: saved.chosen.clone(), recommended: recommended.id.into(), reason, best, can_undo: saved.undo.is_some(), own: is_own(o, plain, &facts), mine: mine_waits(cfg), too_small }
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
    let options = crate::launch::with_game_choices(options);
    let facts = crate::hardware::facts_here(crate::specs());
    let cfg = Config::try_update(|cfg| {
        let before = Undo::of(&options, &cfg.presets);
        let (mut next, mut saved) = (options, cfg.presets.clone());
        apply(preset, &mut next, &mut saved);
        saved.undo = Some(Box::new(before));
        choose(cfg, next, saved, &facts)
    })?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
}

pub fn is_own(o: &Options, plain: bool, f: &Facts) -> bool {
    !plain || current(o) == CUSTOM && !best::fitted(o, f)
}

fn with_picture_of(now: &Options, mine: &Options) -> Options {
    let mut graphics = mine.graphics.clone();
    graphics.gamma = now.graphics.gamma;
    graphics.fsr_sharpness = now.graphics.fsr_sharpness;
    let (theirs, now) = (mine.clone(), now.clone());
    Options {
        graphics,
        preset: theirs.preset,
        console: theirs.console,
        resolution: theirs.resolution,
        upscaler: theirs.upscaler,
        dlss: theirs.dlss,
        dlss_model: theirs.dlss_model,
        sharpening: theirs.sharpening,
        texture_detail: theirs.texture_detail,
        texture_auto: theirs.texture_auto,
        texture_near: theirs.texture_near,
        rt_shadows: theirs.rt_shadows,
        kept_mips_mb: theirs.kept_mips_mb,
        stream_budget_mb: theirs.stream_budget_mb,
        frame_gen: theirs.frame_gen,
        frame_gen_x: theirs.frame_gen_x,
        fsr_multi: theirs.fsr_multi,
        even_steps: theirs.even_steps,
        frame_pacing: theirs.frame_pacing,
        hudless: theirs.hudless,
        fps_cap: theirs.fps_cap,
        ..now
    }
}

fn mine_on(cfg: &Config) -> Option<(Options, Undo)> {
    let mine = cfg.presets.mine.as_deref()?.clone();
    Some((usable(with_picture_of(&cfg.options, &mine.options), &cfg.options), mine))
}

fn mine_waits(cfg: &Config) -> bool {
    let text = |o: &Options| serde_json::to_value(o).ok();
    mine_on(cfg).is_some_and(|(options, mine)| text(&options) != text(&cfg.options) || mine.look != enhancements::look(cfg))
}

pub fn remember(saved: &mut Saved, before: &Undo, f: &Facts) {
    if is_own(&before.options, before.look.is_empty(), f) {
        saved.mine = Some(Box::new(before.clone()));
    }
}

pub fn seeks_mine(cfg: &Config) -> bool {
    cfg.presets.mine.is_none() && cfg.presets.undo.is_some()
}

pub fn find_mine(cfg: &mut Config, f: &Facts) -> bool {
    let Some(before) = cfg.presets.undo.clone().filter(|_| cfg.presets.mine.is_none()) else { return false };
    remember(&mut cfg.presets, &before, f);
    cfg.presets.mine.is_some()
}

pub fn take_mine(cfg: &mut Config, options: Options, f: &Facts) -> Result<(), String> {
    cfg.options = options;
    let (next, mine) = mine_on(cfg).ok_or("There are no settings of your own yet.")?;
    let mut before = Undo::of(&cfg.options, &cfg.presets);
    before.look = enhancements::look(cfg);
    enhancements::set_look(cfg, &mine.look)?;
    remember(&mut cfg.presets, &before, f);
    cfg.presets.chosen = mine.chosen;
    cfg.presets.kept_frame_gen = mine.kept_frame_gen;
    cfg.presets.kept_fps_cap = mine.kept_fps_cap;
    cfg.presets.undo = Some(Box::new(before));
    cfg.options = next;
    Ok(())
}

pub fn choose(cfg: &mut Config, options: Options, mut saved: Saved, f: &Facts) -> Result<(), String> {
    let mut before = saved.undo.take().unwrap_or_else(|| Box::new(Undo::of(&cfg.options, &cfg.presets)));
    before.look = enhancements::look(cfg);
    enhancements::set_look(cfg, &BTreeSet::new())?;
    saved.mine = cfg.presets.mine.take();
    remember(&mut saved, &before, f);
    saved.undo = Some(before);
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

pub(crate) fn usable(mut old: Options, now: &Options) -> Options {
    crate::picture::drop_unknown(&mut old.graphics);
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
    saved.chosen = u.chosen;
    saved.kept_frame_gen = u.kept_frame_gen;
    saved.kept_fps_cap = u.kept_fps_cap;
    Some(u.options)
}

fn reset_shared(cfg: &Config) -> Result<(), String> {
    let data = cfg.data_dir();
    for (key, value) in crate::engine_ini::get(&data) {
        let usual = match key.as_str() {
            "reflex" => continue,
            "game_language" => "default",
            _ => "off",
        };
        if value.is_some_and(|v| v != usual && v != "default") {
            crate::engine_ini::set(&data, &key, usual)?;
        }
    }
    if crate::controls::aim_speed(cfg).is_some() {
        crate::controls::set_aim_speed(cfg, "1")?;
    }
    crate::menu_rows::reset(cfg)
}

#[tauri::command]
pub fn presets_reset(shared: State<Arc<Shared>>) -> Result<Options, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy {
        return Err(shared.busy_text("Close the game first, then reset the options."));
    }
    if crate::launch::game_running() {
        return Err("Close the game first, then reset the options.".into());
    }
    crate::launch::keep_picture();
    let facts = crate::hardware::facts_here(crate::specs());
    reset_shared(&Config::load())?;
    let cfg = Config::try_update(|cfg| reset(cfg, &facts))?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
}

#[tauri::command]
pub fn presets_mine(options: Options, shared: State<Arc<Shared>>) -> Result<Options, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy {
        return Err(shared.busy_text("Close the game first, then change the setting."));
    }
    if crate::launch::game_running() {
        return Err("Close the game first, then change the setting.".into());
    }
    options.validate()?;
    let options = crate::launch::with_game_choices(options);
    let facts = crate::hardware::facts_here(crate::specs());
    let cfg = Config::try_update(|cfg| take_mine(cfg, options, &facts))?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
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
    crate::launch::keep_picture();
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

    fn sent_by(ids: &[&str]) -> String {
        let mut out = String::new();
        for &id in ids {
            for (vendor, card, vram) in [("NVIDIA", "NVIDIA GeForce RTX 2060 SUPER", 8_000), ("AMD", "AMD Radeon RX 9070 XT", 16_000), ("AMD", "AMD Radeon RX 6600", 8_000), ("Intel", "Intel Arc A770", 16_000)] {
                let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-speed-floor-none"), ..Default::default() };
                if let Some(p) = find(id) {
                    apply(p, &mut cfg.options, &mut cfg.presets);
                }
                let mut specs = pc("Intel Core i5", 12, 16_000, card, vram);
                specs.gpu.as_mut().unwrap().vendor = vendor.into();
                out.push_str(&format!("# {id} on {card}\n"));
                for (section, key, value) in crate::game_settings::engine_values(&cfg.options) {
                    out.push_str(&format!("{section} {key} = {value}\n"));
                }
                for (key, value) in crate::game_settings::values(&cfg.options) {
                    out.push_str(&format!("{key} = {value}\n"));
                }
                for (key, value) in crate::one_setting::whole(&cfg, &specs) {
                    if !["_DIR", "_PATH", "_DLL", "_INI"].iter().any(|part| key.contains(part)) {
                        out.push_str(&format!("{key} = {value}\n"));
                    }
                }
            }
        }
        out
    }

    fn by_pc<'a>(lines: impl IntoIterator<Item = &'a str>) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
        let mut out: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        let mut pc = "";
        for line in lines {
            if line.starts_with("# ") {
                pc = line;
            }
            assert!(out.entry(pc).or_default().insert(line), "{pc}: {line}");
        }
        out
    }

    fn changed_by(choices: &[serde_json::Value]) -> String {
        let usual = Config { install_dir: std::env::temp_dir().join(format!("leila-kept-choices-{}", std::process::id())), settings_version: 22, ..Default::default() };
        crate::download::fake_streamline(&crate::launch::streamline_dir(&usual));
        crate::download::fake_xess(&crate::launch::xess_dir(&usual));
        let pcs = [
            ("NVIDIA", "GeForce GTX 1660"),
            ("NVIDIA", "GeForce RTX 2060 SUPER"),
            ("NVIDIA", "GeForce RTX 3070"),
            ("NVIDIA", "GeForce RTX 4070"),
            ("NVIDIA", "GeForce RTX 5080"),
            ("AMD", "Radeon RX 9070 XT"),
            ("AMD", "Radeon RX 6600"),
            ("Intel", "Arc A770"),
        ]
        .map(|(vendor, card)| {
            let mut specs = pc("Intel Core i5", 12, 16_000, &format!("{vendor} {card}"), 8_000);
            specs.gpu.as_mut().unwrap().vendor = vendor.into();
            (card, specs)
        });
        let lines = |cfg: &Config, specs: &Specs| {
            let mut all: BTreeSet<String> = crate::game_settings::engine_values(&cfg.options).into_iter().map(|(s, k, v)| format!("{s} {k} = {v}")).collect();
            all.extend(crate::game_settings::values(&cfg.options).into_iter().map(|(k, v)| format!("{k} = {v}")));
            all.extend(crate::one_setting::whole(cfg, specs).into_iter().filter(|(k, _)| !["_DIR", "_PATH", "_DLL", "_INI"].iter().any(|p| k.contains(p))).map(|(k, v)| format!("{k} = {v}")));
            all
        };
        let plain = pcs.each_ref().map(|(_, specs)| lines(&usual, specs));
        let mut out = String::new();
        for choice in choices {
            let mut cfg = usual.clone();
            cfg.options = serde_json::from_value(choice.clone()).unwrap();
            cfg.options.validate().unwrap();
            upgrade(&mut cfg);
            let mut alike: Vec<(Vec<&str>, String)> = Vec::new();
            for ((card, specs), plain) in pcs.iter().zip(&plain) {
                let now = lines(&cfg, specs);
                let new_part = |l: &&String| ["LEILA_FRAME_CAP_PACE = 1", "LEILA_KEYBOARD_MOUSE = 0"].contains(&l.as_str()) || crate::switches::ON_IN_THE_ENGINE.iter().any(|k| **l == format!("{k} = 0"));
                let changes: String = plain.difference(&now).map(|l| format!("- {l}\n")).chain(now.difference(plain).filter(|l| !new_part(l)).map(|l| format!("+ {l}\n"))).collect();
                match alike.iter_mut().find(|(_, c)| *c == changes) {
                    Some((cards, _)) => cards.push(card),
                    None => alike.push((vec![card], changes)),
                }
            }
            out.push_str(&format!("# {choice}\n"));
            out.extend(alike.iter().map(|(cards, changes)| format!("@ {}\n{changes}", cards.join(", "))));
        }
        let _ = std::fs::remove_dir_all(&usual.install_dir);
        out
    }

    #[test]
    fn a_choice_made_in_2_3_starts_the_game_as_before() {
        let before = include_str!("../testdata/choices-2.3.txt").replace('\r', "");
        let choices: Vec<serde_json::Value> = before.lines().filter_map(|l| l.strip_prefix("# ")).map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(choices.len(), 148);
        assert_eq!(changed_by(&choices).lines().collect::<Vec<_>>(), before.lines().collect::<Vec<_>>());
    }

    fn heap_stays() -> Option<String> {
        crate::switches::heap_stays(&crate::engine::build()).map(|(k, v)| format!("{k} = {v}"))
    }

    #[test]
    fn the_speed_floor_is_unchanged() {
        let newer = |l: &str| crate::switches::PLAIN_SPEED_OFF.iter().any(|k| l.starts_with(&format!("{k} = ")));
        let free = ["LEILA_SSR_WAVEWIDE = 1", "LEILA_WATER_CLEAR = 1", "LEILA_WATER_UNWRITTEN = 1"];
        let now = sent_by(&["default", "very-low-memory", "low-memory", "console", "slow-processor"]);
        let memory = |l: &str| crate::switches::MEMORY_BACK.iter().any(|k| l == format!("{k} = 1"));
        let (given_back, now): (Vec<&str>, Vec<&str>) = now.lines().partition(|l| memory(l));
        assert_eq!(given_back.len(), 5 * 4 * 5);
        let stays = heap_stays();
        let (left_alone, now): (Vec<&str>, Vec<&str>) = now.into_iter().partition(|l| stays.as_deref() == Some(*l));
        assert_eq!(left_alone.len(), if stays.is_some() { 5 * 4 } else { 0 });
        let (speed, now): (Vec<&str>, Vec<&str>) = now.into_iter().partition(|l| newer(l));
        assert_eq!(speed.len(), 5 * 4 * 8);
        let (held, now): (Vec<&str>, Vec<&str>) = now.into_iter().partition(|l| *l == "LEILA_FRAME_CAP_PACE = 1");
        assert_eq!(held.len(), 4);
        let (added, same): (Vec<&str>, Vec<&str>) = now.into_iter().partition(|l| free.contains(l));
        assert_eq!(added.len(), 5 * (3 + 2 + 2 + 3));
        let before: Vec<&str> = include_str!("../testdata/speed-floor.txt").lines().collect();
        assert_eq!(by_pc(same), by_pc(before));
    }

    #[test]
    fn ultra_and_maximum_send_what_they_always_sent() {
        let now = sent_by(&["console-sharp", "maximum"]);
        let before: Vec<&str> = include_str!("../testdata/strong-presets.txt").lines().collect();
        let newer = |l: &&str| crate::switches::PLAIN_SPEED_OFF.iter().any(|k| l.starts_with(&format!("{k} = "))) || crate::switches::MEMORY_BACK.iter().any(|k| **l == format!("{k} = 1"));
        let stays = heap_stays();
        assert_eq!(by_pc(now.lines().filter(|l| !newer(l) && stays.as_deref() != Some(*l))), by_pc(before));
    }

    #[test]
    fn maximum_is_never_suggested() {
        for memory_gb in [8, 16, 32, 64, 128] {
            for video_memory_gb in [None, Some(4), Some(8), Some(12), Some(16), Some(24), Some(32)] {
                for rtx_series in [None, Some(3), Some(4), Some(5)] {
                    for slow_processor in [false, true] {
                        let f = Facts { shared_memory: false, memory_gb, video_memory_gb, rtx_series, slow_processor, power: rtx_series.map_or(0, |s| s + 1), ..Default::default() };
                        assert_ne!(recommend(&f).0.id, "maximum");
                    }
                }
            }
        }
    }

    #[test]
    fn the_series_x_picture_keeps_the_console_level_where_ours_is_lower() {
        let mut o = Options::default();
        apply(find("console-sharp").unwrap(), &mut o, &mut Saved::default());
        let sent: std::collections::HashMap<_, _> = crate::game_settings::engine_values(&o).into_iter().map(|(_, k, v)| (k, v)).collect();
        for (key, _) in crate::picture::SERIES_X {
            assert_eq!(sent[key], "default", "{key}");
        }
        for (key, ours) in [("lighting_quality", "high"), ("tree_quality", "medium"), ("texture_streaming_quality", "high"), ("water_tessellation_quality", "medium"), ("volumetrics_lighting_quality", "medium")] {
            assert_eq!(sent[key], ours, "{key}");
        }
    }

    #[test]
    fn settings_without_a_choice_are_quality_light() {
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
        for id in PRESETS.iter().map(|p| p.id).chain(["console"]) {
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
            |o| o.texture_auto = true,
            |o| o.texture_near = true,
            |o| o.dlss = "quality".into(),
        ] {
            let mut o = Options::default();
            change(&mut o);
            assert_eq!(current(&o), CUSTOM);
        }
    }

    fn card(vram: u64) -> Specs {
        pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 4060", vram)
    }

    fn sent(o: &Options) -> BTreeMap<&'static str, String> {
        crate::game_settings::engine_values(o).into_iter().map(|(_, k, v)| (k, v)).collect()
    }

    fn applied(id: &str) -> Options {
        let mut o = Options::default();
        apply(find(id).unwrap(), &mut o, &mut Saved::default());
        o.validate().unwrap();
        o
    }

    const RELEASED: &str = r#"{"theme":"winter","options":{"preset":"medium","console":"series-s","resolution":"1440","upscaler":"auto","dlss":"quality","dlssModel":"newest","frameGen":"off","frameGenX":2,"framePacing":"streamline","fpsCap":30,"textureDetail":0,"watchdogOff":true,"profileRun":false,"modMenu":true,"rtShadows":true,"fullscreen":true,"hdr":false,"mouseKeyboard":true,"englishKeyboard":true,"starterPipelines":null,"graphics":{"detailDistance":1.0,"grass":0.45,"smallObjects":1.0,"decorations":1,"textureSharpness":-0.5,"fog":"standard","longShadows":false,"particleShadows":false,"tintedShadows":false,"ambientOcclusion":2,"waterReflections":"medium","screenReflections":false,"motionBlur":false,"motionBlurStrength":1.0,"sharpen":true,"sharpenStrength":1.0,"fsrSharpness":0.2,"treeTessellation":false,"damageModels":true,"gamma":18}}}"#;

    #[test]
    fn an_update_keeps_every_setting_from_the_released_version() {
        let old: serde_json::Value = serde_json::from_str(RELEASED).unwrap();
        let mut cfg: Config = serde_json::from_str(RELEASED).unwrap();
        cfg.install_dir = std::env::temp_dir().join(format!("leila-upgrade-{}", std::process::id()));
        let before = (text(&cfg.options), sent(&cfg.options));
        assert_eq!(cfg.settings_version, 0);
        upgrade(&mut cfg);
        assert_eq!(cfg.settings_version, crate::config::SETTINGS_VERSION);
        assert_eq!((text(&cfg.options), sent(&cfg.options)), before);
        let now = serde_json::to_value(&cfg.options).unwrap();
        for (key, value) in old["options"].as_object().unwrap().iter().filter(|(k, _)| !["graphics", "profileRun", "englishKeyboard", "starterPipelines"].contains(&k.as_str())) {
            assert_eq!(&now[key], value, "{key}");
        }
        for (key, value) in old["options"]["graphics"].as_object().unwrap() {
            let same = match (now["graphics"][key].as_f64(), value.as_f64()) {
                (Some(a), Some(b)) => (a - b).abs() < 0.001,
                _ => &now["graphics"][key] == value,
            };
            assert!(same, "{key}");
        }
        let s = status(&cfg, &card(16_000));
        assert_eq!((s.current.as_str(), s.recommended.as_str(), s.can_undo), (CUSTOM, "quality", false));
    }

    #[test]
    fn a_saved_preset_stays_after_an_update_picked_or_given() {
        for vram in [4_000, 6_000, 8_000, 12_000, 16_000] {
            for id in ["console", "console-sharp", "low-memory", "very-low-memory", "slow-processor", "maximum"] {
                for chosen in ["", id] {
                    for version in [0, crate::config::SETTINGS_VERSION] {
                        let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-kept-none"), settings_version: version, ..Default::default() };
                        apply(find(id).unwrap(), &mut cfg.options, &mut cfg.presets);
                        cfg.presets.chosen = chosen.into();
                        let mut cfg: Config = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
                        let before = serde_json::to_string(&(&cfg.options, &cfg.presets)).unwrap();
                        upgrade(&mut cfg);
                        assert_eq!(serde_json::to_string(&(&cfg.options, &cfg.presets)).unwrap(), before);
                        assert_eq!(status(&cfg, &card(vram)).current, id);
                    }
                }
            }
        }
    }

    #[test]
    fn presets_saved_by_the_last_release_send_the_same_picture() {
        for (id, detail, console, scale, textures, shown) in [
            ("very-low-memory", "low", "series-s", "performance", 2, "very-low-memory"),
            ("low-memory", "medium", "series-s", "performance", 2, "low-memory"),
            ("console", "medium", "series-s", "console", 1, "console"),
            ("slow-processor", "low", "series-s", "console", 1, "slow-processor"),
            ("console-sharp", "medium", "series-x", "console", 0, CUSTOM),
        ] {
            let graphics = if detail == "low" {
                r#"{"detailDistance":0.5,"grass":0.2,"smallObjects":2.0,"decorations":2,"textureSharpness":0.0,"ambientOcclusion":1,"waterReflections":"low","sharpen":false}"#
            } else {
                r#"{"detailDistance":1.0,"grass":0.5,"smallObjects":1.0,"decorations":1,"textureSharpness":-1.5,"ambientOcclusion":2,"waterReflections":"medium","sharpen":true}"#
            };
            let saved = format!(r#"{{"settingsVersion":22,"presets":{{"chosen":"{id}","moved":true}},"options":{{"preset":"{detail}","console":"{console}","dlss":"{scale}","textureDetail":{textures},"streamBudgetMb":0,"graphics":{graphics}}}}}"#);
            let mut cfg: Config = serde_json::from_str(&saved).unwrap();
            cfg.install_dir = std::env::temp_dir().join("leila-last-release-none");
            cfg.options.validate().unwrap();
            let before = text(&cfg.options);
            upgrade(&mut cfg);
            assert_eq!(text(&cfg.options), before, "{id}");
            let now = sent(&cfg.options);
            let (grass, objects) = if detail == "low" { ("0.25", "0.5") } else { ("0.5", "1") };
            assert_eq!((now["grass_lod"].as_str(), now["object_detail_distance"].as_str(), now["mirror_quality"].as_str()), (grass, objects, "medium"), "{id}");
            assert!(crate::picture::DIALS.iter().all(|key| !now.contains_key(key)), "{id}");
            let s = status(&cfg, &card(16_000));
            assert_eq!((s.current.as_str(), s.chosen.as_str()), (shown, id));
        }
    }

    #[test]
    fn a_new_install_starts_on_what_fits_the_card() {
        for (vram, id, frame_gen) in [(6_000, "low-memory", "off"), (8_000, "console", "dlss"), (9_000, "console", "dlss"), (10_000, "quality", "dlss"), (12_000, "quality", "dlss"), (16_000, "quality", "dlss")] {
            let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-start-none"), ..Default::default() };
            start(&mut cfg.options, &mut cfg.presets, &crate::hardware::facts_of(&card(vram)));
            cfg.options.validate().unwrap();
            let s = status(&cfg, &card(vram));
            assert_eq!((s.chosen.as_str(), s.recommended.as_str(), cfg.options.frame_gen.as_str()), (id, id, frame_gen), "{vram}");
            assert!(!s.too_small.contains_key(id), "{vram}");
        }
    }

    #[test]
    fn a_preset_turns_automatic_texture_detail_off() {
        for p in &PRESETS {
            let mut o = Options { texture_auto: true, texture_near: true, ..Default::default() };
            apply(p, &mut o, &mut Saved::default());
            assert!(!o.texture_auto && !o.texture_near && matches(p, &o), "{}", p.id);
        }
    }

    #[test]
    fn a_reset_also_puts_the_options_kept_by_the_game_back() {
        let cfg = Config { install_dir: std::env::temp_dir().join(format!("leila-reset-shared-{}", std::process::id())), ..Default::default() };
        let _ = std::fs::remove_dir_all(&cfg.install_dir);
        reset_shared(&cfg).unwrap();
        assert!(!cfg.install_dir.exists());
        let data = cfg.data_dir();
        let changed = [("turn_fix", "on"), ("no_letterbox", "on"), ("antilag2", "on"), ("first_person", "on"), ("game_language", "de-de"), ("reflex", "on")];
        for (key, value) in changed {
            crate::engine_ini::set(&data, key, value).unwrap();
        }
        crate::controls::set_aim_speed(&cfg, "0.5").unwrap();
        reset_shared(&cfg).unwrap();
        for (key, value) in crate::engine_ini::get(&data) {
            let usual = match key.as_str() {
                "reflex" => "on",
                "game_language" => "default",
                _ => "off",
            };
            assert_eq!(value.as_deref(), Some(usual), "{key}");
        }
        assert_eq!(crate::controls::aim_speed(&cfg), None);
        std::fs::remove_dir_all(&cfg.install_dir).unwrap();
    }

    #[test]
    fn a_small_card_is_warned() {
        let warned = |s: &Specs| status(&Config { install_dir: std::env::temp_dir().join("leila-warn-none"), ..Default::default() }, s).too_small;
        let eight = warned(&card(8_000));
        assert_eq!(eight.keys().copied().collect::<Vec<_>>(), ["cinematic", "console-sharp", "maximum"]);
        assert!(eight["console-sharp"].starts_with("Your graphics card has 8 GB of video memory and this is made for 10 GB or more."));
        assert_eq!(warned(&card(10_000)).keys().copied().collect::<Vec<_>>(), ["cinematic", "maximum"]);
        assert!(warned(&card(16_000)).is_empty());
        assert_eq!(warned(&card(4_000)).len(), PRESETS.len() - 1);
        let mut shared = card(2_000);
        shared.gpu.as_mut().unwrap().integrated = true;
        assert!(!warned(&shared).contains_key("very-low-memory") && warned(&shared).contains_key("max-fps"));
        shared.gpu = None;
        assert!(warned(&shared).is_empty());
    }

    #[test]
    fn quality_leaves_every_picture_level_to_the_game() {
        for id in ["quality", "sharp"] {
            let o = applied(id);
            for (key, value) in sent(&o) {
                if key != "gamma" {
                    assert_eq!(value, crate::picture::CONSOLE, "{id}: {key}");
                }
            }
            assert_eq!((o.console.as_str(), o.texture_detail, o.fps_cap), ("series-s", 0, 0));
        }
        assert_eq!(crate::launch::render_scale(&applied("quality").dlss), "0.667");
        assert_eq!(crate::launch::render_scale(&applied("sharp").dlss), "0.77");
    }

    #[test]
    fn the_faster_presets_change_only_what_their_text_says() {
        let full = sent(&applied("quality"));
        for (id, scale, textures, draw, streets, lower) in [("max-fps", "0.5", 1, "50%", "40%", 19), ("performance", "0.58", 0, "70%", "50%", 13), ("balanced", "0.667", 0, "80%", "75%", 7)] {
            let o = applied(id);
            assert_eq!((crate::launch::render_scale(&o.dlss), o.texture_detail, o.console.as_str()), (scale, textures, "series-s"), "{id}");
            let mut wanted = full.clone();
            let lowered: BTreeMap<_, _> = sent(&o).into_iter().filter(|(k, v)| !crate::picture::DIALS.contains(k) && full.get(k) != Some(v)).collect();
            assert_eq!(lowered.len(), lower, "{id}");
            wanted.extend(lowered);
            wanted.extend([("draw_scale", draw.to_string()), ("crowd_density", streets.to_string()), ("traffic_density", streets.to_string())]);
            assert_eq!(sent(&o), wanted, "{id}");
            let p = find(id).unwrap();
            let shown: Vec<_> = lines(p).into_iter().map(|l| (l.label, l.value)).collect();
            assert!(shown.contains(&("Draw distance", draw.into())) && shown.contains(&("People and traffic", streets.into())));
        }
    }

    #[test]
    fn each_faster_preset_is_lighter_than_the_one_before() {
        let weight = |v: &str| match v {
            "off" | "low" => 0.0,
            "medium" => 1.0,
            "high" => 2.0,
            "default" | "on" => 9.0,
            "256" | "128" => 0.0,
            other => other.parse::<f32>().unwrap(),
        };
        let heavier_is_lower = ["small_cull_threshold", "decoration_texture_shift"];
        let sets = ["quality", "balanced", "performance", "max-fps"].map(|id| sent(&applied(id)));
        for pair in sets.windows(2) {
            for (key, value) in pair[0].iter().filter(|(k, _)| !crate::picture::DIALS.contains(k) && **k != "gamma") {
                let next = &pair[1][key];
                if heavier_is_lower.contains(key) {
                    assert!(value == "default" || next == value, "{key}");
                } else {
                    assert!(weight(next) <= weight(value), "{key}: {value} then {next}");
                }
            }
            assert_ne!(pair[0], pair[1]);
        }
    }

    #[test]
    fn a_faster_preset_from_before_gets_the_lower_levels() {
        for p in PRESETS.iter().filter(|p| is_faster(p)) {
            let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-faster-none"), settings_version: 24, ..Default::default() };
            apply(&Preset { detail: "series-s", ..*p }, &mut cfg.options, &mut cfg.presets);
            cfg.options.graphics.gamma = 20;
            cfg.options.graphics.extras.insert("rain".into());
            assert_eq!(current(&cfg.options), CUSTOM);
            let mut changed = cfg.clone();
            changed.options.graphics.levels.insert("mirror_quality".into(), "ultra".into());
            upgrade(&mut cfg);
            cfg.options.validate().unwrap();
            assert_eq!((current(&cfg.options), cfg.options.graphics.gamma), (p.id, 20));
            assert!(cfg.options.graphics.extras.contains("rain"));
            let own = text(&changed.options);
            upgrade(&mut changed);
            assert_eq!(text(&changed.options), own, "{}", p.id);
        }
    }

    #[test]
    fn cinematic_is_the_series_x_with_some_levels_raised() {
        let (o, x, max) = (applied("cinematic"), applied("console-sharp"), sent(&applied("maximum")));
        assert_eq!((o.console.as_str(), o.fps_cap, o.texture_detail, o.dlss.as_str()), ("series-x", 30, 0, x.dlss.as_str()));
        let (now, x) = (sent(&o), sent(&x));
        assert_eq!(now["rt_dynamic_shadows"], "on");
        let raised: Vec<_> = now.iter().filter(|(k, v)| x.get(*k) != Some(*v)).map(|(k, _)| *k).collect();
        assert_eq!(raised.len(), crate::picture::CINEMATIC.len() + 1);
        assert!(raised.len() < max.iter().filter(|(k, v)| x.get(*k) != Some(*v)).count());
    }

    #[test]
    fn new_presets_leave_frame_generation_to_the_player() {
        for id in ["max-fps", "performance", "balanced", "quality", "sharp", "cinematic"] {
            for choice in ["off", "fsr", "dlss", "xess", "mvfg", "ditto"] {
                let mut o = Options { frame_gen: choice.into(), ..Default::default() };
                apply(find(id).unwrap(), &mut o, &mut Saved::default());
                assert_eq!(o.frame_gen, choice, "{id}");
            }
        }
    }

    #[test]
    fn picking_any_preset_and_undoing_it_gives_back_the_old_setup() {
        let mut mine: Config = serde_json::from_str(RELEASED).unwrap();
        mine.install_dir = std::env::temp_dir().join("leila-undo-none");
        mine.options.graphics.levels.insert("crowd_density".into(), "25%".into());
        for from in [mine, Config { install_dir: std::env::temp_dir().join("leila-undo-none"), ..Default::default() }] {
            for p in &PRESETS {
                let mut cfg = from.clone();
                let (mut next, mut saved) = (cfg.options.clone(), cfg.presets.clone());
                apply(p, &mut next, &mut saved);
                next.validate().unwrap();
                choose(&mut cfg, next, saved, &Facts::default()).unwrap();
                assert_eq!(status(&cfg, &card(16_000)).current, p.id);
                go_back(&mut cfg).unwrap();
                assert_eq!((text(&cfg.options), &cfg.presets.chosen), (text(&from.options), &from.presets.chosen), "{}", p.id);
            }
        }
    }

    fn owner_class() -> Facts {
        Facts { screen: (1920, 1080), ..crate::hardware::facts_of(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 2060 SUPER", 8_006)) }
    }

    fn own_set(f: &Facts) -> Options {
        let mut o = Options::default();
        best::fit(f, Wish::Balanced, &mut o, &mut Saved::default());
        o.frame_gen = "fsr".into();
        o.frame_gen_x = 4;
        o.fsr_multi = true;
        o.graphics.motion_blur = false;
        o.sharpening = 0.0;
        o
    }

    #[test]
    fn a_set_of_the_player_survives_every_preset_and_comes_back() {
        let f = owner_class();
        let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-mine-none"), options: own_set(&f), ..Default::default() };
        let own = cfg.options.clone();
        assert!(is_own(&own, true, &f) && !mine_waits(&cfg));
        for id in ["max-fps", "quality", "maximum", "console"] {
            let (mut next, mut saved) = (cfg.options.clone(), cfg.presets.clone());
            apply(find(id).unwrap(), &mut next, &mut saved);
            choose(&mut cfg, next, saved, &f).unwrap();
            assert!(!is_own(&cfg.options, true, &f), "{id}");
            assert_eq!(text(&cfg.presets.mine.as_ref().unwrap().options), text(&own), "{id}");
        }
        let now = cfg.options.clone();
        best::take(&mut cfg, &f, Wish::Smoother, now).unwrap();
        cfg.options.graphics.gamma = 20;
        cfg.options.invert_mouse = true;
        cfg = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        cfg.install_dir = std::env::temp_dir().join("leila-mine-none");
        upgrade(&mut cfg);
        assert!(mine_waits(&cfg));
        let now = cfg.options.clone();
        take_mine(&mut cfg, now.clone(), &f).unwrap();
        let mut wanted = own.clone();
        wanted.graphics.gamma = 20;
        wanted.invert_mouse = true;
        assert_eq!(text(&cfg.options), text(&wanted));
        assert!(!mine_waits(&cfg));
        go_back(&mut cfg).unwrap();
        assert_eq!(text(&cfg.options), text(&now));
        assert!(mine_waits(&cfg));
    }

    #[test]
    fn a_reset_and_a_newer_own_set_are_kept_too() {
        let f = owner_class();
        let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-mine-none"), options: own_set(&f), ..Default::default() };
        let first = text(&cfg.options);
        reset(&mut cfg, &f).unwrap();
        assert_eq!(text(&cfg.presets.mine.as_ref().unwrap().options), first);
        cfg.options.graphics.levels.insert("mirror_quality".into(), "high".into());
        let second = cfg.options.clone();
        take_mine(&mut cfg, second.clone(), &f).unwrap();
        assert_eq!(text(&cfg.presets.mine.as_ref().unwrap().options), text(&second));
        let now = cfg.options.clone();
        take_mine(&mut cfg, now, &f).unwrap();
        assert_eq!(text(&cfg.options), text(&second));
        let mut none = Config { install_dir: std::env::temp_dir().join("leila-mine-none"), ..Default::default() };
        assert!(take_mine(&mut none, Options::default(), &f).is_err());
    }

    #[test]
    fn an_own_set_of_the_version_before_is_found_in_its_undo() {
        let f = owner_class();
        let own = own_set(&f);
        let mut cfg = Config::default();
        cfg.presets.undo = Some(Box::new(Undo::of(&own, &Saved::default())));
        assert!(find_mine(&mut cfg, &f) && !find_mine(&mut cfg, &f));
        assert_eq!(text(&cfg.presets.mine.as_ref().unwrap().options), text(&own));
        let mut o = Options::default();
        apply(find("quality").unwrap(), &mut o, &mut Saved::default());
        let mut plain = Config::default();
        plain.presets.undo = Some(Box::new(Undo::of(&o, &Saved::default())));
        assert!(!find_mine(&mut plain, &f));
    }

    #[test]
    fn the_list_is_grouped_and_every_name_is_its_own() {
        let names: BTreeSet<_> = PRESETS.iter().map(|p| p.name).collect();
        assert_eq!(names.len(), PRESETS.len());
        assert!(PRESETS.iter().all(|p| ["speed", "console", "picture"].contains(&p.group)));
        for (id, name) in [("max-fps", "Max FPS"), ("performance", "High FPS"), ("balanced", "More FPS"), ("quality", "Quality")] {
            assert_eq!(find(id).unwrap().name, name);
        }
    }

    #[test]
    fn the_texts_say_what_the_values_do() {
        for p in &PRESETS {
            let all = format!("{} {} {}", p.description, p.gives_up, p.for_whom);
            for word in ["\u{2013}", "\u{2014}", " - ", "FPS", "fps", "upscal"] {
                assert!(!all.contains(word), "{}: {word}", p.id);
            }
            assert!([p.description, p.gives_up, p.for_whom].iter().all(|t| t.ends_with('.')), "{}", p.id);
            let gives = |word: &str| p.gives_up.contains(word);
            let (own, quality) = (sent(&applied(p.id)), sent(&applied(START)));
            assert_eq!(gives("texture detail"), p.texture_detail > 0, "{}", p.id);
            assert_eq!(gives("frame generation"), p.frame_gen == Some("off"), "{}", p.id);
            assert_eq!(gives("above the limit"), p.fps_cap.is_some(), "{}", p.id);
            assert_eq!(p.description.contains("limit of 30"), p.fps_cap == Some(30), "{}", p.id);
            assert_eq!(gives("people and traffic"), p.streets.is_some(), "{}", p.id);
            assert_eq!(gives("draw distance"), p.draw.is_some() || own["object_detail_distance"] == "0.5", "{}", p.id);
            assert_eq!(gives("sharpness"), crate::launch::render_scale(p.upscaling) < crate::launch::render_scale("quality"), "{}", p.id);
            assert_eq!(gives("grass"), matches!(own["grass_lod"].as_str(), "0.25" | "0.5"), "{}", p.id);
            assert_eq!(gives("mirror and water detail"), matches!(own["mirror_quality"].as_str(), "low" | "medium"), "{}", p.id);
            assert_eq!(gives("shadows"), own["rt_dynamic_shadows"] == "off" && own["shadow_particle_shadows"] == "off", "{}", p.id);
            assert_eq!(p.gives_up.starts_with("nothing."), own == quality && p.id == START, "{}", p.id);
            if p.card_gb >= FULL_TEXTURES_GB {
                assert!(p.for_whom.contains(&format!("{} GB of video memory or more", p.card_gb)), "{}", p.id);
            }
        }
    }

    #[test]
    fn a_reset_forgets_what_older_presets_held() {
        let dir = std::env::temp_dir().join("leila-reset-none");
        for vram in [4_000, 6_000, 8_000, 12_000] {
            let facts = crate::hardware::facts_of(&card(vram));
            let mut cfg = Config { install_dir: dir.clone(), ..Default::default() };
            for id in ["low-memory", "cinematic", "quality"] {
                let (mut next, mut saved) = (cfg.options.clone(), cfg.presets.clone());
                apply(find(id).unwrap(), &mut next, &mut saved);
                choose(&mut cfg, next, saved, &Facts::default()).unwrap();
            }
            cfg.options.frame_gen = "dlss".into();
            let before = text(&cfg.options);
            reset(&mut cfg, &facts).unwrap();
            let mut fresh = Config { install_dir: dir.clone(), options: Config::first().options, ..Default::default() };
            start(&mut fresh.options, &mut fresh.presets, &facts);
            assert_eq!(text(&cfg.options), text(&fresh.options), "{vram}");
            assert_eq!(cfg.presets.chosen, fresh.presets.chosen);
            assert_eq!((&cfg.presets.kept_frame_gen, cfg.presets.kept_fps_cap), (&fresh.presets.kept_frame_gen, fresh.presets.kept_fps_cap));
            assert_eq!(status(&cfg, &card(vram)).chosen, recommend(&facts).0.id);
            go_back(&mut cfg).unwrap();
            assert_eq!(text(&cfg.options), before);
        }
    }

    #[test]
    fn settings_of_a_newer_version_keep_all_that_this_one_knows() {
        let mut cfg = Config { settings_version: 99, ..Config::default() };
        cfg.options.overlay = "mini".into();
        cfg.options.graphics.gamma = 22;
        cfg.options.graphics.extras = ["rain", "from-the-future"].map(String::from).into();
        cfg.options.graphics.levels = crate::picture::levels(&[("mirror_quality", "ultra"), ("new_quality", "high"), ("grass_lod", "9")]);
        assert!(cfg.options.validate().is_err());
        upgrade(&mut cfg);
        cfg.options.validate().unwrap();
        assert_eq!((cfg.settings_version, cfg.options.overlay.as_str(), cfg.options.graphics.gamma), (99, "mini", 22));
        assert_eq!(cfg.options.graphics.extras, ["rain".to_string()].into());
        assert_eq!(cfg.options.graphics.levels, crate::picture::levels(&[("mirror_quality", "ultra")]));
        let same = text(&cfg.options);
        upgrade(&mut cfg);
        assert_eq!(text(&cfg.options), same);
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
        assert_eq!(pick(&pc("AMD Ryzen 7 7800X3D 8-Core Processor", 16, 32_000, "NVIDIA GeForce RTX 4070 SUPER", 12_000)), "ps5-pro");
        assert_eq!(pick(&pc("AMD Ryzen 7 7800X3D 8-Core Processor", 16, 32_000, "NVIDIA GeForce RTX 4080", 16_000)), "console-sharp");
        assert_eq!(pick(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 3060", 12_000)), "quality");
        assert_eq!(pick(&pc("AMD Ryzen 5 5600", 12, 32_000, "NVIDIA GeForce RTX 3080", 10_000)), "ps5-pro");
        assert_eq!(pick(&pc("Intel Core i5", 12, 8_000, "NVIDIA GeForce RTX 3060", 12_000)), "very-low-memory");
        let mut igpu = pc("AMD Ryzen 7 7840U", 16, 32_000, "AMD Radeon 780M", 2_000);
        igpu.gpu.as_mut().unwrap().integrated = true;
        assert_eq!(pick(&igpu), "very-low-memory");
        let mut unknown = pc("AMD Ryzen 5 5600", 12, 32_000, "", 0);
        unknown.gpu = None;
        assert_eq!(pick(&unknown), "console");
        let (_, reason) = recommend(&crate::hardware::facts_of(&pc("Intel Core i5", 12, 16_000, "NVIDIA GeForce RTX 2060", 6_000)));
        assert_eq!(reason, "Suggested for your PC: 6 GB Cards, because your graphics card has 6 GB of video memory.");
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
