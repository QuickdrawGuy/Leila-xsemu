use crate::config::Options;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn float(v: f32) -> String {
    format!("{v:.6}")
}

fn flag(v: bool) -> String {
    if v { "true".into() } else { "false".into() }
}

pub fn values(o: &Options) -> Vec<(&'static str, String)> {
    let g = &o.graphics;
    let (water_x, water_y) = match g.water_reflections.as_str() {
        "lowest" => (128, 64),
        "low" => (256, 128),
        "high" => (1024, 512),
        _ => (512, 256),
    };
    let mut out = vec![
        ("graphics/hdr", flag(o.hdr)),
        ("graphics/gamma", g.gamma.min(30).to_string()),
        ("advancedGraphics/lodScale", float(g.detail_distance)),
        ("advancedGraphics/grassLod", float(g.grass)),
        ("advancedGraphics/smallCullThreshold", float(g.small_objects)),
        ("advancedGraphics/decorationResolutionShift", g.decorations.min(3).to_string()),
        ("advancedGraphics/manualMipBias", float(g.texture_sharpness)),
        ("advancedGraphics/volumetricsRaymarchResolutionUnclamped", flag(g.full_volumetrics)),
        ("advancedGraphics/rtDynamicShadows", flag(o.rt_shadows)),
        ("advancedGraphics/shadowLongShadows", flag(g.long_shadows)),
        ("advancedGraphics/shadowParticleShadows", flag(g.particle_shadows)),
        ("advancedGraphics/shadowAlphaTintedShadows", flag(g.tinted_shadows)),
        ("advancedGraphics/ssroSampleCount", g.ambient_occlusion.clamp(1, 4).to_string()),
        ("advancedGraphics/waterReflectionResX", water_x.to_string()),
        ("advancedGraphics/waterReflectionResY", water_y.to_string()),
        ("advancedGraphics/waterReflectionSSR", flag(g.screen_reflections)),
        ("advancedGraphics/motionBlur", flag(g.motion_blur)),
        ("advancedGraphics/motionBlurScale", float(g.motion_blur_strength)),
        ("advancedGraphics/sharpenEnabled", flag(g.sharpen)),
        ("advancedGraphics/sharpenIntensity", float(g.sharpen_strength)),
        ("advancedGraphics/fsrSharpen", float(g.fsr_sharpness)),
        ("advancedGraphics/treeTessellationEnabled", flag(g.tree_tessellation)),
        ("advancedGraphics/damageModelsEnabled", flag(g.damage_models)),
        ("advancedGraphics/texLodScale_Global", float(if o.preset == "max" { 2.0 } else { 1.0 })),
        ("advancedGraphics/lensFlaresScreenResDivExponent", if o.preset == "max" { "3" } else { "2" }.to_string()),
    ];
    for (key, level) in crate::picture::engine_levels(g) {
        let Some((path, _)) = SAME_IN_GAME.iter().find(|(_, k)| *k == key) else { continue };
        if let Some(line) = out.iter_mut().find(|(p, _)| p == path) {
            line.1 = match (level.as_str(), line.1.contains('.')) {
                ("on", _) => flag(true),
                ("off", _) => flag(false),
                (number, true) => number.parse().map_or(level, float),
                _ => level,
            };
        }
    }
    out
}

const SAME_IN_GAME: &[(&str, &str)] = &[
    ("advancedGraphics/lodScale", "object_detail_distance"),
    ("advancedGraphics/grassLod", "grass_lod"),
    ("advancedGraphics/smallCullThreshold", "small_cull_threshold"),
    ("advancedGraphics/decorationResolutionShift", "decoration_texture_shift"),
    ("advancedGraphics/volumetricsRaymarchResolutionUnclamped", "volumetrics_raymarch_resolution_unclamped"),
    ("advancedGraphics/rtDynamicShadows", "rt_dynamic_shadows"),
    ("advancedGraphics/shadowLongShadows", "shadow_long_shadows"),
    ("advancedGraphics/shadowParticleShadows", "shadow_particle_shadows"),
    ("advancedGraphics/shadowAlphaTintedShadows", "shadow_alpha_tinted_shadows"),
    ("advancedGraphics/ssroSampleCount", "ssro_sample_count"),
    ("advancedGraphics/waterReflectionResX", "water_reflection_res_x"),
    ("advancedGraphics/waterReflectionResY", "water_reflection_res_y"),
    ("advancedGraphics/waterReflectionSSR", "water_reflection_ssr"),
    ("advancedGraphics/treeTessellationEnabled", "tree_tessellation_enabled"),
    ("advancedGraphics/damageModelsEnabled", "damage_models_enabled"),
    ("advancedGraphics/lensFlaresScreenResDivExponent", "lens_flares_screen_res_div_exponent"),
];

fn nearest(v: f32, offered: &[f32]) -> String {
    let pick = offered.iter().copied().min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs())).unwrap_or(v);
    format!("{pick}")
}

fn switch(v: bool) -> String {
    if v { "on".into() } else { "off".into() }
}

pub const CONSOLE_LEVELS: &[(&str, &str)] = &[
    ("lighting_quality", "high"),
    ("local_shadow_quality", "medium"),
    ("mirror_quality", "medium"),
    ("texture_quality", "high"),
    ("volumetrics_quality", "high"),
    ("water_quality", "high"),
    ("alpha_transmission", "medium"),
    ("bvh_quality", "low"),
    ("hair_gpu_memory_budget", "medium"),
    ("hair_simulation_quality", "medium"),
    ("texture_streaming_quality", "high"),
    ("rt_directional_shadows", "low"),
    ("rt_local_shadows", "low"),
    ("tree_quality", "medium"),
    ("imposter_quality", "medium"),
    ("volumetrics_lighting_quality", "medium"),
    ("water_lighting_quality", "medium"),
    ("water_tessellation_quality", "medium"),
    ("timecycle_quality", "medium"),
];

pub fn engine_values(o: &Options) -> Vec<(&'static str, &'static str, String)> {
    let g = &o.graphics;
    let distance = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0];
    let (water_x, water_y) = match g.water_reflections.as_str() {
        "lowest" | "low" => ("256", "128"),
        "high" => ("1024", "512"),
        _ => ("512", "256"),
    };
    let u = "untested";
    let mut out = vec![
        (u, "volumetrics_raymarch_resolution_unclamped", switch(g.full_volumetrics)),
        ("picture", "gamma", g.gamma.min(30).to_string()),
        (u, "object_detail_distance", nearest(g.detail_distance, &distance)),
        (u, "grass_lod", nearest(g.grass, &distance)),
        (u, "small_cull_threshold", nearest(g.small_objects, &[0.0, 0.5, 1.0, 2.0, 4.0])),
        (u, "decoration_texture_shift", g.decorations.min(3).to_string()),
        (u, "texture_level_bias", "default".into()),
        (u, "rt_dynamic_shadows", switch(o.rt_shadows)),
        (u, "shadow_long_shadows", switch(g.long_shadows)),
        (u, "shadow_particle_shadows", switch(g.particle_shadows)),
        (u, "shadow_alpha_tinted_shadows", switch(g.tinted_shadows)),
        (u, "ssro_sample_count", nearest(g.ambient_occlusion as f32, &[1.0, 2.0, 4.0, 8.0])),
        (u, "water_reflection_res_x", water_x.into()),
        (u, "water_reflection_res_y", water_y.into()),
        (u, "water_reflection_ssr", switch(g.screen_reflections)),
        (u, "tree_tessellation_enabled", switch(g.tree_tessellation)),
        (u, "damage_models_enabled", switch(g.damage_models)),
        (u, "lens_flares_screen_res_div_exponent", if o.preset == "max" { "3" } else { "2" }.into()),
    ];
    out.extend(CONSOLE_LEVELS.iter().map(|&(k, v)| (u, k, v.to_string())));
    for (key, level) in crate::picture::engine_levels(g) {
        match out.iter_mut().find(|(_, k, _)| *k == key) {
            Some(line) => line.2 = level,
            None => out.push((u, key, level)),
        }
    }
    if o.stream_budget_mb.is_some() {
        out.push(("layer", "stream_budget", "0".into()));
    }
    out
}

fn find_tag(xml: &str, from: usize, to: usize, tag: &str) -> Option<(usize, usize)> {
    let open_a = format!("<{tag}>");
    let open_b = format!("<{tag} ");
    let hay = &xml[from..to];
    let start = [hay.find(&open_a), hay.find(&open_b)].into_iter().flatten().min()? + from;
    let close = format!("</{tag}>");
    let end = xml[start..to].find(&close)? + start;
    Some((start, end))
}

fn place(xml: &str, path: &str) -> Option<std::ops::Range<usize>> {
    let parts: Vec<&str> = path.split('/').collect();
    let (leaf, groups) = parts.split_last()?;
    let (mut from, mut to) = (0, xml.len());
    for group in groups {
        (from, to) = find_tag(xml, from, to, group)?;
    }
    let pattern = format!("<{leaf} value=\"");
    let start = from + xml[from..to].find(&pattern)? + pattern.len();
    let len = xml[start..to].find('"')?;
    Some(start..start + len)
}

fn value<'a>(xml: &'a str, path: &str) -> Option<&'a str> {
    place(xml, path).map(|at| &xml[at])
}

pub fn set(xml: &mut String, path: &str, value: &str) -> bool {
    let Some(at) = place(xml, path) else { return false };
    xml.replace_range(at, value);
    true
}

const WRITTEN: &str = "xml.leila";

#[derive(Clone, Copy, Default)]
struct Picture {
    gamma: Option<u32>,
    hdr: Option<bool>,
    blur: Option<bool>,
    strength: Option<f32>,
}

impl Picture {
    fn of(xml: &str) -> Picture {
        Picture {
            gamma: value(xml, "graphics/gamma").and_then(|v| v.parse().ok()),
            hdr: value(xml, "graphics/hdr").and_then(|v| v.parse().ok()),
            blur: value(xml, "advancedGraphics/motionBlur").and_then(|v| v.parse().ok()),
            strength: value(xml, "advancedGraphics/motionBlurScale").and_then(|v| v.parse().ok()),
        }
    }

    fn untouched() -> Picture {
        Picture { gamma: Some(15), strength: Some(1.0), ..Default::default() }
    }
}

fn changed<T: PartialEq>(now: Option<T>, before: Option<T>) -> Option<T> {
    if before.is_some() && now != before { now } else { None }
}

pub fn changed_in_game(data_dir: &Path, o: &Options) -> Option<Options> {
    let mut next = o.clone();
    if let Some(gamma) = crate::engine_ini::changed_by_player(data_dir, "gamma").and_then(|v| v.parse::<u32>().ok()) {
        next.graphics.gamma = gamma.min(30);
    }
    next.graphics.levels = levels_in_menu(data_dir, o);
    for file in files(data_dir) {
        let Ok(now) = std::fs::read_to_string(&file) else { continue };
        let before = std::fs::read_to_string(file.with_extension(WRITTEN)).map_or_else(|_| Picture::untouched(), |t| Picture::of(&t));
        let now = Picture::of(&now);
        if let Some(gamma) = changed(now.gamma, before.gamma) {
            next.graphics.gamma = gamma.min(30);
        }
        if let Some(hdr) = changed(now.hdr, before.hdr) {
            next.hdr = hdr;
        }
        if let Some(blur) = changed(now.blur, before.blur) {
            next.graphics.motion_blur = blur;
        }
        if let Some(strength) = changed(now.strength, before.strength) {
            next.graphics.motion_blur_strength = strength.clamp(0.2, 1.5);
        }
    }
    let picture = |o: &Options| (o.graphics.gamma, o.hdr, o.graphics.motion_blur, o.graphics.motion_blur_strength, o.graphics.levels.clone());
    (picture(&next) != picture(o) && next.validate().is_ok()).then_some(next)
}

fn as_offered(offered: &[&str], value: &str) -> Option<String> {
    let number = |v: &str| v.trim_end_matches('%').parse::<f32>().ok();
    let same = |v: &&&str| **v == value || (v.ends_with('%') == value.ends_with('%') && number(v).is_some_and(|n| Some(n) == number(value)));
    offered.iter().find(same).map(|v| v.to_string())
}

fn levels_in_menu(data_dir: &Path, o: &Options) -> std::collections::BTreeMap<String, String> {
    use crate::picture::{CONSOLE, DIALS, LEVELS, WATER_SIZE};
    let sent: std::collections::HashMap<_, _> = engine_values(o).into_iter().map(|(_, k, v)| (k, v)).collect();
    let mut plain = o.clone();
    plain.graphics.levels.clear();
    let usual: std::collections::HashMap<_, _> = engine_values(&plain).into_iter().map(|(_, k, v)| (k, v)).collect();
    let ini = crate::engine_ini::read(data_dir).unwrap_or_default();
    let now = |key: &str| crate::engine_ini::value_in(&ini, key).unwrap_or_else(|| CONSOLE.into());
    let changed = |key: &str| {
        if sent.contains_key(key) { crate::engine_ini::changed_by_player(data_dir, key).is_some() } else { now(key) != CONSOLE }
    };
    let mut levels = o.graphics.levels.clone();
    for (key, offered) in LEVELS {
        let (value, base) = if *key == WATER_SIZE {
            let (x, y) = ("water_reflection_res_x", "water_reflection_res_y");
            if !changed(x) && !changed(y) {
                continue;
            }
            let pair = |x: &str, y: &str| if x == CONSOLE && y == CONSOLE { CONSOLE.to_string() } else { format!("{x}x{y}") };
            (pair(&now(x), &now(y)), Some(pair(&usual[x], &usual[y])))
        } else if changed(key) {
            (now(key), usual.get(key).cloned())
        } else {
            continue;
        };
        let Some(value) = as_offered(offered, &value) else { continue };
        if base.as_deref() == Some(value.as_str()) || (base.is_none() && value == CONSOLE) || (DIALS.contains(key) && value == CONSOLE) {
            levels.remove(*key);
        } else {
            levels.insert(key.to_string(), value);
        }
    }
    levels
}

pub fn files(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(titles) = std::fs::read_dir(data_dir) else { return Vec::new() };
    titles
        .flatten()
        .map(|t| t.path().join("storage").join("settings").join("settings.xml"))
        .filter(|p| p.is_file())
        .collect()
}

fn replace(file: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let temp = file.with_extension("xml.part");
    let written = std::fs::File::create(&temp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|_| f.sync_all()))
        .and_then(|_| std::fs::rename(&temp, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

fn write(file: &Path, o: &Options) -> std::io::Result<usize> {
    let before = std::fs::read_to_string(file)?;
    let backup = file.with_extension("xml.original");
    if !backup.exists() {
        let _ = std::fs::write(&backup, &before);
    }
    let mut xml = before.clone();
    let original = std::fs::read_to_string(&backup).unwrap_or_default();
    let written = values(o)
        .into_iter()
        .filter(|(path, wanted)| {
            let own = if wanted == crate::picture::CONSOLE { value(&original, path) } else { Some(wanted.as_str()) };
            own.is_some_and(|v| set(&mut xml, path, v))
        })
        .count();
    let replaced = if xml == before { Ok(()) } else { replace(file, &xml) };
    let _ = std::fs::write(file.with_extension(WRITTEN), if replaced.is_ok() { &xml } else { &before });
    replaced.map(|_| written)
}

pub fn apply(data_dir: &Path, o: &Options) -> Result<usize, String> {
    let mut written = 0;
    let mut failed = None;
    for file in files(data_dir) {
        match write(&file, o) {
            Ok(n) => written += n,
            Err(e) => failed = Some(e.to_string()),
        }
    }
    let mut engine = engine_values(o);
    let sent = engine.len();
    engine.retain(|(_, key, value)| {
        crate::engine_ini::changed_by_player(data_dir, key).is_none_or(|now| now == value.to_lowercase())
            || crate::engine_ini::left_by_launcher(data_dir, key) != Some(value.to_lowercase())
    });
    let usual = engine_values(&Options::default());
    let more: BTreeSet<&str> = engine.iter().map(|(_, k, _)| *k).filter(|k| crate::picture::LEVELS.iter().any(|(l, _)| l == k) && !usual.iter().any(|(_, u, _)| u == k)).collect();
    let before = crate::engine_ini::more_levels(data_dir);
    let gone: Vec<&str> = crate::picture::LEVELS.iter().map(|(k, _)| *k).filter(|k| before.contains(*k) && !more.contains(k)).collect();
    engine.extend(gone.iter().map(|k| ("untested", *k, crate::picture::CONSOLE.to_string())));
    let all: BTreeSet<&str> = more.iter().chain(&gone).copied().collect();
    crate::engine_ini::keep_more_levels(data_dir, &all)?;
    crate::engine_ini::write(data_dir, &engine)?;
    crate::one_setting::write(data_dir, o, None)?;
    crate::engine_ini::keep_more_levels(data_dir, &more)?;
    match failed {
        Some(e) => Err(e),
        None => Ok(written + sent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_values_are_offered_values() {
        assert_eq!(nearest(0.45, &[0.25, 0.5, 0.75]), "0.5");
        assert_eq!(nearest(-0.5, &[-1.0, -0.5, 0.0]), "-0.5");
        assert_eq!(nearest(1.0, &[0.5, 1.0, 2.0]), "1");
        assert_eq!(nearest(4.0, &[1.0, 2.0, 4.0, 8.0]), "4");
    }

    #[test]
    fn the_console_detail_writes_the_measured_settings_file() {
        let o = Options::default();
        let got: std::collections::HashMap<&str, String> = engine_values(&o).into_iter().map(|(_, k, v)| (k, v)).collect();
        let measured = [
            ("gamma", "15"),
            ("grass_lod", "0.5"),
            ("small_cull_threshold", "1"),
            ("damage_models_enabled", "on"),
            ("lens_flares_screen_res_div_exponent", "2"),
            ("rt_dynamic_shadows", "off"),
            ("shadow_alpha_tinted_shadows", "off"),
            ("shadow_long_shadows", "off"),
            ("shadow_particle_shadows", "off"),
            ("ssro_sample_count", "2"),
            ("tree_tessellation_enabled", "off"),
            ("water_reflection_res_x", "512"),
            ("water_reflection_res_y", "256"),
            ("water_reflection_ssr", "off"),
            ("texture_level_bias", "default"),
            ("bvh_quality", "low"),
            ("rt_directional_shadows", "low"),
            ("lighting_quality", "high"),
        ];
        for (k, v) in measured {
            assert_eq!(got.get(k).map(String::as_str), Some(v), "{k}");
        }
        let xml: std::collections::HashMap<&str, String> = values(&o).into_iter().collect();
        assert_eq!(xml["advancedGraphics/manualMipBias"], "-1.500000");
        assert_eq!(xml["advancedGraphics/grassLod"], "0.500000");
        assert_eq!(xml["advancedGraphics/motionBlur"], "true");
        assert_eq!(xml["advancedGraphics/rtDynamicShadows"], "false");
        assert!(!xml.contains_key("video/uiResolution/width"));
    }

    #[test]
    fn going_back_from_maximum_leaves_nothing_behind() {
        let (data, file) = game_file("maximum");
        std::fs::write(&file, "<root><advancedGraphics><grassLod value=\"0.8\"/><rtDynamicShadows value=\"true\"/><ssroSampleCount value=\"2\"/></advancedGraphics></root>").unwrap();
        let ini = || std::fs::read_to_string(data.join("7952987A").join("settings.ini")).unwrap();
        let get = |key: &str| crate::engine_ini::value_in(&ini(), key);
        let xml = |path: &str| value(&std::fs::read_to_string(&file).unwrap(), path).map(str::to_string);
        let with = |detail: &str| {
            let mut o = Options::default();
            o.graphics = crate::config::Graphics::preset(detail);
            apply(&data, &o).unwrap();
        };
        with("medium");
        let usual = ini();
        assert_eq!((get("particle_quality"), get("grass_lod").as_deref()), (None, Some("0.5")));
        assert_eq!(xml("advancedGraphics/grassLod").as_deref(), Some("0.500000"));
        with("maximum");
        assert_eq!((get("particle_quality").as_deref(), get("grass_lod").as_deref(), get("water_reflection_res_x").as_deref()), (Some("ultra"), Some("2"), Some("2048")));
        assert_eq!((xml("advancedGraphics/grassLod").as_deref(), xml("advancedGraphics/ssroSampleCount").as_deref()), (Some("2.000000"), Some("8")));
        with("series-x");
        assert_eq!((get("particle_quality").as_deref(), get("grass_lod").as_deref(), get("water_quality").as_deref()), (Some("default"), Some("default"), Some("default")));
        assert_eq!((xml("advancedGraphics/grassLod").as_deref(), xml("advancedGraphics/rtDynamicShadows").as_deref()), (Some("0.8"), Some("true")));
        with("medium");
        let back = ini();
        for line in usual.lines() {
            assert!(back.lines().any(|l| l == line), "{line}");
        }
        assert!(back.lines().filter(|l| !usual.lines().any(|u| u == *l)).all(|l| l.ends_with("= default")));
        assert!(crate::engine_ini::more_levels(&data).is_empty());
        let edited = back.replace("particle_quality = default", "particle_quality = high");
        std::fs::write(data.join("7952987A").join("settings.ini"), edited).unwrap();
        with("medium");
        assert_eq!(get("particle_quality").as_deref(), Some("high"));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn leaving_a_faster_preset_gives_the_streets_back() {
        let (data, _) = game_file("streets");
        let get = |key: &str| crate::engine_ini::value_in(&std::fs::read_to_string(data.join("7952987A").join("settings.ini")).unwrap(), key);
        let with = |id: &str| {
            let mut o = Options::default();
            crate::presets::apply(crate::presets::find(id).unwrap(), &mut o, &mut Default::default());
            apply(&data, &o).unwrap();
        };
        with("console");
        assert!(crate::picture::DIALS.iter().all(|key| get(key).is_none()));
        with("max-fps");
        assert_eq!(crate::picture::DIALS.map(|key| get(key).unwrap()), ["50%", "40%", "40%"]);
        for id in ["quality", "console"] {
            with(id);
            assert_eq!(crate::picture::DIALS.map(|key| get(key).unwrap()), ["default"; 3], "{id}");
        }
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn sets_nested_values() {
        let mut xml = String::from(
            "<root><video><uiResolution><width value=\"3840\"/><height value=\"2160\"/></uiResolution></video><advancedGraphics><lodScale value=\"1.000000\"/></advancedGraphics></root>",
        );
        assert!(set(&mut xml, "video/uiResolution/width", "1920"));
        assert!(set(&mut xml, "advancedGraphics/lodScale", "0.700000"));
        assert!(!set(&mut xml, "advancedGraphics/missing", "1"));
        assert!(xml.contains("<width value=\"1920\"/>"));
        assert!(xml.contains("<height value=\"2160\"/>"));
        assert!(xml.contains("<lodScale value=\"0.700000\"/>"));
    }

    fn game_file(name: &str) -> (PathBuf, PathBuf) {
        let data = std::env::temp_dir().join(format!("leila-picture-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let dir = data.join("7952987A").join("storage").join("settings");
        std::fs::create_dir_all(&dir).unwrap();
        (data, dir.join("settings.xml"))
    }

    fn picture_file(gamma: u32, hdr: bool, blur: bool, strength: &str) -> String {
        format!(
            "<root><graphics><hdr value=\"{hdr}\"/><gamma value=\"{gamma}\"/></graphics><advancedGraphics><motionBlur value=\"{blur}\"/><motionBlurScale value=\"{strength}\"/></advancedGraphics></root>"
        )
    }

    #[test]
    fn picture_choices_made_in_the_game_are_kept() {
        let (data, file) = game_file("kept");
        let mut o = Options::default();
        std::fs::write(&file, picture_file(15, false, true, "1.000000")).unwrap();
        assert!(changed_in_game(&data, &o).is_none());
        apply(&data, &o).unwrap();
        assert!(changed_in_game(&data, &o).is_none(), "nothing changed since the launcher wrote it");

        std::fs::write(&file, picture_file(21, true, false, "0.5")).unwrap();
        o = changed_in_game(&data, &o).unwrap();
        assert_eq!((o.graphics.gamma, o.hdr, o.graphics.motion_blur, o.graphics.motion_blur_strength), (21, true, false, 0.5));
        apply(&data, &o).unwrap();
        assert!(changed_in_game(&data, &o).is_none());

        o.graphics.gamma = 10;
        assert!(changed_in_game(&data, &o).is_none(), "a choice in the launcher stays");
        apply(&data, &o).unwrap();
        assert_eq!(Picture::of(&std::fs::read_to_string(&file).unwrap()).gamma, Some(10));
        assert!(!file.with_extension("xml.part").exists());

        let ini = data.join("7952987A").join("settings.ini");
        let text = std::fs::read_to_string(&ini).unwrap();
        std::fs::write(&ini, text.replace("gamma = 10", "gamma = 12")).unwrap();
        assert_eq!(changed_in_game(&data, &o).unwrap().graphics.gamma, 12);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn levels_chosen_in_the_menu_are_seen_in_the_launcher_and_go_back() {
        let (data, _) = game_file("levels");
        let ini = data.join("7952987A").join("settings.ini");
        let mut o = Options::default();
        apply(&data, &o).unwrap();
        assert!(changed_in_game(&data, &o).is_none());
        let in_menu = |changes: &[(&str, &str)]| {
            let mut text = std::fs::read_to_string(&ini).unwrap();
            for (key, value) in changes {
                let line = text.lines().find(|l| l.starts_with(&format!("{key} = "))).map(str::to_owned);
                text = match line {
                    Some(line) => text.replace(&line, &format!("{key} = {value}")),
                    None => text.replace("[untested]", &format!("[untested]\n{key} = {value}")),
                };
            }
            std::fs::write(&ini, text).unwrap();
        };
        in_menu(&[("mirror_quality", "ultra"), ("grass_lod", "1.0"), ("particle_quality", "high"), ("crowd_density", "50%"), ("water_reflection_res_x", "1024"), ("water_reflection_res_y", "512"), ("water_quality", "default")]);
        o = changed_in_game(&data, &o).unwrap();
        let want = [("crowd_density", "50%"), ("grass_lod", "1"), ("mirror_quality", "ultra"), ("particle_quality", "high"), ("water_quality", "default"), ("water_reflection_res", "1024x512")];
        assert_eq!(o.graphics.levels, crate::picture::levels(&want));
        apply(&data, &o).unwrap();
        assert!(changed_in_game(&data, &o).is_none());
        in_menu(&[("mirror_quality", "medium"), ("grass_lod", "0.5"), ("particle_quality", "default"), ("crowd_density", "default"), ("water_reflection_res_x", "512"), ("water_reflection_res_y", "256"), ("water_quality", "high")]);
        o = changed_in_game(&data, &o).unwrap();
        assert!(o.graphics.levels.is_empty(), "{:?}", o.graphics.levels);
        in_menu(&[("water_reflection_res_x", "128"), ("shadow_soft_shadows", "strange")]);
        assert!(changed_in_game(&data, &o).is_none(), "values the launcher does not offer stay in the file");
        apply(&data, &o).unwrap();
        in_menu(&[("water_reflection_res_x", "1024"), ("texture_level_bias", "-1"), ("lens_flares_screen_res_div_exponent", "4"), ("mirror_quality", "low")]);
        let get = |key: &str| crate::engine_ini::value_in(&std::fs::read_to_string(&ini).unwrap(), key).unwrap();
        for _ in 0..3 {
            o = changed_in_game(&data, &o).unwrap_or(o);
            apply(&data, &o).unwrap();
            assert_eq!(o.graphics.levels, crate::picture::levels(&[("mirror_quality", "low")]));
            assert_eq!(["water_reflection_res_x", "water_reflection_res_y", "texture_level_bias", "lens_flares_screen_res_div_exponent", "mirror_quality"].map(&get), ["1024", "256", "-1", "4", "low"]);
        }
        o.graphics.water_reflections = "low".into();
        apply(&data, &o).unwrap();
        assert_eq!((get("water_reflection_res_x").as_str(), get("water_reflection_res_y").as_str(), get("texture_level_bias").as_str()), ("256", "128", "-1"));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_first_brightness_change_is_kept_too() {
        let (data, file) = game_file("first");
        std::fs::write(&file, picture_file(18, true, false, "1")).unwrap();
        let o = changed_in_game(&data, &Options::default()).unwrap();
        assert_eq!((o.graphics.gamma, o.hdr, o.graphics.motion_blur), (18, false, true));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn an_unreadable_game_file_leaves_the_rest_written() {
        let (data, file) = game_file("unreadable");
        std::fs::write(&file, [0xff, 0xfe, 0x00, 0xd8]).unwrap();
        assert!(changed_in_game(&data, &Options::default()).is_none());
        assert!(apply(&data, &Options::default()).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), [0xff, 0xfe, 0x00, 0xd8]);
        assert!(data.join("7952987A").join("settings.ini").is_file());
        std::fs::remove_dir_all(data).unwrap();
    }
}
