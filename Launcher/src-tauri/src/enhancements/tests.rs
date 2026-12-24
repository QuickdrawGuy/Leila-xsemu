use super::*;

fn config(name: &str) -> Config {
    Config {
        install_dir: std::env::temp_dir().join(format!("leila-enhance-{name}-{}", std::process::id())),
        ..Default::default()
    }
}

fn pc(vendor: &str, name: &str) -> Specs {
    Specs {
        cpu: "test".into(),
        cores: 8,
        threads: 8,
        avx2: true,
        avx512: false,
        avx2_half: false,
        ram_mb: 16384,
        os: "Windows".into(),
        os_build: 26100,
        gpu: Some(system::Gpu { vendor: vendor.into(), name: name.into(), vram_mb: 8192, device_id: 0, shared_mb: 0, integrated: false }),
        hybrid: false,
        on_battery: false,
        battery_saver: false,
        page_file: None,
        platform: Default::default(),
    }
}

fn full() -> Support {
    Support { device: system::Features { upload: true, vrs: true, ..Default::default() }, dlss_ready: true, denoiser: true, warp: true }
}

fn settings(cfg: &Config, specs: &Specs) -> Panel {
    Panel::new(cfg, specs, &engine_ini::read(&cfg.data_dir()).unwrap(), full())
}

#[test]
fn changes_keep_other_menu_values() {
    let mut cfg = config("custom");
    let nv = pc("NVIDIA", "RTX 5080");
    cfg.options.dlss = "ultraquality".into();
    let dir = cfg.data_dir().join("7952987A");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.ini");
    let ini = "\u{feff}[picture]\r\nray_reconstruction = on ; keep this\r\n";
    let bytes: Vec<_> = ini.encode_utf16().flat_map(u16::to_le_bytes).collect();
    std::fs::write(&path, &bytes).unwrap();
    let panel = settings(&cfg, &nv);
    let json = serde_json::to_value(&panel).unwrap();
    assert_eq!(json["blocked"]["rayRegen"], "rx9000");
    assert!(json["current"].is_null());
    assert!(panel.enabled.contains(&RayReconstruction));
    let action = serde_json::from_str(r#"{"toggle":["rayReconstruction",false]}"#).unwrap();
    panel.apply(&mut cfg, action).unwrap();
    assert!(engine_ini::read(&cfg.data_dir()).unwrap().contains("ray_reconstruction = off ; keep this"));
    std::fs::remove_dir_all(&cfg.install_dir).unwrap();
}

#[test]
fn picture_toggles_write_one_menu_value_and_map_to_exact_play_flags() {
    let nv = pc("NVIDIA", "RTX 5080");
    let amd = pc("AMD", "Radeon RX 9070 XT");
    for (f, specs, ini_key, flag) in [
        (RtQuality, &nv, "rt_quality", "LEILA_RT_QUALITY"),
        (RayReconstruction, &nv, "ray_reconstruction", "LEILA_RAY_RECONSTRUCTION"),
        (FrameWarp, &nv, "frame_warp", "LEILA_FRAME_WARP"),
        (RayRegen, &amd, "fsr_ray_regeneration", "LEILA_FSR_RAY_REGEN"),
        (Foveation, &amd, "foveation", "LEILA_FOVEATION"),
    ] {
        let mut cfg = config("mapping");
        cfg.options.resolution = "3440x1440".into();
        engine_ini::write(
            &cfg.data_dir(),
            &[("picture", "reflex", "boost".into()), ("picture", ini_key, "off".into())],
        )
        .unwrap();
        settings(&cfg, specs).apply(&mut cfg, Change::Toggle(f, true)).unwrap();
        let ini = engine_ini::read(&cfg.data_dir()).unwrap();
        assert_eq!(ini.matches(ini_key).count(), 1);
        assert!(ini.contains("reflex = boost"));
        assert!(selected(&ini, ini_key));
        let mut expected = vec![(flag.into(), "1".into())];
        if f == RtQuality {
            expected.push(("LEILA_RAY_RECONSTRUCTION".into(), "1".into()));
        }
        assert_eq!(opt_in_flags(&cfg, &full().blocked(&cfg, specs)), expected);
        let blocked = Blocked::from([(f, "missing")]);
        assert!(opt_in_flags(&cfg, &blocked).contains(&(flag.into(), "0".into())));
        settings(&cfg, specs).apply(&mut cfg, Change::Preset(Preset::Default)).unwrap();
        assert!(cfg.managed_picture.is_empty());
        assert!(switches(&cfg, specs).is_empty());
        assert_eq!(settings(&cfg, specs).current, Some(Preset::Default));
        std::fs::remove_dir_all(&cfg.install_dir).unwrap();
    }
}

#[test]
fn vendor_and_file_gates_apply_even_to_direct_commands() {
    let mut cfg = config("gates");
    for (vendor, model, expected) in [
        ("NVIDIA", "RTX 5080", Some(Preset::Nvidia)),
        ("NVIDIA", "GTX 1660", None),
        ("AMD", "Radeon RX 6700 XT", None),
        ("AMD", "Radeon RX 7900 XTX", None),
        ("AMD", "Radeon RX 9070 XT", Some(Preset::Amd)),
        ("Intel", "Arc A770", None),
        ("Other", "RTX 5080", None),
    ] {
        let specs = pc(vendor, model);
        let panel = settings(&cfg, &specs);
        for p in [Preset::Amd, Preset::Nvidia] {
            assert_eq!(panel.presets.contains_key(&p), Some(p) == expected);
            if Some(p) != expected {
                assert!(panel.apply(&mut cfg, Change::Preset(p)).is_err());
            }
        }
        for features in panel.presets.values() {
            assert!(features.iter().all(|f| !panel.blocked.contains_key(f)));
        }
        for &f in panel.blocked.keys() {
            assert!(panel.apply(&mut cfg, Change::Toggle(f, true)).is_err());
        }
    }
    let amd = pc("AMD", "RX 9070");
    let nv = pc("NVIDIA", "RTX 5080");
    let missing = Panel::new(&cfg, &amd, "", Support::default());
    assert_eq!(missing.blocked[&RayRegen], "amdDll");
    assert!(!missing.presets.contains_key(&Preset::Amd));
    let no_warp = Panel::new(&cfg, &nv, "", Support { warp: false, ..full() });
    assert_eq!(no_warp.presets[&Preset::Nvidia], Selection::from([RtQuality, RayReconstruction]));
    assert_eq!(
        settings(&cfg, &nv).presets[&Preset::Nvidia],
        Selection::from([RtQuality, RayReconstruction, FrameWarp])
    );
    cfg.options.upscaler = "fsr".into();
    assert!(!settings(&cfg, &nv).presets.contains_key(&Preset::Nvidia));
}

#[test]
fn existing_ini_stays_live_and_ultra_quality_reuses_the_upscaler() {
    let mut cfg = config("ultra");
    let nv = pc("NVIDIA", "RTX 4070");
    let ini = "[picture]\nray_reconstruction = on\n";
    let panel = Panel::new(&cfg, &nv, ini, full());
    assert_eq!(panel.enabled, Selection::from([RayReconstruction]));
    assert_eq!(panel.current, None);
    assert!(switches(&cfg, &nv).is_empty());
    assert_eq!(panel.blocked[&Foveation], "wide");
    cfg.options.resolution = "5120x1440".into();
    assert_eq!(Support::default().blocked(&cfg, &nv)[&Foveation], "vrs");
    cfg.options.dlss = "dlaa".into();
    assert_eq!(full().blocked(&cfg, &nv)[&Foveation], "belowNative");
    settings(&cfg, &nv).apply(&mut cfg, Change::Toggle(UltraQuality, true)).unwrap();
    assert!(!full().blocked(&cfg, &nv).contains_key(&Foveation));
    assert!(launch::switches(&cfg, &nv).contains(&("LEILA_UPSCALER_SCALE".into(), "0.77".into())));
    download::fake_streamline(&cfg.nvidia_dir());
    settings(&cfg, &nv).apply(&mut cfg, Change::Preset(Preset::Nvidia)).unwrap();
    let rr =
        |cfg: &Config| launch::switches(cfg, &nv).into_iter().find(|(k, _)| k == "LEILA_RAY_RECONSTRUCTION").unwrap().1;
    assert_eq!(rr(&cfg), "0");
    download::fake_ray_reconstruction(&cfg.nvidia_dir());
    assert_eq!(rr(&cfg), "1");
    assert_eq!(cfg.options.dlss, "ultraquality");
    let grid = |cfg: &Config| launch::environment(cfg, &nv).into_iter().filter(|(k, v)| k == "LEILA_ALPHA_RESOLVE_GRID" && v == "1").count();
    let mut both = cfg.clone();
    both.options.graphics.extras.insert("clean-glass".into());
    assert_eq!((grid(&cfg), grid(&both)), (1, 1));
    both.options.fixes.insert("LEILA_SAFE_PICTURE".into(), true);
    assert_eq!(grid(&both), 1);
    std::fs::remove_dir_all(&cfg.install_dir).unwrap();
}

#[test]
fn presets_turn_picture_extras_off_and_undo_brings_them_back() {
    let mut cfg = config("look");
    let nv = pc("NVIDIA", "RTX 5080");
    settings(&cfg, &nv).apply(&mut cfg, Change::Preset(Preset::Nvidia)).unwrap();
    assert_eq!(look(&cfg), Selection::from([RtQuality, RayReconstruction]));
    assert_eq!(crate::presets::status(&cfg, &nv).current, crate::presets::CUSTOM);
    let (options, saved) = (cfg.options.clone(), cfg.presets.clone());
    crate::presets::choose(&mut cfg, options, saved).unwrap();
    assert!(look(&cfg).is_empty());
    assert_eq!(cfg.managed_picture, Selection::from([FrameWarp]));
    assert_eq!(crate::presets::status(&cfg, &nv).current, "console");
    crate::presets::go_back(&mut cfg).unwrap();
    assert_eq!(look(&cfg), Selection::from([RtQuality, RayReconstruction]));
    std::fs::remove_dir_all(&cfg.install_dir).unwrap();
}
