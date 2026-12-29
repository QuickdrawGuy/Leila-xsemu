use crate::config::Graphics;
use std::collections::{BTreeMap, BTreeSet};

pub const CONSOLE: &str = "default";

const QUALITY: &[&str] = &[CONSOLE, "low", "medium", "high", "ultra"];
const SWITCH: &[&str] = &[CONSOLE, "off", "on"];
const DISTANCE: &[&str] = &[CONSOLE, "0.25", "0.5", "0.75", "1", "1.5", "2", "4"];
const STEPS: &[&str] = &[CONSOLE, "0", "1", "2", "3"];
const CROWD: &[&str] = &[CONSOLE, "0%", "25%", "40%", "50%", "75%", "100%", "125%", "150%"];

pub const WATER_SIZE: &str = "water_reflection_res";

pub const LEVELS: &[(&str, &[&str])] = &[
    ("object_detail_distance", DISTANCE),
    ("grass_lod", DISTANCE),
    ("small_cull_threshold", &[CONSOLE, "0", "0.5", "1", "2", "4"]),
    ("tree_quality", QUALITY),
    ("imposter_quality", QUALITY),
    ("tree_tessellation_enabled", SWITCH),
    ("damage_models_enabled", SWITCH),
    ("tessellation", QUALITY),
    ("deepsurface_quality", QUALITY),
    ("decal_quality", QUALITY),
    ("pom_quality", QUALITY),
    ("decoration_texture_shift", STEPS),
    ("texture_streaming_quality", QUALITY),
    ("people_texture_limit", QUALITY),
    ("people_props_texture_limit", QUALITY),
    ("vehicle_texture_limit", QUALITY),
    ("weapon_texture_limit", QUALITY),
    ("lighting_quality", QUALITY),
    ("timecycle_quality", QUALITY),
    ("global_illumination_quality", QUALITY),
    ("reflection_quality", QUALITY),
    ("alpha_transmission", QUALITY),
    ("directional_shadow_quality", QUALITY),
    ("shadow_grass_shadows", QUALITY),
    ("world_height_shadow_quality", STEPS),
    ("local_shadow_quality", QUALITY),
    ("rt_dynamic_shadows", SWITCH),
    ("rt_directional_shadows", QUALITY),
    ("rt_local_shadows", QUALITY),
    ("shadow_particle_shadows", SWITCH),
    ("shadow_alpha_tinted_shadows", SWITCH),
    ("shadow_long_shadows", SWITCH),
    ("shadow_soft_shadows", QUALITY),
    ("bvh_quality", QUALITY),
    ("mirror_quality", QUALITY),
    ("ssro_sample_count", &[CONSOLE, "1", "2", "4", "8"]),
    ("water_quality", QUALITY),
    (WATER_SIZE, &[CONSOLE, "256x128", "512x256", "1024x512", "2048x1024"]),
    ("water_reflection_ssr", SWITCH),
    ("water_lighting_quality", QUALITY),
    ("water_tessellation_quality", QUALITY),
    ("water_simulation_quality", QUALITY),
    ("water_surface_wave_sim_quality", QUALITY),
    ("volumetrics_quality", QUALITY),
    ("volumetrics_lighting_quality", QUALITY),
    ("volumetrics_raymarch_resolution_unclamped", SWITCH),
    ("particle_quality", QUALITY),
    ("hair_gpu_memory_budget", QUALITY),
    ("hair_simulation_quality", QUALITY),
    ("fur_display_quality", QUALITY),
    ("subsurface_scatter_quality", QUALITY),
    ("lens_flares_screen_res_div_exponent", STEPS),
    ("texture_quality", QUALITY),
    ("draw_scale", &[CONSOLE, "50%", "60%", "70%", "80%", "90%", "100%"]),
    ("crowd_density", CROWD),
    ("traffic_density", CROWD),
    ("directional_screen_space_shadow_quality", STEPS),
    ("shadow_alpha_shadow_quality", QUALITY),
    ("rt_lod_light_shadows", SWITCH),
    ("vehicle_hd_count", &[CONSOLE, "0", "1", "2", "3", "4", "6", "8"]),
    ("texture_upgrades_a_frame", &[CONSOLE, "5", "10", "20", "40"]),
];

pub const DIALS: [&str; 3] = ["draw_scale", "crowd_density", "traffic_density"];

pub const EXTRAS: &[(&str, &[(&str, &str)])] = &[
    ("sharp-angles", &[("LEILA_ANISO_16", "1")]),
    ("steady-light", &[("LEILA_GI_STEADY", "1")]),
    ("leaf-shadows", &[("LEILA_SUN_ALPHA_FAR", "1"), ("LEILA_SUN_ALPHA_TEST", "1")]),
    ("closed-shadows", &[("LEILA_SHADOW_COVERAGE", "1")]),
    ("clean-glass", &[("LEILA_ALPHA_RESOLVE_GRID", "1")]),
    ("soft-glass", &[("LEILA_ALPHA_RESOLVE_SOFT", "1")]),
    ("rain", &[("LEILA_RAIN", "1")]),
    ("seasons", &[("LEILA_WEATHER", "seasons")]),
    ("changing-weather", &[("LEILA_WEATHER", "classic")]),
    ("fast-textures", &[("LEILA_TEX_JOB_LIMITS", "auto"), ("LEILA_TEX_SPEED_DEMOTE", "off")]),
    ("clear-particles", &[("LEILA_DLSS_REACTIVE", "1")]),
    ("menu-edges", &[("LEILA_HDR_FIXES", "1")]),
    ("single-bars", &[("LEILA_ULTRAWIDE_LETTERBOX", "1")]),
    ("memory-back", &[]),
    ("memory-ease", &[("LEILA_STREAM_PRESSURE", "1")]),
    ("whole-world", &[("LEILA_GEOMETRY_WHOLE", "1")]),
    ("hair-shadows", &[("LEILA_HAIR_TILE_SHADOWS", "1")]),
    ("small-text", &[("LEILA_PLANE_AREA", "1")]),
];

const NOT_IN_SAFE_PICTURE: &[&str] =
    &["sharp-angles", "steady-light", "leaf-shadows", "closed-shadows", "clean-glass", "soft-glass", "clear-particles", "menu-edges", "hair-shadows", "small-text"];

pub const OUTSIDE_PRESETS: &[&str] = &["rain", "seasons", "changing-weather", "clear-particles", "menu-edges", "single-bars", "small-text", "memory-back", "memory-ease", "whole-world"];

const ULTRA_LIGHT: [(&str, &str); 2] = [("LEILA_RT_FULLRES_REFLECTIONS", "1"), ("LEILA_WATER_ULTRA_GI", "1")];

pub const SERIES_S: &[(&str, &str)] = &[
    ("object_detail_distance", CONSOLE),
    ("grass_lod", CONSOLE),
    ("small_cull_threshold", CONSOLE),
    ("tree_quality", CONSOLE),
    ("imposter_quality", CONSOLE),
    ("tree_tessellation_enabled", CONSOLE),
    ("damage_models_enabled", CONSOLE),
    ("decoration_texture_shift", CONSOLE),
    ("texture_quality", CONSOLE),
    ("texture_streaming_quality", CONSOLE),
    ("lighting_quality", CONSOLE),
    ("timecycle_quality", CONSOLE),
    ("alpha_transmission", CONSOLE),
    ("local_shadow_quality", CONSOLE),
    ("rt_dynamic_shadows", CONSOLE),
    ("rt_directional_shadows", CONSOLE),
    ("rt_local_shadows", CONSOLE),
    ("shadow_particle_shadows", CONSOLE),
    ("shadow_alpha_tinted_shadows", CONSOLE),
    ("shadow_long_shadows", CONSOLE),
    ("bvh_quality", CONSOLE),
    ("mirror_quality", CONSOLE),
    ("ssro_sample_count", CONSOLE),
    ("water_quality", CONSOLE),
    (WATER_SIZE, CONSOLE),
    ("water_reflection_ssr", CONSOLE),
    ("water_lighting_quality", CONSOLE),
    ("water_tessellation_quality", CONSOLE),
    ("volumetrics_quality", CONSOLE),
    ("volumetrics_lighting_quality", CONSOLE),
    ("volumetrics_raymarch_resolution_unclamped", CONSOLE),
    ("hair_gpu_memory_budget", CONSOLE),
    ("hair_simulation_quality", CONSOLE),
    ("lens_flares_screen_res_div_exponent", CONSOLE),
];

pub const MORE_FPS: &[(&str, &str)] = &[
    ("rt_dynamic_shadows", "off"),
    ("shadow_particle_shadows", "off"),
    ("mirror_quality", "medium"),
    ("water_lighting_quality", "medium"),
    ("water_reflection_ssr", "off"),
    ("volumetrics_quality", "medium"),
    ("grass_lod", "0.5"),
];

pub const HIGH_FPS: &[(&str, &str)] = &[
    ("directional_shadow_quality", "low"),
    ("mirror_quality", "low"),
    ("water_lighting_quality", "low"),
    ("water_quality", "low"),
    (WATER_SIZE, "256x128"),
    ("volumetrics_quality", "low"),
    ("ssro_sample_count", "1"),
    ("alpha_transmission", "medium"),
];

pub const MAX_FPS: &[(&str, &str)] = &[
    ("lighting_quality", "low"),
    ("alpha_transmission", "low"),
    ("grass_lod", "0.25"),
    ("object_detail_distance", "0.75"),
    ("small_cull_threshold", "2"),
    ("decoration_texture_shift", "2"),
    ("particle_quality", "low"),
    ("fur_display_quality", "low"),
];

pub const SERIES_X: &[(&str, &str)] = &[
    ("grass_lod", CONSOLE),
    ("decoration_texture_shift", CONSOLE),
    ("alpha_transmission", CONSOLE),
    ("local_shadow_quality", CONSOLE),
    ("rt_dynamic_shadows", CONSOLE),
    ("shadow_particle_shadows", CONSOLE),
    ("shadow_alpha_tinted_shadows", CONSOLE),
    ("shadow_long_shadows", CONSOLE),
    ("bvh_quality", CONSOLE),
    ("mirror_quality", CONSOLE),
    ("water_quality", CONSOLE),
    ("water_reflection_ssr", CONSOLE),
    ("water_lighting_quality", CONSOLE),
    ("volumetrics_quality", CONSOLE),
    ("hair_gpu_memory_budget", CONSOLE),
    ("hair_simulation_quality", CONSOLE),
];

pub const CINEMATIC: &[(&str, &str)] = &[
    ("directional_shadow_quality", "ultra"),
    ("shadow_grass_shadows", "ultra"),
    ("world_height_shadow_quality", "3"),
    ("local_shadow_quality", "ultra"),
    ("rt_dynamic_shadows", "on"),
    ("shadow_long_shadows", "on"),
    ("mirror_quality", "ultra"),
    ("ssro_sample_count", "4"),
    ("water_quality", "ultra"),
    (WATER_SIZE, "1024x512"),
    ("water_lighting_quality", "ultra"),
    ("volumetrics_quality", "ultra"),
    ("volumetrics_lighting_quality", "high"),
];

pub const PS5_PRO: &[(&str, &str)] = &[
    ("directional_shadow_quality", "high"),
    ("shadow_grass_shadows", "high"),
    ("local_shadow_quality", "high"),
    ("rt_dynamic_shadows", "on"),
    ("mirror_quality", "high"),
    ("ssro_sample_count", "4"),
    ("water_lighting_quality", "high"),
    ("hair_simulation_quality", "high"),
];

pub const PS5_PRO_EXTRAS: &[&str] = &["sharp-angles", "steady-light", "clean-glass"];

pub const MAXIMUM: &[(&str, &str)] = &[
    ("object_detail_distance", "2"),
    ("grass_lod", "2"),
    ("small_cull_threshold", "0.5"),
    ("tree_quality", "ultra"),
    ("imposter_quality", "ultra"),
    ("tree_tessellation_enabled", "on"),
    ("tessellation", "ultra"),
    ("deepsurface_quality", "ultra"),
    ("decal_quality", "ultra"),
    ("pom_quality", "ultra"),
    ("decoration_texture_shift", "0"),
    ("texture_streaming_quality", "ultra"),
    ("people_texture_limit", "ultra"),
    ("people_props_texture_limit", "ultra"),
    ("vehicle_texture_limit", "ultra"),
    ("weapon_texture_limit", "ultra"),
    ("lighting_quality", "ultra"),
    ("timecycle_quality", "ultra"),
    ("alpha_transmission", CONSOLE),
    ("directional_shadow_quality", "ultra"),
    ("shadow_grass_shadows", "ultra"),
    ("world_height_shadow_quality", "3"),
    ("local_shadow_quality", "ultra"),
    ("shadow_particle_shadows", "on"),
    ("shadow_alpha_tinted_shadows", "on"),
    ("shadow_long_shadows", "on"),
    ("bvh_quality", "high"),
    ("mirror_quality", "ultra"),
    ("ssro_sample_count", "8"),
    ("water_quality", "ultra"),
    (WATER_SIZE, "2048x1024"),
    ("water_reflection_ssr", "on"),
    ("water_lighting_quality", "ultra"),
    ("water_tessellation_quality", "ultra"),
    ("water_simulation_quality", "ultra"),
    ("water_surface_wave_sim_quality", "ultra"),
    ("volumetrics_quality", "ultra"),
    ("volumetrics_lighting_quality", "ultra"),
    ("volumetrics_raymarch_resolution_unclamped", "on"),
    ("particle_quality", "ultra"),
    ("hair_gpu_memory_budget", "ultra"),
    ("hair_simulation_quality", "ultra"),
    ("fur_display_quality", "ultra"),
    ("subsurface_scatter_quality", "ultra"),
    ("lens_flares_screen_res_div_exponent", "0"),
];

pub const MAXIMUM_EXTRAS: &[&str] = &["sharp-angles", "steady-light", "leaf-shadows", "clean-glass"];

pub fn levels(list: &[(&str, &str)]) -> BTreeMap<String, String> {
    list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

pub fn extras(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|id| id.to_string()).collect()
}

pub fn outside_presets(g: &Graphics) -> impl Iterator<Item = &String> {
    g.extras.iter().filter(|id| OUTSIDE_PRESETS.contains(&id.as_str()))
}

pub fn preset_extras(g: &Graphics) -> impl Iterator<Item = &String> {
    g.extras.iter().filter(|id| !OUTSIDE_PRESETS.contains(&id.as_str()))
}

pub fn drop_unknown(g: &mut Graphics) {
    g.levels.retain(|k, v| LEVELS.iter().any(|(key, offered)| key == k && offered.contains(&v.as_str())));
    g.extras.retain(|id| EXTRAS.iter().any(|(known, _)| known == id));
}

pub fn supported(g: &Graphics) -> bool {
    g.levels.iter().all(|(k, v)| LEVELS.iter().any(|(key, offered)| key == k && offered.contains(&v.as_str())))
        && g.extras.iter().all(|id| EXTRAS.iter().any(|(known, _)| known == id))
}

pub fn engine_levels(g: &Graphics) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (key, _) in LEVELS {
        let Some(value) = g.levels.get(*key) else { continue };
        if DIALS.contains(key) && value == CONSOLE {
            continue;
        }
        if *key == WATER_SIZE {
            let (x, y) = value.split_once('x').unwrap_or((CONSOLE, CONSOLE));
            out.push(("water_reflection_res_x", x.to_string()));
            out.push(("water_reflection_res_y", y.to_string()));
        } else {
            out.push((*key, value.clone()));
        }
    }
    out
}

pub fn switches(g: &Graphics, safe: bool) -> Vec<(&'static str, &'static str)> {
    let chosen = |id: &str| {
        g.extras.contains(id) && !(id == "changing-weather" && g.extras.contains("seasons")) && !(safe && NOT_IN_SAFE_PICTURE.contains(&id))
    };
    let mut out: Vec<_> = EXTRAS.iter().filter(|(id, _)| chosen(id)).flat_map(|(_, env)| env.iter().copied()).collect();
    if g.levels.values().any(|v| v == "ultra") {
        out.push(("LEILA_ALIAS_PAGES", "0xFFFF"));
    }
    if g.levels.get("global_illumination_quality").is_some_and(|v| v == "ultra") {
        out.extend(ULTRA_LIGHT);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Options};
    use crate::game_settings::engine_values;
    use std::collections::HashMap;

    fn sent(o: &Options) -> HashMap<&'static str, String> {
        engine_values(o).into_iter().map(|(_, k, v)| (k, v)).collect()
    }

    #[test]
    fn every_offered_level_reaches_the_engine_once() {
        for (key, offered) in LEVELS {
            for value in *offered {
                let mut o = Options::default();
                o.graphics.levels.insert(key.to_string(), value.to_string());
                o.validate().unwrap();
                let list = engine_values(&o);
                let mut names: Vec<_> = list.iter().map(|(_, k, _)| *k).collect();
                names.sort();
                let count = names.len();
                names.dedup();
                assert_eq!(names.len(), count, "{key}");
                let got = sent(&o);
                if *key == WATER_SIZE {
                    let (x, y) = value.split_once('x').unwrap_or((CONSOLE, CONSOLE));
                    assert_eq!((got["water_reflection_res_x"].as_str(), got["water_reflection_res_y"].as_str()), (x, y));
                } else if DIALS.contains(key) && *value == CONSOLE {
                    assert!(!got.contains_key(key), "{key}");
                } else {
                    assert_eq!(got[key], *value, "{key}");
                }
            }
        }
    }

    #[test]
    fn a_preset_level_always_changes_something() {
        let usual = sent(&Options::default());
        for (key, value) in SERIES_S.iter().chain(SERIES_X).chain(CINEMATIC).chain(MAXIMUM) {
            assert_ne!(usual.get(key).map(String::as_str), Some(*value), "{key}");
        }
    }

    #[test]
    fn people_traffic_and_draw_distance_are_sent_only_when_changed() {
        let plain = engine_values(&Options::default());
        for key in DIALS {
            assert!(plain.iter().all(|(_, k, _)| *k != key), "{key}");
            let mut o = Options::default();
            o.graphics.levels.insert(key.into(), CONSOLE.into());
            assert_eq!(engine_values(&o), plain, "{key}");
            o.graphics.levels.insert(key.into(), "50%".into());
            assert!(engine_values(&o).contains(&("untested", key, "50%".into())), "{key}");
            o.graphics.levels.insert(key.into(), "55%".into());
            assert!(o.validate().is_err(), "{key}");
        }
    }

    #[test]
    fn unknown_levels_and_extras_are_refused() {
        for (key, value) in [("grass_lod", "9"), ("shader", "on"), ("rt_dynamic_shadows", "ultra")] {
            let mut o = Options::default();
            o.graphics.levels.insert(key.into(), value.into());
            assert!(o.validate().is_err(), "{key}");
        }
        let mut o = Options::default();
        o.graphics.extras.insert("unknown".into());
        assert!(o.validate().is_err());
    }

    #[test]
    fn extras_are_sent_only_when_on() {
        let specs = crate::launch::test_specs();
        let env = |cfg: &Config| crate::one_setting::whole(cfg, &specs).into_iter().collect::<HashMap<_, _>>();
        let mut cfg = Config::default();
        let plain = env(&cfg);
        for (id, switches) in EXTRAS {
            let mut one = cfg.clone();
            one.options.graphics.extras.insert(id.to_string());
            one.options.validate().unwrap();
            let on = env(&one);
            for (key, value) in *switches {
                assert!(!plain.contains_key(*key), "{key}");
                assert_eq!(on[*key], *value, "{key}");
            }
            assert_eq!(on.len(), plain.len() + switches.len(), "{id}");
        }
        assert!(!plain.contains_key("LEILA_ALIAS_PAGES"));
        cfg.options.graphics.levels = levels(MAXIMUM);
        assert_eq!(env(&cfg)["LEILA_ALIAS_PAGES"], "0xFFFF");
        assert!(ULTRA_LIGHT.iter().all(|(key, _)| !env(&cfg).contains_key(*key)));
        for (level, count) in [("high", 0), ("ultra", 2)] {
            cfg.options.graphics.levels.insert("global_illumination_quality".into(), level.into());
            assert_eq!(ULTRA_LIGHT.iter().filter(|(key, value)| env(&cfg).get(*key).is_some_and(|v| v == value)).count(), count, "{level}");
        }
    }

    #[test]
    fn only_one_kind_of_weather_is_sent() {
        let mut g = Graphics::default();
        g.extras = extras(&["changing-weather", "seasons"]);
        assert_eq!(switches(&g, true), [("LEILA_WEATHER", "seasons")]);
        g.extras.remove("seasons");
        assert_eq!(switches(&g, false), [("LEILA_WEATHER", "classic")]);
    }

    #[test]
    fn a_preset_leaves_weather_screen_and_memory_choices_alone() {
        for p in &crate::presets::PRESETS {
            let (mut o, mut saved) = (Options::default(), crate::presets::Saved::default());
            o.graphics.extras = extras(OUTSIDE_PRESETS);
            o.graphics.extras.insert("soft-glass".into());
            crate::presets::apply(p, &mut o, &mut saved);
            assert!(OUTSIDE_PRESETS.iter().all(|id| o.graphics.extras.contains(*id)), "{}", p.id);
            assert!(!o.graphics.extras.contains("soft-glass"), "{}", p.id);
            assert!(crate::presets::matches(p, &o), "{}", p.id);
        }
    }

    #[test]
    fn no_preset_changes_the_weather_or_uses_a_level_with_a_known_fault() {
        for p in &crate::presets::PRESETS {
            let g = crate::presets::graphics(p);
            assert!(supported(&g));
            for id in ["soft-glass", "closed-shadows", "fast-textures", "hair-shadows"].iter().chain(OUTSIDE_PRESETS) {
                assert!(!g.extras.contains(*id), "{}", p.id);
            }
            for key in ["rt_directional_shadows", "rt_local_shadows", "shadow_soft_shadows", "global_illumination_quality", "reflection_quality"] {
                assert!(g.levels.get(key).is_none_or(|v| v == CONSOLE), "{}: {key}", p.id);
            }
        }
    }
}
