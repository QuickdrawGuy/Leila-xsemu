use crate::config::{Config, Options};
use crate::launch::{self, Shared};
use crate::presets::{self, Facts, Preset, Saved, Undo};
use crate::{enhancements, picture};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Wish {
    Lightest,
    Lighter,
    Smoother,
    Balanced,
    BestPicture,
}

pub const LADDER: [Wish; 5] = [Wish::Lightest, Wish::Lighter, Wish::Smoother, Wish::Balanced, Wish::BestPicture];
pub const QUESTIONS: u32 = 3;

impl Wish {
    fn below(self) -> u32 {
        match self {
            Wish::Lightest => 2,
            Wish::Lighter => 1,
            _ => 0,
        }
    }

    fn light(self) -> bool {
        matches!(self, Wish::Lightest | Wish::Lighter | Wish::Smoother)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Felt {
    Slow,
    Good,
    Nicer,
}

const OWN: &[(&str, &str)] = &[
    ("directional_shadow_quality", "high"),
    ("shadow_grass_shadows", "high"),
    ("world_height_shadow_quality", "2"),
    ("local_shadow_quality", "high"),
    ("hair_gpu_memory_budget", "high"),
    ("hair_simulation_quality", "high"),
    ("fur_display_quality", "high"),
];
const LIGHT_FOG: &[(&str, &str)] = &[("volumetrics_quality", "medium")];

const DRAWN: [f32; 7] = [0.75, 0.75, 1.075, 1.25, 1.6, 2.35, 3.6];
const SHARES: [&str; 7] = ["ultraperformance", "performance", "balanced", "quality", "console", "ultraquality", "dlaa"];
const FULL_HD: u32 = 1920 * 1080;
const QHD_GB: u32 = 10;
const UHD_GB: u32 = 16;
const LEAST_DRAWN: f32 = 0.5;
const LITTLE_MEMORY_GB: u32 = 12;
const TEXTURE_MEMORY_GB: u32 = 15;
const SERIES_X_MEMORY_GB: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Limit {
    Shared,
    LittleMemory(u32),
    SmallCard(u32),
    Processor,
    Card,
}

fn limit(f: &Facts) -> Limit {
    if f.shared_memory {
        Limit::Shared
    } else if f.memory_gb < LITTLE_MEMORY_GB {
        Limit::LittleMemory(f.memory_gb)
    } else if let Some(gb) = f.video_memory_gb.filter(|&gb| gb < presets::FULL_TEXTURES_GB) {
        Limit::SmallCard(gb)
    } else if f.slow_processor {
        Limit::Processor
    } else {
        Limit::Card
    }
}

fn class(f: &Facts) -> u32 {
    let by_memory = match f.video_memory_gb {
        Some(gb) if gb >= presets::FULL_TEXTURES_GB => 2,
        _ => 1,
    };
    let most = match f.video_memory_gb {
        None => 1,
        Some(..8) => 2,
        Some(8..10) => 3,
        Some(10..12) => 4,
        Some(12..16) => 5,
        Some(16..) => 6,
    };
    if f.power == 0 { by_memory } else { f.power.min(most) }
}

fn roomy(f: &Facts) -> bool {
    f.video_memory_gb.is_some_and(|gb| gb >= presets::ROOMY_GB) && f.memory_gb >= TEXTURE_MEMORY_GB
}

fn detail(f: &Facts, wish: Wish) -> u32 {
    let most = if roomy(f) && f.memory_gb >= SERIES_X_MEMORY_GB { 4 } else { 3 };
    let usual = [1u32, 1, 2, 2, 3, 4, 4][class(f) as usize].min(most);
    let wanted = match (limit(f), wish) {
        (Limit::Processor, _) => 1,
        (_, Wish::Balanced) => usual,
        (_, Wish::BestPicture) => usual + 1,
        _ => usual.saturating_sub(1 + wish.below()),
    };
    wanted.clamp(1, most)
}

fn preset_of(f: &Facts, wish: Wish) -> &'static Preset {
    let id = match (limit(f), wish) {
        (Limit::Shared | Limit::LittleMemory(_) | Limit::SmallCard(..=4), _) => "very-low-memory",
        (Limit::SmallCard(_), w) if w.light() => "very-low-memory",
        (Limit::SmallCard(_), _) => "low-memory",
        (Limit::Processor, w) if w != Wish::BestPicture => "slow-processor",
        _ => match detail(f, wish) {
            4 => "console-sharp",
            3 => "ps5-pro",
            _ if roomy(f) => presets::START,
            _ => "console",
        },
    };
    presets::find(id).unwrap_or(&presets::PRESETS[0])
}

pub fn recommend(f: &Facts) -> (&'static Preset, String) {
    let preset = preset_of(f, Wish::Balanced);
    let because = match limit(f) {
        Limit::Shared => "your graphics share the PC's memory instead of having their own".to_string(),
        Limit::LittleMemory(gb) => format!("your PC has only {gb} GB of memory"),
        Limit::SmallCard(gb) => format!("your graphics card has {gb} GB of video memory"),
        Limit::Processor => "your processor has few cores for the game's busy streets".to_string(),
        Limit::Card => match (f.video_memory_gb, class(f)) {
            (None, _) => "Leila could not see how much video memory your graphics card has".to_string(),
            (Some(_), 4..) => "your graphics card is strong enough for it".to_string(),
            (Some(gb), _) if roomy(f) => format!("your graphics card has {gb} GB of video memory, enough for full textures"),
            (Some(gb), _) => format!("your graphics card has {gb} GB of video memory and this leaves it some room"),
        },
    };
    (preset, format!("Suggested for your PC: {}, because {because}.", preset.name))
}

pub fn size(choice: &str, screen: (u32, u32)) -> (u32, u32) {
    let text = match choice {
        "auto" if screen.0 == 0 => "1920x1080",
        "auto" => launch::screen_size(screen),
        other => launch::resolution(other),
    };
    text.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((1920, 1080))
}

fn pixels((w, h): (u32, u32)) -> u32 {
    w * h
}

fn output(now: &str, f: &Facts) -> String {
    if limit(f) == Limit::Shared {
        return "720".into();
    }
    let most = match (limit(f), class(f), f.video_memory_gb.unwrap_or(0)) {
        (Limit::Processor | Limit::Card, 5.., UHD_GB..) => 3840 * 2160,
        (Limit::Processor | Limit::Card, 3.., QHD_GB..) => 2560 * 1440,
        _ => FULL_HD,
    };
    let fits = if launch::wide_screen(f.screen) {
        let most = if class(f) >= 4 { most / 5 * 7 } else { most };
        Some("auto").filter(|c| pixels(size(c, f.screen)) <= most)
    } else {
        ["4k", "1440"].into_iter().find(|c| {
            let (w, h) = size(c, f.screen);
            w <= f.screen.0 && h <= f.screen.1 && w * h <= most
        })
    };
    match fits {
        Some(choice) if pixels(size(choice, f.screen)) > pixels(size(now, f.screen)) => choice.into(),
        _ => now.into(),
    }
}

fn share(target: f32, output: (u32, u32)) -> &'static str {
    let distance = |mode: &str| {
        let share: f32 = launch::render_scale(mode).parse().unwrap_or(1.0);
        let over = (pixels(output) as f32 / 1e6 * share * share / target).ln();
        if over > 0.0 { over * 1.5 } else { -over }
    };
    SHARES.into_iter().min_by(|a, b| distance(a).total_cmp(&distance(b))).unwrap_or("console")
}

fn upscaling(f: &Facts, wish: Wish, preset: &Preset, output: (u32, u32)) -> &'static str {
    let best = wish == Wish::BestPicture;
    match limit(f) {
        Limit::Shared if best => "quality",
        Limit::Shared => preset.upscaling,
        Limit::LittleMemory(_) | Limit::SmallCard(_) if best => share(DRAWN[1], output),
        Limit::LittleMemory(_) | Limit::SmallCard(_) if pixels(output) <= FULL_HD => preset.upscaling,
        Limit::LittleMemory(_) | Limit::SmallCard(_) => share(0.52, output),
        Limit::Processor | Limit::Card => {
            let part = match wish {
                Wish::Balanced => 1.0,
                Wish::BestPicture => 1.3,
                Wish::Smoother => 0.7,
                Wish::Lighter => 0.5,
                Wish::Lightest => 0.36,
            };
            let mode = share(DRAWN[class(f) as usize] * part, output);
            let small = pixels(output) as f32 / 1e6 * 0.333_f32.powi(2) < LEAST_DRAWN;
            if wish.below() > 0 && small && mode == "ultraperformance" { "performance" } else { mode }
        }
    }
}

fn upscaler(now: &str, f: &Facts) -> &'static str {
    match now {
        "dlss" if f.rtx_series.is_some() => "dlss",
        "fsr" if f.rtx_series.is_none() && !f.arc => "fsr",
        _ if f.arc => "xess",
        _ => "auto",
    }
}

pub fn fit(f: &Facts, wish: Wish, o: &mut Options, saved: &mut Saved) -> &'static Preset {
    let preset = preset_of(f, wish);
    presets::apply(preset, o, saved);
    let mut raise = |list: &[(&str, &str)]| o.graphics.levels.extend(picture::levels(list));
    match preset.id {
        "slow-processor" if wish.light() => raise(&[("draw_scale", "70%"), ("crowd_density", "50%"), ("traffic_density", "50%")]),
        "console" => {
            raise(LIGHT_FOG);
            if detail(f, wish) >= 2 {
                raise(OWN);
            }
        }
        presets::START if detail(f, wish) >= 2 => raise(OWN),
        "ps5-pro" => {
            raise(OWN);
            o.texture_detail = if roomy(f) { 0 } else { 1 };
        }
        "console-sharp" => {
            raise(picture::PS5_PRO);
            raise(OWN);
            o.graphics.extras.extend(picture::extras(picture::PS5_PRO_EXTRAS));
        }
        _ => {}
    }
    let mut fewer = |far: Option<&str>, streets: &str| {
        let far = far.map(|v| ("draw_scale", v));
        let list: Vec<_> = far.into_iter().chain([("crowd_density", streets), ("traffic_density", streets)]).collect();
        o.graphics.levels.extend(picture::levels(&list));
    };
    match (limit(f), wish) {
        (Limit::Processor, Wish::Lighter | Wish::Lightest) => fewer(Some("50%"), "40%"),
        (Limit::Card, Wish::Lighter) => fewer(Some("80%"), "75%"),
        (Limit::Card, Wish::Lightest) => fewer(Some("70%"), "50%"),
        (_, Wish::Lighter) => fewer(None, "75%"),
        (_, Wish::Lightest) => fewer(None, "50%"),
        _ => {}
    }
    o.resolution = output(&o.resolution, f);
    o.dlss = upscaling(f, wish, preset, size(&o.resolution, f.screen)).into();
    o.upscaler = upscaler(&o.upscaler, f).into();
    let cannot = o.frame_gen == "dlss" && f.rtx_series.is_none_or(|s| s < 3);
    if preset.frame_gen.is_none() && (cannot || o.frame_gen == "off" && wish != Wish::BestPicture) {
        o.frame_gen = if f.rtx_series.is_some_and(|s| s >= 4) { "dlss" } else { "fsr" }.into();
        o.frame_gen_x = 2;
    }
    preset
}

fn told(kind: &str) -> &str {
    match kind {
        "dlss" => "DLSS",
        "fsr" => "FSR",
        "xess" => "XeSS",
        "mvfg" => "MVFG",
        "ditto" => "DittoSR",
        "off" => "Game's own",
        _ => "Auto",
    }
}

fn changes(f: &Facts, was: &Options, now: &Options, own_picture: bool) -> Vec<String> {
    let mut out = Vec::new();
    if now.resolution != was.resolution {
        let (w, h) = size(&now.resolution, f.screen);
        out.push(format!("Changes the resolution to {w}x{h}."));
    }
    if now.upscaler != was.upscaler {
        out.push(format!("Changes the upscaler to {}.", told(&now.upscaler)));
    }
    match (was.frame_gen.as_str(), now.frame_gen.as_str()) {
        (a, b) if a == b => {}
        ("off", kind) => out.push(format!("Turns on {} frame generation.", told(kind))),
        (_, "off") => out.push("Turns off frame generation.".into()),
        (_, kind) => out.push(format!("Changes frame generation to {}.", told(kind))),
    }
    if now.fps_cap != was.fps_cap {
        out.push(if now.fps_cap > 0 { format!("Limits the frame rate to {}.", now.fps_cap) } else { "Takes the frame rate limit away.".into() });
    }
    if own_picture {
        out.push("Picture settings you changed yourself are replaced.".into());
    }
    out
}

fn reason(f: &Facts, wish: Wish, card: &str, o: &Options) -> Vec<String> {
    let (w, h) = size(&o.resolution, f.screen);
    let mut out = vec![if card.is_empty() { format!("This PC at {w}x{h}.") } else { format!("{card} at {w}x{h}.") }];
    if f.no_start {
        out.push("This graphics card is missing something the game needs, so it will probably not start.".into());
        return out;
    }
    let mut add = |text: &str| out.push(text.into());
    match (limit(f), wish) {
        (_, Wish::Lighter | Wish::Lightest) => add("Lighter than Performance, because it ran too slow."),
        (Limit::Shared, Wish::BestPicture) => add("Light settings, drawn sharper. The graphics share the PC's memory."),
        (Limit::Shared, _) => add("Light settings, because the graphics share the PC's memory."),
        (Limit::LittleMemory(gb), _) => add(&format!("Light settings, because this PC has {gb} GB of memory.")),
        (Limit::SmallCard(5..), Wish::Smoother) => add("The lightest settings, so the game runs smoother."),
        (Limit::SmallCard(gb), Wish::BestPicture) => add(&format!("As sharp as its {gb} GB of video memory allows.")),
        (Limit::SmallCard(gb), _) => add(&format!("Light settings that fit its {gb} GB of video memory.")),
        (Limit::Processor, Wish::Smoother) => add("Fewer things far away and quieter streets, because the processor has few cores."),
        (Limit::Processor, Wish::Balanced) => add("Fewer things far away, because the processor has few cores."),
        (Limit::Processor, Wish::BestPicture) => add("The usual distance and no frame rate limit, which asks more of the processor."),
        (Limit::Card, _) => {
            add(match detail(f, wish) {
                4 => "The world of the Series X with finer shadows and mirrors.",
                3 => "A rich picture with finer shadows and mirrors.",
                2 => "A rich picture with finer shadows.",
                _ => "A slightly lighter picture.",
            });
            match o.dlss.as_str() {
                "dlaa" => add("Drawn at full size."),
                "ultraquality" => add("Drawn sharper."),
                _ => {}
            }
            let balanced = upscaling(f, Wish::Balanced, preset_of(f, Wish::Balanced), (w, h));
            let same = detail(f, wish) == detail(f, Wish::Balanced) && o.dlss == balanced;
            match wish {
                Wish::BestPicture if same => add("Balanced already gives this PC its best picture."),
                Wish::Smoother => add("Lighter than Balanced, so the game runs smoother."),
                Wish::Balanced | Wish::Lighter | Wish::Lightest => {}
                Wish::BestPicture => add("Nicer to look at, but slower."),
            }
        }
    }
    out
}

pub fn fitted(o: &Options, f: &Facts) -> bool {
    let text = |o: &Options| serde_json::to_value(o).ok();
    LADDER.iter().any(|wish| {
        let mut next = o.clone();
        fit(f, *wish, &mut next, &mut Saved::default());
        text(&next) == text(o)
    })
}

fn own_picture(cfg: &Config, plans: &[Options]) -> bool {
    let text = |o: &Options| serde_json::to_value(&o.graphics).ok();
    let now = text(&cfg.options);
    !plans.iter().any(|o| text(o) == now)
        && !presets::PRESETS.iter().any(|p| {
            let mut o = cfg.options.clone();
            presets::apply(p, &mut o, &mut cfg.presets.clone());
            text(&o) == now
        })
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub wish: Wish,
    pub preset: &'static str,
    pub name: &'static str,
    pub reason: String,
    pub on: bool,
    pub options: Options,
}

pub fn plans(cfg: &Config, f: &Facts, card: &str) -> Vec<Plan> {
    let text = |o: &Options| serde_json::to_value(o).ok();
    let plain = enhancements::look(cfg).is_empty();
    let fitted = LADDER.map(|wish| {
        let mut options = cfg.options.clone();
        (wish, fit(f, wish, &mut options, &mut cfg.presets.clone()), options)
    });
    let own = own_picture(cfg, &fitted.iter().map(|(_, _, o)| o.clone()).collect::<Vec<_>>());
    fitted
        .into_iter()
        .map(|(wish, preset, options)| {
            let on = plain && text(&options) == text(&cfg.options);
            let mut reason = reason(f, wish, card, &options);
            reason.extend(changes(f, &cfg.options, &options, own));
            Plan { wish, preset: preset.id, name: preset.name, reason: reason.join(" "), on, options }
        })
        .collect()
}

pub fn take(cfg: &mut Config, f: &Facts, wish: Wish, options: Options) -> Result<(), String> {
    let before = Undo::of(&options, &cfg.presets);
    let (mut next, mut saved) = (options, cfg.presets.clone());
    fit(f, wish, &mut next, &mut saved);
    next.validate()?;
    saved.undo = Some(Box::new(before));
    presets::choose(cfg, next, saved, f)
}

pub fn first_answer(cfg: &mut Config, f: &Facts, wish: Option<Wish>, fixes: &[&str]) -> Result<(), String> {
    if !cfg.ask_wish {
        return Ok(());
    }
    let mut options = cfg.options.clone();
    options.fixes.extend(fixes.iter().map(|key| (key.to_string(), true)));
    match wish {
        Some(wish) if wish != Wish::Balanced => take(cfg, f, wish, options)?,
        _ => cfg.options = options,
    }
    cfg.ask_wish = false;
    Ok(())
}

fn change(f: &Facts, less: bool, from: &Options, to: &Options) -> String {
    let drawn = |o: &Options| pixels(size(&o.resolution, f.screen)) as f32 * launch::render_scale(&o.dlss).parse::<f32>().unwrap_or(1.0).powi(2);
    let level = |o: &Options, key: &str| o.graphics.levels.get(key).cloned();
    let mut parts = Vec::new();
    if drawn(to) != drawn(from) {
        parts.push(if less { "Softer picture." } else { "Sharper picture." });
    }
    if ["directional_shadow_quality", "local_shadow_quality"].iter().any(|k| level(from, k) != level(to, k)) {
        parts.push(if less { "Lighter shadows." } else { "Finer shadows." });
    }
    if from.texture_detail != to.texture_detail {
        parts.push(if to.texture_detail > from.texture_detail { "Lighter textures." } else { "Finer textures." });
    }
    if ["draw_scale", "crowd_density"].iter().any(|k| level(from, k) != level(to, k)) {
        parts.push(if less { "Quieter streets." } else { "Busier streets." });
    }
    parts.join(" ")
}

pub fn next_plan(cfg: &Config, f: &Facts, felt: Felt) -> Option<(Wish, String)> {
    let plans = plans(cfg, f, "");
    let text = |p: &Plan| serde_json::to_value(&p.options).ok();
    let mut rungs: Vec<Plan> = Vec::new();
    for plan in plans {
        if rungs.last().map(text) != Some(text(&plan)) {
            rungs.push(plan);
        }
    }
    let here = rungs.iter().position(|p| p.on)?;
    let next = match felt {
        Felt::Slow => here.saturating_sub(2),
        Felt::Good => here,
        Felt::Nicer => (here + 1).min(rungs.len() - 1),
    };
    if next == here {
        return None;
    }
    Some((rungs[next].wish, change(f, felt == Felt::Slow, &cfg.options, &rungs[next].options)))
}

pub fn rate(cfg: &mut Config, f: &Facts, felt: Felt) -> Result<Option<(Wish, String)>, String> {
    if felt == Felt::Good {
        cfg.run_asked = QUESTIONS;
        return Ok(None);
    }
    let next = next_plan(cfg, f, felt);
    if let Some((wish, _)) = &next {
        take(cfg, f, *wish, cfg.options.clone())?;
    }
    Ok(next)
}

#[tauri::command]
pub async fn best_plans(options: Options) -> Vec<Plan> {
    let specs = crate::specs();
    plans(&Config { options, ..Config::load() }, &crate::hardware::facts_here(specs), &crate::hardware::card_name(specs))
}

#[tauri::command]
pub fn best_apply(wish: Wish, options: Options, shared: State<Arc<Shared>>) -> Result<Options, String> {
    let busy = shared.busy.lock().unwrap();
    if *busy {
        return Err(shared.busy_text("Close the game first, then change the setting."));
    }
    if launch::game_running() {
        return Err("Close the game first, then change the setting.".into());
    }
    options.validate()?;
    let options = launch::with_game_choices(options);
    let facts = crate::hardware::facts_here(crate::specs());
    let cfg = Config::try_update(|cfg| take(cfg, &facts, wish, options))?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
}

#[cfg(test)]
mod tests;
