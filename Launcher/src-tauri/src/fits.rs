use crate::config::{Config, Options};
use crate::enhancements::{self, Feature};
use crate::launch::{self, Shared};
use crate::picture::{CONSOLE, WATER_SIZE};
use crate::presets::{self, Facts, Undo};
use serde::Serialize;
use std::collections::BTreeSet;
use std::sync::Arc;
use tauri::State;

const PLAIN_MB: i64 = 6340;
const OTHER_MAKER_MB: i64 = 100;
const OWN_COPIES_MB: i64 = 900;
const OWN_COPIES_FROM_MB: i64 = 10240;
const UNSURE_MB: i64 = 250;
const DRAWN_MB: f32 = 250.0;
const SHOWN_MB: f32 = 150.0;
const SHOWN: f32 = 2.0736;
const LEAST_CARD_MB: u64 = 7000;

const RESOLUTION: &str = "Resolution";
const MODE: &str = "Upscaler mode";
const TEXTURES: &str = "Texture detail";
const PROFILE: &str = "Console profile";
const FRAMES: &str = "Frame generation";
const COUNT: &str = "Added frames";
const KEPT: &str = "Recent texture memory";
const POOL: &str = "Texture memory";

struct Level {
    title: &'static str,
    keys: &'static [&'static str],
    cost: &'static [(&'static str, i64)],
}

const LEVELS: &[Level] = &[
    Level { title: "Bounced light and reflections", keys: &["global_illumination_quality", "reflection_quality"], cost: &[("medium", 60), ("high", 150), ("ultra", 200)] },
    Level { title: "Sun shadows", keys: &["directional_shadow_quality", "shadow_grass_shadows"], cost: &[("high", 20), ("ultra", 250)] },
    Level { title: "Lamp shadows", keys: &["local_shadow_quality"], cost: &[("high", 20), ("ultra", 250)] },
    Level { title: "Fog and light rays", keys: &["volumetrics_quality", "volumetrics_lighting_quality"], cost: &[("high", 40), ("ultra", 200)] },
    Level { title: "Water", keys: &["water_quality"], cost: &[("high", 20), ("ultra", 100)] },
    Level { title: "Water reflections", keys: &[WATER_SIZE], cost: &[("1024x512", 20), ("2048x1024", 80)] },
    Level { title: "Light on water and waves", keys: &["water_lighting_quality", "water_tessellation_quality", "water_simulation_quality", "water_surface_wave_sim_quality"], cost: &[("high", 20), ("ultra", 100)] },
    Level { title: "Mirrors", keys: &["mirror_quality"], cost: &[("high", 10), ("ultra", 80)] },
    Level { title: "Hair", keys: &["hair_gpu_memory_budget", "hair_simulation_quality", "fur_display_quality"], cost: &[("high", 10), ("ultra", 120)] },
    Level { title: "Shape detail for ray tracing", keys: &["bvh_quality"], cost: &[("high", 60), ("ultra", 150)] },
    Level { title: "Ray-traced moving shadows", keys: &["rt_dynamic_shadows"], cost: &[("on", 40)] },
    Level { title: "Ray-traced sun shadows", keys: &["rt_directional_shadows"], cost: &[("high", 30), ("ultra", 60)] },
    Level { title: "Ray-traced lamp shadows", keys: &["rt_local_shadows"], cost: &[("high", 30), ("ultra", 60)] },
    Level {
        title: "Textures on people and cars",
        keys: &["texture_streaming_quality", "people_texture_limit", "people_props_texture_limit", "vehicle_texture_limit", "weapon_texture_limit"],
        cost: &[("high", 40), ("ultra", 300)],
    },
    Level { title: "Decorations", keys: &["decoration_texture_shift"], cost: &[("0", 60)] },
    Level { title: "Ground and surfaces", keys: &["tessellation", "deepsurface_quality", "decal_quality", "pom_quality"], cost: &[("ultra", 100)] },
    Level { title: "Trees", keys: &["tree_quality", "imposter_quality"], cost: &[("ultra", 60)] },
];

const EXTRAS: &[(&str, &str, i64)] = &[("Sharp textures at speed", "fast-textures", 100), ("Smoother loading on big cards", "whole-world", 400)];

const LOOK: &[(&str, Feature, i64)] = &[
    ("Full-detail reflections (max ray tracing)", Feature::RawReflections, 170),
    ("DLSS Ray Reconstruction", Feature::RayReconstruction, 100),
    ("Higher ray tracing quality", Feature::RtQuality, 100),
    ("AMD FSR Ray Regeneration", Feature::RayRegen, 100),
];

#[derive(Clone)]
struct Set {
    plain: i64,
    o: Options,
    look: BTreeSet<Feature>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Level(usize, bool),
    Extra(usize),
    Look(usize),
    Textures(u32),
    SeriesS,
    Kept,
    Pool,
    Mode(&'static str),
    Resolution(&'static str),
    Twice,
    NoFrames,
}

impl Level {
    fn cost_of(&self, o: &Options) -> i64 {
        let at = |key: &&str| o.graphics.levels.get(*key).and_then(|v| self.cost.iter().find(|(name, _)| name == v)).map_or(0, |(_, mb)| *mb);
        self.keys.iter().map(at).max().unwrap_or(0)
    }
}

fn millions(o: &Options, screen: (u32, u32)) -> f32 {
    let (w, h) = crate::best::size(&o.resolution, screen);
    (w * h) as f32 / 1e6
}

fn part(o: &Options) -> f32 {
    let mode = if o.upscaler == "off" { "console" } else { o.dlss.as_str() };
    launch::render_scale(mode).parse().unwrap_or(0.72)
}

fn costs(s: &Set, screen: (u32, u32)) -> Vec<(&'static str, i64)> {
    let o = &s.o;
    let (shown, part) = (millions(o, screen), part(o));
    let textures = match (o.texture_auto, o.texture_near, o.texture_detail) {
        (true, ..) => 0,
        (_, true, _) => 400,
        (_, _, 0) => 800,
        (_, _, 1) => 0,
        _ => -450,
    };
    let frames = if o.frame_gen == "off" || o.upscaler == "off" { 0 } else if o.frame_gen == "xess" { 250 } else { 200 };
    let more = match (frames, o.frame_gen.as_str(), o.frame_gen_x) {
        (0, ..) | (_, _, ..=2) => 0,
        (_, "fsr", _) if !o.fsr_multi => 0,
        (_, "fsr", _) => 130,
        _ => 30,
    };
    let mut out = vec![
        (TEXTURES, textures),
        (PROFILE, if o.console == "series-x" { 450 } else { 0 }),
        (RESOLUTION, ((shown - SHOWN) * (SHOWN_MB + DRAWN_MB * 0.72 * 0.72)) as i64),
        (MODE, (shown * (part * part - 0.72 * 0.72) * DRAWN_MB) as i64),
        (FRAMES, frames),
        (COUNT, more),
        (KEPT, i64::from(o.kept_mips_mb.unwrap_or(0))),
        (POOL, (i64::from(o.stream_budget_mb.unwrap_or(0)) - 4000).max(0)),
    ];
    out.extend(LEVELS.iter().map(|l| (l.title, l.cost_of(o))));
    out.extend(EXTRAS.iter().map(|(title, id, mb)| (*title, if o.graphics.extras.contains(*id) { *mb } else { 0 })));
    out.extend(LOOK.iter().map(|(title, f, mb)| (*title, if s.look.contains(f) { *mb } else { 0 })));
    out
}

fn needs(s: &Set, screen: (u32, u32)) -> i64 {
    s.plain + costs(s, screen).iter().map(|(_, mb)| mb).sum::<i64>()
}

fn take(s: &mut Set, step: Step) {
    let o = &mut s.o;
    match step {
        Step::Level(i, high) => {
            for key in LEVELS[i].keys {
                if let Some(value) = o.graphics.levels.get_mut(*key).filter(|v| LEVELS[i].cost.iter().any(|(name, _)| name == v)) {
                    *value = if high && value == "ultra" { "high".into() } else if high { value.clone() } else { CONSOLE.into() };
                }
            }
        }
        Step::Extra(i) => {
            o.graphics.extras.remove(EXTRAS[i].1);
        }
        Step::Look(i) => {
            s.look.remove(&LOOK[i].1);
            if LOOK[i].1 == Feature::RayReconstruction {
                s.look.remove(&Feature::RawReflections);
                s.look.remove(&Feature::RtQuality);
            }
        }
        Step::Textures(level) => {
            o.texture_auto = false;
            o.texture_near = false;
            o.texture_detail = level;
        }
        Step::SeriesS => o.console = "series-s".into(),
        Step::Kept => o.kept_mips_mb = None,
        Step::Pool => o.stream_budget_mb = Some(0),
        Step::Mode(mode) => o.dlss = mode.into(),
        Step::Resolution(size) => o.resolution = size.into(),
        Step::Twice => o.frame_gen_x = 2,
        Step::NoFrames => o.frame_gen = "off".into(),
    }
}

fn told(step: Step) -> (&'static str, &'static str) {
    match step {
        Step::Level(i, high) => (LEVELS[i].title, if high { "High" } else { "As on console" }),
        Step::Extra(i) => (EXTRAS[i].0, "Off"),
        Step::Look(i) => (LOOK[i].0, "Off"),
        Step::Textures(level) => (TEXTURES, if level == 1 { "One step lower" } else { "Two steps lower" }),
        Step::SeriesS => (PROFILE, "Series S"),
        Step::Kept => (KEPT, "Auto"),
        Step::Pool => (POOL, "Auto"),
        Step::Mode(mode) => (MODE, if mode == "console" { "Default" } else { "Performance" }),
        Step::Resolution(size) => (RESOLUTION, if size == "1440" { "1440p" } else { "1080p" }),
        Step::Twice => (COUNT, "2x"),
        Step::NoFrames => (FRAMES, "Off"),
    }
}

fn first_steps() -> Vec<Step> {
    let mut out: Vec<Step> = (0..LEVELS.len()).flat_map(|i| [Step::Level(i, true), Step::Level(i, false)]).collect();
    out.extend((0..EXTRAS.len()).map(Step::Extra));
    out.extend((0..LOOK.len()).map(Step::Look));
    out.extend([Step::Textures(1), Step::SeriesS, Step::Kept, Step::Pool]);
    out
}

fn last_steps(f: &Facts) -> Vec<Step> {
    let mut out = vec![Step::Mode("console")];
    if !launch::wide_screen(f.screen) {
        out.extend([Step::Resolution("1440"), Step::Resolution("1080")]);
    }
    out.extend([Step::Twice, Step::Textures(2), Step::Mode("performance"), Step::NoFrames]);
    out
}

fn gain(s: &Set, step: Step, screen: (u32, u32)) -> i64 {
    let mut next = s.clone();
    take(&mut next, step);
    needs(s, screen) - needs(&next, screen)
}

fn replay(s: &Set, steps: &[Step]) -> Set {
    let mut out = s.clone();
    steps.iter().for_each(|step| take(&mut out, *step));
    out
}

fn nearest(s: &Set, f: &Facts, room: i64) -> (Set, Vec<Step>) {
    let mut now = s.clone();
    let mut taken = Vec::new();
    let fits = |s: &Set| needs(s, f.screen) <= room;
    while !fits(&now) {
        let best = first_steps().into_iter().map(|step| (gain(&now, step, f.screen), step)).filter(|(mb, _)| *mb > 0).max_by_key(|(mb, _)| *mb);
        let Some((_, step)) = best else { break };
        take(&mut now, step);
        taken.push(step);
    }
    for step in last_steps(f) {
        if !fits(&now) && gain(&now, step, f.screen) > 0 {
            take(&mut now, step);
            taken.push(step);
        }
    }
    if fits(&now) {
        for i in (0..taken.len()).rev() {
            let mut fewer = taken.clone();
            fewer.remove(i);
            if fits(&replay(s, &fewer)) {
                taken = fewer;
            }
        }
    }
    (replay(s, &taken), taken)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Light {
    Fits,
    Tight,
    Over,
    Least,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fit {
    light: Light,
    needs_mb: i64,
    room_mb: i64,
    changes: Vec<(&'static str, &'static str)>,
}

fn budget(vram_mb: u64) -> i64 {
    (vram_mb * 9 / 10) as i64
}

fn plain(vendor: &str, vram_mb: u64) -> i64 {
    let maker = if vendor == "NVIDIA" { 0 } else { OTHER_MAKER_MB };
    PLAIN_MB + maker + if budget(vram_mb) >= OWN_COPIES_FROM_MB { OWN_COPIES_MB } else { 0 }
}

fn room(vram_mb: u64) -> (i64, i64) {
    let budget = budget(vram_mb);
    (budget * 94 / 100, budget)
}

fn judge(s: &Set, f: &Facts, vram_mb: u64) -> (Fit, Option<Set>) {
    let (calm, budget) = room(vram_mb);
    let needs_mb = needs(s, f.screen);
    let mut fit = Fit { light: Light::Fits, needs_mb, room_mb: budget, changes: Vec::new() };
    if needs_mb <= calm {
        return (fit, None);
    }
    fit.light = if needs_mb <= budget + if s.plain == PLAIN_MB { 0 } else { UNSURE_MB } { Light::Tight } else { Light::Over };
    let (next, steps) = nearest(s, f, calm);
    if steps.is_empty() {
        fit.light = Light::Least;
        return (fit, None);
    }
    for (title, value) in steps.into_iter().map(told) {
        match fit.changes.iter_mut().find(|(t, _)| *t == title) {
            Some(known) => known.1 = value,
            None => fit.changes.push((title, value)),
        }
    }
    (fit, Some(next))
}

fn judged(shared_memory: bool, vram_mb: u64) -> bool {
    !shared_memory && vram_mb >= LEAST_CARD_MB
}

fn here(cfg: &Config) -> Option<(Fit, Option<Set>)> {
    let specs = crate::specs();
    let facts = crate::hardware::facts_here(specs);
    let gpu = specs.gpu.as_ref()?;
    let vram = gpu.vram_mb;
    if !judged(facts.shared_memory, vram) {
        return None;
    }
    Some(judge(&Set { plain: plain(&gpu.vendor, vram), o: cfg.options.clone(), look: enhancements::look(cfg) }, &facts, vram))
}

#[tauri::command]
pub async fn card_fit(options: Options) -> Option<Fit> {
    here(&Config { options, ..Config::load() }).map(|(fit, _)| fit)
}

#[tauri::command]
pub fn fit_apply(options: Options, shared: State<Arc<Shared>>) -> Result<Options, String> {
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
    let cfg = Config::try_update(|cfg| {
        cfg.options = options;
        let Some((_, Some(next))) = here(cfg) else { return Ok(()) };
        next.o.validate()?;
        let mut before = Undo::of(&cfg.options, &cfg.presets);
        before.look = enhancements::look(cfg);
        enhancements::set_look(cfg, &next.look)?;
        presets::remember(&mut cfg.presets, &before, &facts);
        cfg.presets.undo = Some(Box::new(before));
        cfg.options = next.o;
        Ok(())
    })?;
    let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
    Ok(cfg.options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::best::{fit, Wish, LADDER};
    use crate::presets::Saved;

    fn card(gb: u32, series: u32, power: u32) -> (Facts, u64) {
        let screen = if gb >= 16 { (3840, 2160) } else if gb >= 10 { (2560, 1440) } else { (1920, 1080) };
        (Facts { memory_gb: 32, video_memory_gb: Some(gb), rtx_series: Some(series), power, screen, ..Default::default() }, u64::from(gb) * 1024 - 186)
    }

    fn plan(f: &Facts, wish: Wish) -> Set {
        let mut o = Options::default();
        fit(f, wish, &mut o, &mut Saved::default());
        Set { plain: plain("NVIDIA", u64::from(f.video_memory_gb.unwrap()) * 1024 - 186), o, look: BTreeSet::new() }
    }

    fn four(s: &mut Set) {
        s.o.frame_gen = "fsr".into();
        s.o.frame_gen_x = 4;
        s.o.fsr_multi = true;
    }

    fn preset(id: &str) -> Set {
        let mut o = Options::default();
        presets::apply(presets::find(id).unwrap(), &mut o, &mut Saved::default());
        Set { plain: PLAIN_MB, o, look: BTreeSet::new() }
    }

    #[test]
    fn the_estimate_is_near_what_was_measured_on_8_gb() {
        let (f, _) = card(8, 2, 2);
        let near = |s: &Set, measured: i64, off: i64| {
            let needs = needs(s, f.screen);
            assert!((needs - measured).abs() <= off, "{needs} against {measured}");
        };
        let mut s = plan(&f, Wish::Balanced);
        near(&s, 6540, 130);
        four(&mut s);
        near(&s, 6584, 160);
        let mut rays = plan(&f, Wish::Balanced);
        rays.look = [Feature::RayReconstruction].into();
        rays.o.graphics.levels.insert("reflection_quality".into(), "ultra".into());
        near(&rays, 6840, 130);
        let mut most = preset("maximum");
        most.o.frame_gen = "fsr".into();
        near(&most, 9635, 300);
    }

    #[test]
    fn the_best_plans_never_need_more_than_the_card_has() {
        for (gb, series, power) in [(8, 2, 2), (8, 4, 3), (10, 3, 4), (12, 4, 4), (12, 3, 2), (16, 4, 5), (16, 5, 5), (24, 4, 6), (32, 5, 6)] {
            let (f, vram) = card(gb, series, power);
            for wish in LADDER {
                let (found, _) = judge(&plan(&f, wish), &f, vram);
                assert!(matches!(found.light, Light::Fits | Light::Tight), "{gb} GB, {wish:?}: {found:?}");
                assert!(wish == Wish::BestPicture || found.light == Light::Fits, "{gb} GB, {wish:?}: {found:?}");
            }
        }
        let (f, vram) = card(8, 2, 2);
        let mut own = plan(&f, Wish::Balanced);
        four(&mut own);
        assert_eq!(judge(&own, &f, vram).0.light, Light::Fits);
    }

    #[test]
    fn a_card_nobody_measured_is_judged_more_gently() {
        let (f, vram) = card(8, 2, 2);
        assert_eq!(plain("NVIDIA", vram), PLAIN_MB);
        assert!(plain("AMD", vram) > PLAIN_MB && plain("Intel", 16198) > plain("AMD", 8006));
        let mut s = plan(&f, Wish::Balanced);
        s.plain = plain("AMD", vram);
        assert_eq!(judge(&s, &f, vram).0.light, Light::Fits);
        let over = needs(&s, f.screen) - s.plain;
        s.plain = budget(vram) - over + 200;
        assert_eq!(judge(&s, &f, vram).0.light, Light::Tight);
        s.plain += 100;
        assert_eq!(judge(&s, &f, vram).0.light, Light::Over);
    }

    #[test]
    fn too_much_is_seen_and_the_nearest_set_changes_little() {
        let (f, vram) = card(8, 2, 2);
        let mut s = plan(&f, Wish::Balanced);
        four(&mut s);
        s.o.texture_detail = 0;
        let (found, next) = judge(&s, &f, vram);
        assert_eq!((found.light, found.changes.as_slice()), (Light::Over, [("Texture detail", "One step lower")].as_slice()));
        let next = next.unwrap();
        assert_eq!((next.o.texture_detail, next.o.frame_gen_x), (1, 4));
        assert_eq!(judge(&next, &f, vram).0.light, Light::Fits);

        s.look = [Feature::RayReconstruction, Feature::RawReflections].into();
        s.o.graphics.levels.insert("reflection_quality".into(), "ultra".into());
        let (found, next) = judge(&s, &f, vram);
        let next = next.unwrap();
        assert_eq!(found.light, Light::Over);
        assert!(found.changes.contains(&("Texture detail", "One step lower")));
        assert_eq!((next.o.texture_detail, next.o.frame_gen_x, next.o.graphics.levels["local_shadow_quality"].as_str()), (1, 4, "high"));
        next.o.validate().unwrap();
    }

    #[test]
    fn the_strongest_set_can_be_brought_down_on_every_card() {
        for (gb, series, power) in [(8, 2, 2), (10, 3, 4), (12, 4, 4), (16, 4, 5)] {
            let (f, vram) = card(gb, series, power);
            for id in ["maximum", "cinematic", "console-sharp"] {
                let mut s = preset(id);
                s.o.resolution = "4k".into();
                s.look = [Feature::RtQuality, Feature::RayReconstruction].into();
                let (found, next) = judge(&s, &f, vram);
                let Some(next) = next else {
                    assert_eq!(found.light, Light::Fits);
                    continue;
                };
                next.o.validate().unwrap();
                assert_eq!(judge(&next, &f, vram).0.light, Light::Fits, "{gb} GB, {id}: {found:?}");
                assert!(!found.changes.is_empty() && next.o.upscaler == s.o.upscaler);
            }
        }
    }

    #[test]
    fn the_light_shows_from_8_gb_on() {
        assert!(judged(false, 8192) && judged(false, 7990) && judged(false, 12288));
        assert!(!judged(false, 6144) && !judged(false, 4096) && !judged(true, 16384));
    }

    #[test]
    fn a_small_card_at_its_lightest_is_told_so() {
        let (f, vram) = card(4, 0, 1);
        let mut s = preset("very-low-memory");
        for _ in 0..3 {
            let (_, next) = judge(&s, &f, vram);
            if let Some(next) = next {
                s = next;
            }
        }
        let (found, next) = judge(&s, &f, vram);
        assert!(found.light == Light::Least && next.is_none() && found.changes.is_empty(), "{found:?}");
    }

    #[test]
    fn every_row_named_here_exists() {
        let text = [
            include_str!("../../src/screens/Settings.tsx"),
            include_str!("../../src/lib/graphics.ts"),
            include_str!("../../src/i18n/en.ts"),
            include_str!("../../src/components/FrameRows.tsx"),
        ]
        .concat();
        let s = Set { plain: PLAIN_MB, o: Options::default(), look: BTreeSet::new() };
        for (title, _) in costs(&s, (0, 0)) {
            let written = [format!("title=\"{title}\""), format!("title: \"{title}\""), format!("[\"{title}\"")];
            assert!(written.iter().any(|w| text.contains(w)), "no row named {title}");
        }
        for level in LEVELS {
            for key in level.keys {
                let (_, offered) = crate::picture::LEVELS.iter().find(|(k, _)| k == key).unwrap();
                assert!(level.cost.iter().any(|(value, _)| offered.contains(value)), "{key}");
            }
        }
        for (_, id, _) in EXTRAS {
            assert!(crate::picture::EXTRAS.iter().any(|(known, _)| known == id), "{id}");
        }
    }
}
