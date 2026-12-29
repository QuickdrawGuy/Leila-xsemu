use super::{Opt, parse};

pub const NAMES: [&str; 2] = ["low-end-30", "high-end-60-pt"];

pub const PRESETS: [(&str, &[(&str, &str)]); 2] = [
    (
        "low-end-30",
        &[
            ("resolution", "1280x720"),
            ("upscaler_mode", "performance"),
            ("frame_rate", "30"),
            ("frame_generation", "off"),
            ("texture_detail", "2 levels down"),
            ("motion_blur", "off"),
            ("volumetrics_raymarch_resolution_unclamped", "off"),
            ("object_detail_distance", "0.5"),
            ("grass_lod", "0.25"),
            ("small_cull_threshold", "2"),
            ("decoration_texture_shift", "2"),
            ("ssro_sample_count", "1"),
            ("water_reflection_res_x", "256"),
            ("water_reflection_res_y", "128"),
            ("water_reflection_ssr", "off"),
            ("shadow_long_shadows", "off"),
            ("shadow_particle_shadows", "off"),
            ("shadow_alpha_tinted_shadows", "off"),
            ("tree_tessellation_enabled", "off"),
            ("damage_models_enabled", "off"),
            ("lens_flares_screen_res_div_exponent", "2"),
            ("rt_dynamic_shadows", "off"),
            ("rt_directional_shadows", "low"),
            ("rt_local_shadows", "low"),
            ("rt_lod_light_shadows", "off"),
            ("directional_shadow_quality", "low"),
            ("local_shadow_quality", "low"),
            ("reflection_quality", "low"),
            ("volumetrics_quality", "low"),
            ("particle_quality", "low"),
            ("water_quality", "low"),
        ],
    ),
    (
        "high-end-60-pt",
        &[
            ("frame_rate", "60"),
            ("upscaler_mode", "performance"),
            ("frame_generation", "4x"),
            ("reflex", "boost"),
            ("foveation", "on"),
            ("ray_reconstruction", "on"),
            ("rt_quality", "Path-traced-like"),
            ("rt_sample_grid", "off"),
            ("rr_preset", "F"),
            ("rr_short_history", "on"),
            ("rr_hit_distance", "on"),
            ("rr_title_reactive", "on"),
            ("rt_dynamic_shadows", "on"),
            ("rt_directional_shadows", "ultra"),
        ],
    ),
];

fn nonempty(v: &str) -> Option<&str> {
    let v = v.trim();
    (!v.is_empty()).then_some(v)
}

pub fn select(env: Option<&str>, file: Option<&str>) -> Option<String> {
    let name = env.and_then(nonempty).or_else(|| file.and_then(nonempty))?;
    if matches!(name.to_ascii_lowercase().as_str(), "default" | "off" | "none") {
        return None;
    }
    Some(name.to_owned())
}

pub fn lookup(name: &str) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
    let name = name.trim();
    PRESETS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(n, rows)| (*n, *rows))
}

pub fn apply(rows: &[(&'static str, &'static str)], opts: &mut [Opt]) -> Vec<String> {
    let mut applied = Vec::new();
    for &(key, text) in rows {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == key) else {
            continue;
        };
        if o.env.is_some() || o.wanted.is_some() {
            continue;
        }
        let Some(i) = parse(o.def, text).flatten() else {
            continue;
        };
        o.wanted = Some(i);
        applied.push(format!("{key}={}", o.def.choices[i].text));
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use leila_game::settings::{SETTINGS, Setting};

    fn opt(def: &'static Setting) -> Opt {
        Opt { def, wanted: None, running: None, queued: None, kept: false, title: None, host: None, env: None }
    }

    fn opts() -> Vec<Opt> {
        SETTINGS.iter().map(opt).collect()
    }

    fn value_after(rows: &[(&'static str, &'static str)], key: &str, pick: fn(&mut Opt)) -> Option<String> {
        let mut o = opts();
        if let Some(opt) = o.iter_mut().find(|o| o.def.key == key) {
            pick(opt);
        }
        apply(rows, &mut o);
        let opt = o.iter().find(|o| o.def.key == key)?;
        let i = opt.wanted?;
        Some(opt.def.choices[i].text.to_owned())
    }

    fn find_row<'a>(rows: &'a [(&'static str, &'static str)], key: &str) -> Option<&'a str> {
        rows.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    #[test]
    fn preset_values_are_offered_choices() {
        assert_eq!(PRESETS.len(), NAMES.len());
        for ((name, rows), expected) in PRESETS.iter().zip(NAMES) {
            assert_eq!(*name, expected);
            let mut keys = std::collections::BTreeSet::new();
            for &(key, text) in *rows {
                assert!(keys.insert(key), "{name}: {key} twice");
                let def = SETTINGS
                    .iter()
                    .find(|s| s.key == key)
                    .unwrap_or_else(|| panic!("{name}: {key} is no option"));
                assert!(
                    parse(def, text).flatten().is_some(),
                    "{name}: {key} = {text:?} is not one of its values"
                );
            }
        }
    }

    #[test]
    fn the_environment_selects_first_and_off_is_none() {
        assert_eq!(select(Some(" low-end-30 "), Some("high-end-60-pt")).as_deref(), Some("low-end-30"));
        assert_eq!(select(None, Some("high-end-60-pt")).as_deref(), Some("high-end-60-pt"));
        assert_eq!(select(Some(""), Some("low-end-30")).as_deref(), Some("low-end-30"));
        for off in ["default", "OFF", "none"] {
            assert_eq!(select(Some(off), Some("low-end-30")), None, "{off:?}");
        }
        assert_eq!(select(Some(" "), Some("low-end-30")).as_deref(), Some("low-end-30"));
        assert_eq!(select(None, None), None);
        assert_eq!(select(Some("unknown"), None).as_deref(), Some("unknown"));
        assert!(lookup("HIGH-END-60-PT").is_some());
        assert!(lookup("unknown").is_none());
    }

    #[test]
    fn explicit_file_values_and_environment_win_over_a_preset() {
        let rows = lookup("high-end-60-pt").unwrap().1;
        assert_eq!(
            value_after(rows, "upscaler_mode", |o| {
                o.wanted = o.def.choices.iter().position(|c| c.text == "balanced");
            })
            .as_deref(),
            Some("balanced")
        );
        assert_eq!(value_after(rows, "upscaler_mode", |o| o.wanted = None).as_deref(), Some("performance"));
        assert_eq!(value_after(rows, "frame_rate", |_| {}).as_deref(), Some("60"));
        let mut o = opts();
        let opt = o.iter_mut().find(|x| x.def.key == "frame_rate").unwrap();
        opt.env = Some(("30".into(), 30.0));
        let applied = apply(rows, &mut o);
        assert!(!applied.iter().any(|s| s.starts_with("frame_rate=")));
        assert!(o.iter().find(|x| x.def.key == "frame_rate").unwrap().wanted.is_none());
    }

    #[test]
    fn high_end_turns_the_rr_sampling_floor_off_and_low_end_targets_thirty() {
        let high = lookup("high-end-60-pt").unwrap().1;
        assert_eq!(find_row(high, "rt_sample_grid"), Some("off"));
        assert_eq!(find_row(high, "rt_quality"), Some("Path-traced-like"));
        assert_eq!(find_row(high, "frame_rate"), Some("60"));
        assert_eq!(find_row(high, "upscaler_mode"), Some("performance"));
        let low = lookup("low-end-30").unwrap().1;
        assert_eq!(find_row(low, "frame_rate"), Some("30"));
        assert_eq!(find_row(low, "resolution"), Some("1280x720"));
        assert_eq!(find_row(low, "frame_generation"), Some("off"));
        assert_eq!(find_row(low, "rt_dynamic_shadows"), Some("off"));
        for (name, rows) in PRESETS {
            let mut o = opts();
            assert_eq!(apply(rows, &mut o).len(), rows.len(), "{name}");
        }
    }
}
