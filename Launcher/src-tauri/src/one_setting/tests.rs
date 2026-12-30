use super::*;
use crate::config::Config;

const NVIDIA: Run = Run { upscaler: "dlss", nvidia: true, kind: "fsr", times: Some(2), nvidia_timing: false, instead: None };

struct Folder {
    data: PathBuf,
}

impl Folder {
    fn new(name: &str) -> Self {
        let data = std::env::temp_dir().join(format!("leila-one-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("7952987A").join("saves")).unwrap();
        Self { data }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.data.join("7952987A").join(name)
    }

    fn menu(&self) -> BTreeMap<String, String> {
        let text = std::fs::read_to_string(self.file("menu_style.ini")).unwrap_or_default();
        text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().into(), v.trim().into())).collect()
    }

    fn settings(&self, key: &str) -> Option<String> {
        engine_ini::value_in(&std::fs::read_to_string(self.file("settings.ini")).unwrap_or_default(), key)
    }

    fn in_menu(&self, key: &str, to: Option<&str>) {
        let mut all = self.menu();
        match to {
            Some(v) => all.insert(key.into(), v.into()),
            None => all.remove(key),
        };
        std::fs::write(self.file("menu_style.ini"), all.iter().map(|(k, v)| format!("{k} = {v}\n")).collect::<String>()).unwrap();
    }

    fn in_settings(&self, key: &str, to: &str) {
        let text = std::fs::read_to_string(self.file("settings.ini")).unwrap();
        let line = |l: &str| if l.split('=').next().unwrap().trim() == key { format!("{key} = {to}") } else { l.to_owned() };
        assert!(text.lines().any(|l| l.split('=').next().unwrap().trim() == key), "{key}");
        std::fs::write(self.file("settings.ini"), text.lines().map(line).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    }

    fn start(&self, o: &Options) {
        write(&self.data, o, Some(&NVIDIA)).unwrap();
    }

    fn read_back(&self, o: &mut Options) {
        if let Some(t) = taken(&self.data, o) {
            agree(&self.data, &t).unwrap();
            *o = t.options;
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn text(o: &Options) -> String {
    serde_json::to_string(o).unwrap()
}

#[test]
fn an_untouched_player_gets_the_same_start_as_before() {
    let p = Folder::new("untouched");
    let mut o = Options::default();
    p.start(&o);
    assert_eq!(p.menu(), BTreeMap::from([("discord".into(), "1".into()), ("display_mode".into(), "borderless".into())]));
    let want = [("resolution", "1920x1080"), ("upscaler", "dlss"), ("upscaler_mode", "console"), ("upscaler_sharpening", "0.3"), ("reflex", "boost"), ("frame_generation", "2x"), ("frame_generator", "fsr"), ("frame_rate", "no limit"), ("texture_detail", "1 level down")];
    for (key, value) in want {
        assert_eq!(p.settings(key).as_deref(), Some(value), "{key}");
    }
    let before = text(&o);
    assert!(taken(&p.data, &o).is_none());
    p.read_back(&mut o);
    assert_eq!(text(&o), before);
    let files = || ["menu_style.ini", "menu_style.ini.leila", "settings.ini"].map(|f| std::fs::read(p.file(f)).unwrap());
    let first = files();
    p.start(&o);
    assert_eq!(files(), first);
}

#[test]
fn no_shared_choice_is_sent_as_a_variable() {
    let specs = crate::launch::test_specs();
    let mut cfg = Config { install_dir: std::env::temp_dir().join("leila-one-none"), ..Default::default() };
    cfg.options.hdr = true;
    cfg.options.stretch = true;
    cfg.options.overlay = "mini".into();
    cfg.options.kept_mips_mb = Some(256);
    cfg.options.dlss_model = "K".into();
    for switch in fixes() {
        cfg.options.fixes.insert(switch.into(), true);
    }
    cfg.options.graphics.extras = picture::EXTRAS.iter().map(|(id, _)| id.to_string()).collect();
    let sent = launch::environment(&cfg, &specs);
    let shared = variables(&cfg.options, &NVIDIA);
    assert!(shared.len() > 25);
    for (key, _) in shared {
        assert!(!sent.iter().any(|(k, _)| *k == key), "{key}");
    }
}

#[test]
fn every_choice_in_the_launcher_is_seen_in_the_menu_and_can_be_taken_back_there() {
    let changes: &[(&str, &str, fn(&mut Options))] = &[
        ("sharp_angles", "1", |o| _ = o.graphics.extras.insert("sharp-angles".into())),
        ("fast_textures", "1", |o| _ = o.graphics.extras.insert("fast-textures".into())),
        ("steady_light", "1", |o| _ = o.graphics.extras.insert("steady-light".into())),
        ("leaf_shadows", "1", |o| _ = o.graphics.extras.insert("leaf-shadows".into())),
        ("closed_shadows", "1", |o| _ = o.graphics.extras.insert("closed-shadows".into())),
        ("hair_shadows", "1", |o| _ = o.graphics.extras.insert("hair-shadows".into())),
        ("glass", "clean", |o| _ = o.graphics.extras.insert("clean-glass".into())),
        ("glass", "soft", |o| o.graphics.extras.extend(["clean-glass".into(), "soft-glass".into()])),
        ("window_fence", "1", |o| _ = o.fixes.insert("LEILA_WINDOW_FENCE".into(), true)),
        ("rain", "1", |o| _ = o.graphics.extras.insert("rain".into())),
        ("weather", "classic", |o| _ = o.graphics.extras.insert("changing-weather".into())),
        ("weather", "seasons", |o| _ = o.graphics.extras.insert("seasons".into())),
        ("clear_particles", "1", |o| _ = o.graphics.extras.insert("clear-particles".into())),
        ("menu_edges", "1", |o| _ = o.graphics.extras.insert("menu-edges".into())),
        ("single_bars", "1", |o| _ = o.graphics.extras.insert("single-bars".into())),
        ("small_text", "1", |o| _ = o.graphics.extras.insert("small-text".into())),
        ("memory_back", "0", |o| _ = o.fixes.insert("LEILA_CARD_ROOM".into(), true)),
        ("memory_ease", "1", |o| _ = o.graphics.extras.insert("memory-ease".into())),
        ("whole_world", "1", |o| _ = o.graphics.extras.insert("whole-world".into())),
        ("depth_of_field", "0", |o| _ = o.fixes.insert("LEILA_DOF".into(), true)),
        ("light_shapes", "0", |o| _ = o.fixes.insert("LEILA_MESH_LEAN".into(), true)),
        ("straight_to_card", "0", |o| _ = o.fixes.insert("LEILA_CARD_WINDOW".into(), true)),
        ("straight_to_card", "2", |o| _ = o.fixes.insert("LEILA_HEAP_DIRECT".into(), true)),
        ("dlss_model", "E", |o| o.dlss_model = "classic".into()),
        ("dlss_model", "K", |o| o.dlss_model = "K".into()),
        ("hdr", "1", |o| o.hdr = true),
        ("hdr_brightness", "210", |o| o.paper_white = 210),
        ("kept_textures", "256", |o| o.kept_mips_mb = Some(256)),
        ("stretch", "1", |o| o.stretch = true),
        ("perf_overlay", "mini", |o| o.overlay = "mini".into()),
        ("perf_overlay", "1", |o| o.overlay = "medium".into()),
        ("hudless", "0", |o| o.hudless = false),
        ("fsr_multi", "1", |o| o.fsr_multi = true),
        ("fg_even_steps", "1", |o| o.even_steps = true),
        ("room_echo", "0", |o| o.reverb = false),
        ("mod_menu", "0", |o| o.mod_menu = false),
        ("keyboard_mouse", "0", |o| o.mouse_keyboard = false),
        ("skip_intro", "1", |o| o.skip_intro = true),
        ("long_loads", "1", |o| o.watchdog_off = true),
        ("prompts", "keys", |o| o.prompts = "keys".into()),
        ("ds_triggers", "0", |o| o.triggers = "0".into()),
        ("ds_haptics", "1", |o| o.haptics = "1".into()),
        ("touchpad", "split", |o| o.touchpad = "split".into()),
        ("effect_wait", "8", |o| o.pipeline_wait = 8),
        ("processor", "together", |o| _ = o.fixes.insert("LEILA_CORES".into(), true)),
    ];
    let named: std::collections::BTreeSet<&str> = changes.iter().map(|c| c.0).chain(["stream_budget", "display_mode", "fg_backend", "discord"]).collect();
    let rows: std::collections::BTreeSet<&str> = SHARED.iter().filter(|r| r.place == Place::Menu).map(|r| r.key).collect();
    assert_eq!(named, rows);
    for (key, value, change) in changes {
        let p = Folder::new(&format!("menu-{key}-{value}"));
        let mut o = Options::default();
        let plain = text(&o);
        p.start(&o);
        change(&mut o);
        o.validate().unwrap();
        let chosen = text(&o);
        p.start(&o);
        assert_eq!(p.menu().get(*key).map(String::as_str), Some(*value), "{key}");
        p.read_back(&mut o);
        assert_eq!(text(&o), chosen, "{key}: nothing changed in the game");
        p.in_menu(key, None);
        p.read_back(&mut o);
        assert_eq!(text(&o), plain, "{key}: off in the menu is off in the launcher");
        p.start(&o);
        assert!(!p.menu().contains_key(*key), "{key}: and stays off");
        p.in_menu(key, Some(value));
        p.read_back(&mut o);
        assert_eq!(text(&o), chosen, "{key}: on in the menu is on in the launcher");
        o = Options::default();
        p.start(&o);
        assert!(!p.menu().contains_key(*key), "{key}: off in the launcher is off in the menu");
    }
}

#[test]
fn the_discord_status_is_turned_off_and_on_from_both_sides() {
    let p = Folder::new("discord");
    let mut o = Options::default();
    p.start(&o);
    assert_eq!(p.menu()["discord"], "1");
    p.in_menu("discord", None);
    p.read_back(&mut o);
    assert!(!o.discord);
    p.start(&o);
    assert!(!p.menu().contains_key("discord"));
    p.in_menu("discord", Some("1"));
    p.read_back(&mut o);
    assert!(o.discord);
    o.discord = false;
    p.start(&o);
    assert!(!p.menu().contains_key("discord"));
}

#[test]
fn choices_of_the_settings_file_go_both_ways_too() {
    let p = Folder::new("settings");
    let mut o = Options::default();
    p.start(&o);
    for (key, to) in [("resolution", "2560x1440"), ("upscaler", "fsr"), ("upscaler_mode", "ultra quality"), ("upscaler_sharpening", "1"), ("reflex", "off")] {
        p.in_settings(key, to);
    }
    p.read_back(&mut o);
    assert_eq!((o.resolution.as_str(), o.upscaler.as_str(), o.dlss.as_str(), o.sharpening, o.reflex.as_str()), ("1440", "fsr", "ultraquality", 1.0, "off"));
    write(&p.data, &o, Some(&Run { upscaler: "fsr", ..NVIDIA })).unwrap();
    assert_eq!(p.settings("upscaler_sharpening").as_deref(), Some("1"));
    let usual = Options::default();
    p.start(&usual);
    for (key, to) in [("resolution", "1920x1080"), ("upscaler", "dlss"), ("upscaler_mode", "console"), ("upscaler_sharpening", "0.3"), ("reflex", "boost")] {
        assert_eq!(p.settings(key).as_deref(), Some(to), "{key}");
    }
    p.in_settings("upscaler", "default");
    p.in_settings("upscaler_mode", "default");
    o = usual;
    o.upscaler = "xess".into();
    p.read_back(&mut o);
    assert_eq!((o.upscaler.as_str(), o.dlss.as_str()), ("auto", "performance"));
    for (theirs, ours) in QUALITIES {
        let mut q = Options { dlss: ours.into(), ..Default::default() };
        let row = SHARED.iter().find(|r| r.key == "upscaler_mode").unwrap();
        assert_eq!(row.put(&q, None).as_deref(), Some(theirs));
        assert!(row.take(&mut q, theirs) && q.dlss == ours);
    }
}

#[test]
fn the_frame_rate_limit_and_the_texture_detail_go_both_ways() {
    let p = Folder::new("limit");
    let mut o = Options::default();
    p.start(&o);
    for (cap, value) in [(20, "20"), (30, "30"), (40, "40"), (45, "45"), (60, "60"), (90, "90"), (120, "120"), (0, "no limit")] {
        o.fps_cap = cap;
        p.start(&o);
        assert_eq!(p.settings("frame_rate").as_deref(), Some(value));
        assert!(taken(&p.data, &o).is_none());
    }
    for (value, cap) in [("40", 40), ("144", 144), ("300", 300), ("no limit", 0), ("72", 72), ("1000", 0), ("30", 30), ("no limit", 0), ("default", 30)] {
        p.in_settings("frame_rate", value);
        p.read_back(&mut o);
        assert_eq!(o.fps_cap, cap, "{value}");
        p.start(&o);
        assert_eq!(p.settings("frame_rate").as_deref(), Some(value));
    }
    o.fps_cap = 0;
    p.start(&o);
    assert_eq!(p.settings("frame_rate").as_deref(), Some("no limit"));
    p.in_settings("frame_rate", "35");
    p.read_back(&mut o);
    assert_eq!(o.fps_cap, 35);
    p.start(&o);
    assert_eq!(p.settings("frame_rate").as_deref(), Some("35"));
    for (value, auto, level) in [("auto", true, 1), ("2 levels down", false, 2), ("auto", true, 2), ("full", false, 0), ("full up close", false, 1), ("1 level down", false, 1), ("default", false, 0)] {
        p.in_settings("texture_detail", value);
        p.read_back(&mut o);
        assert_eq!((o.texture_auto, o.texture_near, o.texture_detail), (auto, value == "full up close", level), "{value}");
        p.start(&o);
        assert_eq!(p.settings("texture_detail").as_deref(), Some(value));
    }
    o = Options::default();
    p.start(&o);
    assert_eq!((p.settings("frame_rate").as_deref(), p.settings("texture_detail").as_deref()), (Some("no limit"), Some("1 level down")));
}

#[test]
fn a_value_only_the_menu_offers_stays_until_the_launcher_changes_its_own() {
    let p = Folder::new("foreign");
    let mut o = Options::default();
    p.start(&o);
    p.in_settings("resolution", "1600x900");
    p.in_menu("glass", Some("new-kind"));
    let before = text(&o);
    p.read_back(&mut o);
    assert_eq!(text(&o), before);
    p.start(&o);
    assert_eq!((p.settings("resolution").as_deref(), p.menu().get("glass").map(String::as_str)), (Some("1600x900"), Some("new-kind")));
    o.resolution = "1440".into();
    o.graphics.extras.insert("clean-glass".into());
    p.start(&o);
    assert_eq!((p.settings("resolution").as_deref(), p.menu()["glass"].as_str()), (Some("2560x1440"), "clean"));
}

#[test]
fn an_upscaler_only_the_menu_has_stays_for_every_start() {
    let p = Folder::new("dittosr");
    let mut o = Options::default();
    p.start(&o);
    assert_eq!(p.settings("upscaler").as_deref(), Some("dlss"));
    p.in_settings("upscaler", "dittosr");
    for _ in 0..3 {
        p.read_back(&mut o);
        assert_eq!(o.upscaler, "auto");
        p.start(&o);
        assert_eq!(p.settings("upscaler").as_deref(), Some("dittosr"));
    }
    write(&p.data, &o, Some(&Run { upscaler: "fsr", ..NVIDIA })).unwrap();
    assert_eq!(p.settings("upscaler").as_deref(), Some("fsr"));
}

#[test]
fn every_size_of_the_menu_is_known_to_the_launcher() {
    for (theirs, ours) in RESOLUTIONS {
        let p = Folder::new(&format!("size-{ours}"));
        let mut o = Options { resolution: "auto".into(), ..Default::default() };
        p.start(&o);
        p.in_settings("resolution", "default");
        p.read_back(&mut o);
        p.in_settings("resolution", theirs);
        p.read_back(&mut o);
        assert_eq!(o.resolution, ours);
        assert_eq!(launch::resolution(&o.resolution), theirs);
        o.validate().unwrap();
        p.start(&o);
        assert_eq!(p.settings("resolution").as_deref(), Some(theirs));
    }
}

#[test]
fn a_settings_file_that_cannot_be_written_keeps_what_was_agreed_for_the_menu() {
    let p = Folder::new("half");
    let mut o = Options::default();
    p.start(&o);
    o.graphics.extras.insert("rain".into());
    o.reflex = "off".into();
    let blocked = p.file("settings.ini.part");
    std::fs::create_dir_all(&blocked).unwrap();
    assert!(write(&p.data, &o, Some(&NVIDIA)).is_err());
    assert_eq!((p.menu()["rain"].as_str(), p.settings("reflex").as_deref()), ("1", Some("boost")));
    let known = agreed(&p.data);
    assert_eq!((known["rain"].ours.as_str(), known["reflex"].ours.as_str()), ("1", "boost"));
    std::fs::remove_dir(&blocked).unwrap();
    p.in_menu("rain", None);
    p.read_back(&mut o);
    assert!(!o.graphics.extras.contains("rain") && o.reflex == "off");
    p.start(&o);
    assert_eq!(p.settings("reflex").as_deref(), Some("off"));
}

#[test]
fn a_start_without_the_files_keeps_off_what_they_still_have_on() {
    let p = Folder::new("sent");
    let mut o = Options::default();
    p.start(&o);
    let plain = for_this_run(&p.data, &o, &NVIDIA);
    assert_eq!(plain.variables, variables(&o, &NVIDIA));
    assert!(plain.args.is_empty());
    for (key, value) in [("rain", "1"), ("glass", "soft"), ("weather", "seasons"), ("hdr", "1"), ("stretch", "1"), ("perf_overlay", "mini"), ("depth_of_field", "0"), ("dlss_model", "K"), ("kept_textures", "256"), ("fast_textures", "1")] {
        p.in_menu(key, Some(value));
    }
    o.graphics.extras.insert("clean-glass".into());
    o.stream_budget_mb = Some(3000);
    let sent = for_this_run(&p.data, &o, &NVIDIA);
    let of = |key: &str| sent.variables.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
    let off = [("LEILA_RAIN", "0"), ("LEILA_WEATHER", "0"), ("LEILA_HDR", "0"), ("LEILA_STRETCH", "0"), ("LEILA_PERF_OVERLAY", "0"), ("LEILA_DOF", "1"), ("LEILA_DLSS_PRESET", "0"), ("LEILA_KEPT_MIPS_MB", "auto"), ("LEILA_TEX_JOB_LIMITS", "0"), ("LEILA_ALPHA_RESOLVE_GRID", "1")];
    for (key, value) in off {
        assert_eq!(of(key), [value], "{key}");
    }
    assert_eq!(sent.args, ["--stream-budget", "3000"]);
    let dlss = Run { kind: "dlss", times: Some(4), ..NVIDIA };
    let frames = |run: &Run| for_this_run(&p.data, &o, run).variables.into_iter().filter(|(k, _)| k == "LEILA_FRAME_GENERATOR").map(|(_, v)| v).collect::<Vec<_>>();
    assert_eq!((frames(&dlss), frames(&NVIDIA)), (vec!["dlss".to_string()], vec!["fsr".to_string()]));
    std::fs::remove_file(p.file("menu_style.ini")).unwrap();
    assert!(!for_this_run(&p.data, &Options::default(), &NVIDIA).variables.iter().any(|(k, _)| k == "LEILA_RAIN"));
}

#[test]
fn speed_parts_turned_off_together_stay_off_without_the_files() {
    let p = Folder::new("plain");
    let mut o = Options::default();
    p.start(&o);
    p.in_menu("light_shapes", Some("0"));
    let sent = |o: &Options| for_this_run(&p.data, o, &NVIDIA).variables.into_iter().find(|(k, _)| k == "LEILA_MESH_LEAN").map(|(_, v)| v);
    assert_eq!(sent(&o).as_deref(), Some("1"));
    for all in [crate::switches::PLAIN_SPEED, crate::switches::SAFE_PICTURE] {
        o.fixes = BTreeMap::from([(all.to_string(), true)]).into_iter().collect();
        assert_eq!(sent(&o), None, "{all}");
    }
}

#[test]
fn a_choice_not_read_back_yet_is_not_lost() {
    let p = Folder::new("late");
    let mut o = Options::default();
    p.start(&o);
    p.in_menu("rain", Some("1"));
    p.in_settings("reflex", "on");
    o.graphics.gamma = 20;
    write(&p.data, &o, None).unwrap();
    p.start(&o);
    assert_eq!(p.menu()["rain"], "1");
    p.read_back(&mut o);
    assert!(o.graphics.extras.contains("rain") && o.reflex == "on");
}

#[test]
fn an_update_keeps_the_launcher_choices_and_takes_the_menu_ones() {
    let p = Folder::new("update");
    std::fs::write(p.file("settings.ini"), "[picture]\nresolution = 3840x2160\nreflex = off\n").unwrap();
    std::fs::write(p.file("menu_style.ini"), "text = large\nperf_overlay = mini\nrain = 1\ndisplay_mode = windowed\nstretch = 1\nstream_budget = 3000\ndlss_model = J\n").unwrap();
    let mut o = Options { dlss_model: "K".into(), stream_budget_mb: Some(0), ..Default::default() };
    p.read_back(&mut o);
    assert_eq!((o.resolution.as_str(), o.reflex.as_str(), o.fullscreen, o.dlss_model.as_str()), ("1080", "boost", true, "K"));
    assert!(o.graphics.extras.contains("rain") && o.stretch && o.overlay == "mini");
    assert_eq!(o.stream_budget_mb, Some(3000));
    p.start(&o);
    let menu = p.menu();
    assert_eq!((menu["text"].as_str(), menu["display_mode"].as_str(), menu["dlss_model"].as_str()), ("large", "borderless", "K"));
    assert_eq!((p.settings("resolution").as_deref(), p.settings("reflex").as_deref()), (Some("1920x1080"), Some("boost")));
}

#[test]
fn deleted_files_are_written_again() {
    let p = Folder::new("deleted");
    let mut o = Options { overlay: "mini".into(), ..Default::default() };
    p.start(&o);
    for f in ["menu_style.ini", "settings.ini"] {
        std::fs::remove_file(p.file(f)).unwrap();
    }
    let before = text(&o);
    p.read_back(&mut o);
    assert_eq!(text(&o), before);
    p.start(&o);
    assert_eq!(p.menu()["perf_overlay"], "mini");
    assert_eq!(p.settings("resolution").as_deref(), Some("1920x1080"));
}

#[test]
fn a_card_without_a_choice_leaves_it_alone() {
    let p = Folder::new("card");
    write(&p.data, &Options::default(), Some(&Run { upscaler: "fsr", nvidia: false, ..NVIDIA })).unwrap();
    assert_eq!(p.settings("reflex"), None);
    assert_eq!(p.settings("upscaler").as_deref(), Some("fsr"));
}

fn frames(o: &Options) -> (&str, u32) {
    (o.frame_gen.as_str(), o.frame_gen_x)
}

#[test]
fn every_kind_and_count_picked_in_the_menu_stays_in_the_launcher() {
    let p = Folder::new("frames");
    let mut o = Options::default();
    p.start(&o);
    for (kind, count, times) in [("mvfg", "6x", 6), ("mvfg", "3x", 3), ("xess", "2x", 2), ("ditto", "2x", 2), ("dlss", "5x", 5), ("fsr", "2x", 2)] {
        p.in_settings("frame_generator", kind);
        p.in_settings("frame_generation", count);
        p.read_back(&mut o);
        assert_eq!(frames(&o), (kind, times));
        o.validate().unwrap();
        for _ in 0..2 {
            p.start(&o);
            assert_eq!((p.settings("frame_generator").as_deref(), p.settings("frame_generation").as_deref()), (Some(kind), Some(count)));
            assert!(taken(&p.data, &o).is_none());
        }
    }
    p.in_settings("frame_generation", "off");
    p.read_back(&mut o);
    assert_eq!(o.frame_gen, "off");
    p.start(&o);
    p.in_settings("frame_generator", "mvfg");
    p.in_settings("frame_generation", "4x");
    p.read_back(&mut o);
    assert_eq!(frames(&o), ("mvfg", 4));
    p.start(&o);
    p.in_settings("frame_generation", "default");
    p.read_back(&mut o);
    p.start(&o);
    assert_eq!((o.frame_gen.as_str(), p.settings("frame_generation").as_deref()), ("off", Some("default")));
    p.in_settings("frame_generation", "2x");
    p.read_back(&mut o);
    assert_eq!(frames(&o), ("mvfg", 2), "the kind that was there before");
}

#[test]
fn frames_chosen_in_the_launcher_are_written_for_the_menu() {
    let p = Folder::new("frames-launcher");
    let file = |o: &Options, run: Run| {
        write(&p.data, o, Some(&run)).unwrap();
        (p.settings("frame_generation").unwrap(), p.settings("frame_generator").unwrap(), p.menu().get("fg_backend").cloned())
    };
    let of = |kind: &str, times: u32| Options { frame_gen: kind.into(), frame_gen_x: times, ..Default::default() };
    let to = |count: &str, kind: &str, backend: Option<&str>| (count.to_string(), kind.to_string(), backend.map(str::to_owned));
    let dlss = |nvidia_timing| Run { kind: "dlss", times: Some(4), nvidia_timing, ..NVIDIA };
    assert_eq!(file(&of("dlss", 4), dlss(true)), to("4x", "default", Some("streamline")));
    assert_eq!(file(&of("dlss", 4), dlss(false)), to("4x", "default", Some("ngx")));
    assert_eq!(file(&of("dlss", 4), dlss(true)), to("4x", "default", Some("streamline")));
    assert_eq!(file(&of("xess", 2), Run { kind: "xess", ..NVIDIA }), to("2x", "xess", None));
    assert_eq!(file(&of("fsr", 4), NVIDIA), to("2x", "fsr", None));
    let blocked = of("xess", 2);
    assert_eq!(file(&blocked, Run { instead: Some("fsr"), ..NVIDIA }), to("2x", "fsr", None));
    assert!(taken(&p.data, &blocked).is_none());
    let waiting = of("dlss", 4);
    assert_eq!(file(&waiting, Run { instead: Some("fsr"), ..NVIDIA }), to("2x", "fsr", None));
    assert!(taken(&p.data, &waiting).is_none());
    assert_eq!(file(&waiting, dlss(true)), to("4x", "default", Some("streamline")));
    let off = Run { kind: "off", times: None, ..NVIDIA };
    assert_eq!(file(&of("off", 2), off).0, "off");
    let none = Options { upscaler: "off".into(), ..of("mvfg", 3) };
    assert_eq!(file(&none, Run { upscaler: "off", kind: "off", times: None, ..NVIDIA }), to("off", "mvfg", None));
    assert!(taken(&p.data, &none).is_none());
}

#[test]
fn an_old_choice_of_the_frame_timing_in_the_menu_does_not_stay_in_the_way() {
    let p = Folder::new("frame-timing");
    std::fs::write(p.file("menu_style.ini"), "fg_backend = streamline\n").unwrap();
    let mut o = Options { frame_gen: "xess".into(), ..Default::default() };
    let xess = || Run { kind: "xess", ..NVIDIA };
    p.read_back(&mut o);
    write(&p.data, &o, Some(&xess())).unwrap();
    assert!(!p.menu().contains_key("fg_backend"));
    o.frame_pacing = "leila".into();
    p.in_menu("fg_backend", Some("streamline"));
    p.read_back(&mut o);
    assert_eq!(o.frame_pacing, "streamline");
    write(&p.data, &o, Some(&xess())).unwrap();
    assert!(!p.menu().contains_key("fg_backend"));
}

#[test]
fn an_update_keeps_the_launchers_frames() {
    let p = Folder::new("frames-update");
    std::fs::write(p.file("settings.ini"), "[picture]\nframe_generation = 4x\nframe_generator = mvfg\n").unwrap();
    let mut o = Options::default();
    p.read_back(&mut o);
    assert_eq!(frames(&o), ("fsr", 2));
    p.start(&o);
    assert_eq!((p.settings("frame_generation").as_deref(), p.settings("frame_generator").as_deref()), (Some("2x"), Some("fsr")));
}

#[test]
fn an_update_keeps_the_frames_that_ran_before() {
    let p = Folder::new("frames-ran");
    let first = |kind: &str, pacing: &str| {
        let _ = std::fs::remove_file(p.file("menu_style.ini.leila"));
        std::fs::write(p.file("settings.ini"), format!("[picture]\nframe_generation = off\nframe_generator = {kind}\n")).unwrap();
        let mut o = Options { frame_gen: "dlss".into(), frame_gen_x: 4, frame_pacing: pacing.into(), ..Default::default() };
        p.read_back(&mut o);
        (o.frame_gen, o.frame_gen_x)
    };
    assert_eq!(first("mvfg", "leila"), ("mvfg".into(), 4));
    assert_eq!(first("dlss", "leila"), ("dlss".into(), 4));
    assert_eq!(first("default", "leila"), ("dlss".into(), 4));
    assert_eq!(first("mvfg", "streamline"), ("dlss".into(), 4));
}

#[test]
fn frames_are_sent_when_the_files_cannot_be_written() {
    let sent = |o: &Options, run: &Run| variables(o, run).into_iter().collect::<BTreeMap<_, _>>();
    let o = Options::default();
    let e = sent(&o, &Run { kind: "mvfg", times: Some(3), ..NVIDIA });
    assert_eq!((e["LEILA_FRAME_GENERATOR"].as_str(), e["LEILA_FRAME_GENERATION"].as_str(), e.get("LEILA_FG_BACKEND")), ("mvfg", "3", None));
    let e = sent(&o, &Run { kind: "dlss", times: Some(4), nvidia_timing: true, ..NVIDIA });
    assert_eq!((e.get("LEILA_FRAME_GENERATOR"), e["LEILA_FRAME_GENERATION"].as_str(), e["LEILA_FG_BACKEND"].as_str()), (None, "4", "streamline"));
    assert_eq!(sent(&o, &Run { kind: "off", times: None, ..NVIDIA })["LEILA_FRAME_GENERATION"], "0");
}
