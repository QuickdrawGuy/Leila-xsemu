use super::*;
use crate::hardware::{card_name, facts_of};
use crate::system::{Gpu, Specs};
use std::collections::BTreeMap;

const HD: (u32, u32) = (1920, 1080);
const QHD: (u32, u32) = (2560, 1440);
const UHD: (u32, u32) = (3840, 2160);
const I5: (&str, usize, usize) = ("Intel(R) Core(TM) i5-14400F", 10, 16);
const FAST: (&str, usize, usize) = ("AMD Ryzen 7 9800X3D 8-Core Processor", 8, 16);
const FOUR: (&str, usize, usize) = ("Intel(R) Core(TM) i3-10100F", 4, 8);

fn pc(card: &str, vram_gb: u64, ram_gb: u64, cpu: (&str, usize, usize)) -> Specs {
    let vendor = if card.contains("GeForce") { "NVIDIA" } else if card.contains("Radeon") { "AMD" } else if card.contains("Intel") { "Intel" } else { "Other" };
    Specs {
        cpu: cpu.0.into(),
        cores: cpu.1,
        threads: cpu.2,
        avx2: true,
        avx512: false,
        avx2_half: false,
        ram_mb: ram_gb * 1024 - 200,
        gpu: Some(Gpu { name: card.into(), vram_mb: vram_gb * 1024 - 40, vendor: vendor.into(), device_id: 0, shared_mb: 0, integrated: false }),
        os: "Windows 11".into(),
        os_build: 26200,
        hybrid: false,
        on_battery: false,
        battery_saver: false,
        page_file: None,
        platform: Default::default(),
    }
}

fn owner() -> Specs {
    pc("NVIDIA GeForce RTX 2060 SUPER", 8, 16, I5)
}

fn handheld() -> Specs {
    let mut s = pc("AMD Radeon(TM) Graphics", 4, 16, ("AMD Ryzen Z1 Extreme", 8, 16));
    s.gpu.as_mut().unwrap().integrated = true;
    s
}

fn at(s: &Specs, screen: (u32, u32)) -> Facts {
    Facts { screen, ..facts_of(s) }
}

fn cfg() -> Config {
    Config { install_dir: std::env::temp_dir().join("leila-best-none"), ..Default::default() }
}

fn made(f: &Facts, wish: Wish) -> (&'static Preset, Options) {
    let mut o = Options::default();
    let p = fit(f, wish, &mut o, &mut Saved::default());
    o.validate().unwrap();
    (p, o)
}

fn drawn(f: &Facts, o: &Options) -> f32 {
    let share: f32 = launch::render_scale(&o.dlss).parse().unwrap();
    pixels(size(&o.resolution, f.screen)) as f32 * share * share
}

fn table() -> Vec<(Specs, &'static [(u32, u32)])> {
    let all: &[(u32, u32)] = &[HD, QHD, UHD];
    let hd: &[(u32, u32)] = &[HD];
    vec![
        (owner(), all),
        (pc("NVIDIA GeForce GTX 1650", 4, 16, I5), hd),
        (pc("NVIDIA GeForce GTX 1660", 6, 16, I5), hd),
        (pc("NVIDIA GeForce RTX 3050", 6, 16, I5), hd),
        (pc("NVIDIA GeForce RTX 3050", 8, 16, I5), hd),
        (pc("NVIDIA GeForce RTX 3060", 12, 16, I5), all),
        (pc("NVIDIA GeForce RTX 3070", 8, 16, I5), all),
        (pc("NVIDIA GeForce RTX 3080", 10, 32, FAST), all),
        (pc("NVIDIA GeForce RTX 4060", 8, 16, I5), &[HD, QHD]),
        (pc("NVIDIA GeForce RTX 4060 Laptop GPU", 8, 16, I5), &[HD, QHD]),
        (pc("NVIDIA GeForce RTX 4070", 12, 32, FAST), all),
        (pc("NVIDIA GeForce RTX 4080", 16, 32, FAST), all),
        (pc("NVIDIA GeForce RTX 4090", 24, 64, FAST), all),
        (pc("NVIDIA GeForce RTX 5090", 32, 64, FAST), all),
        (pc("AMD Radeon RX 580", 8, 16, I5), hd),
        (pc("AMD Radeon RX 5700", 8, 16, I5), hd),
        (pc("AMD Radeon RX 6600", 8, 16, I5), &[HD, QHD]),
        (pc("AMD Radeon RX 7800 XT", 16, 32, FAST), all),
        (pc("AMD Radeon RX 9070", 16, 32, FAST), all),
        (pc("Intel(R) Arc(TM) A750 Graphics", 8, 16, I5), &[HD, QHD]),
        (pc("Intel(R) Arc(TM) B580 Graphics", 12, 16, I5), &[HD, QHD]),
        (handheld(), hd),
        (pc("NVIDIA GeForce RTX 3060", 12, 8, I5), hd),
        (pc("NVIDIA GeForce RTX 4070", 12, 16, FOUR), &[HD, QHD]),
        (pc("Some New Card", 24, 32, FAST), &[HD, UHD]),
    ]
}

#[test]
fn the_base_pc_gets_the_settings_the_base_was_taken_from() {
    let f = at(&owner(), HD);
    let (p, o) = made(&f, Wish::Balanced);
    assert_eq!(p.id, "console");
    assert_eq!((launch::render_scale(&o.dlss), o.texture_detail, o.frame_gen.as_str(), o.frame_gen_x, o.upscaler.as_str()), ("0.72", 1, "fsr", 2, "auto"));
    assert_eq!((o.console.as_str(), launch::resolution(&o.resolution), o.sharpening, o.reflex.as_str(), o.fps_cap), ("series-s", "1920x1080", 0.3, "boost", 0));
    let wanted: BTreeMap<&str, &str> = include_str!("../../testdata/base-settings.txt").lines().filter_map(|l| l.split_once(" = ")).collect();
    let sent: BTreeMap<&str, String> = crate::game_settings::engine_values(&o).into_iter().map(|(_, k, v)| (k, v)).collect();
    assert!(wanted.len() > 40);
    for (key, value) in &wanted {
        assert_eq!(sent.get(key).map(String::as_str), Some(*value), "{key}");
    }
    for (key, value) in &sent {
        assert!(wanted.contains_key(key) || value == "default", "{key}");
    }
}

#[test]
fn every_pc_stays_inside_its_memory_and_gives_the_same_answer_twice() {
    for (s, screens) in table() {
        for &screen in screens {
            let f = at(&s, screen);
            for wish in LADDER {
                let (p, o) = made(&f, wish);
                let name = &s.gpu.as_ref().unwrap().name;
                assert_eq!(presets::too_small(p, &f), None, "{name} {wish:?}");
                assert_ne!(p.id, "maximum");
                if !f.shared_memory {
                    assert!(presets::needed_gb(&o) <= f.video_memory_gb.unwrap(), "{name} {wish:?}");
                }
                assert!(o.console != "series-x" || f.memory_gb >= 32);
                assert!(o.texture_detail > 0 || f.video_memory_gb.unwrap() >= 10 && f.memory_gb >= 16);
                assert_eq!(serde_json::to_value(&o).unwrap(), serde_json::to_value(made(&f, wish).1).unwrap());
                let mut held = cfg();
                take(&mut held, &f, wish, Options::default()).unwrap();
                let plan = plans(&held, &f, "").into_iter().find(|p| p.wish == wish).unwrap();
                assert!(plan.on, "{name} {wish:?}");
            }
        }
    }
}

#[test]
fn wishes_go_up_in_picture() {
    for (s, screens) in table() {
        for &screen in screens {
            let f = at(&s, screen);
            let all = LADDER.map(|w| made(&f, w).1);
            for (a, b) in all.iter().zip(&all[1..]) {
                assert!(drawn(&f, a) <= drawn(&f, b), "{:?} {screen:?}", s.gpu);
                assert!(a.texture_detail >= b.texture_detail);
            }
            assert!(LADDER.windows(2).all(|w| detail(&f, w[0]) <= detail(&f, w[1])));
        }
    }
}

#[test]
fn a_stronger_card_never_gets_less() {
    let nvidia = ["GTX 1660", "RTX 3050", "RTX 2060", "RTX 3060", "RTX 3070", "RTX 4060 Ti", "RTX 3080", "RTX 4070", "RTX 4070 Ti SUPER", "RTX 4080", "RTX 5080", "RTX 4090", "RTX 5090"].map(|n| format!("NVIDIA GeForce {n}"));
    let laptop = ["RTX 3050", "RTX 3060", "RTX 4060", "RTX 4070", "RTX 4080", "RTX 4090", "RTX 5090"].map(|n| format!("NVIDIA GeForce {n} Laptop GPU"));
    let radeon = ["RX 580", "RX 5700", "RX 6600", "RX 7600", "RX 6700 XT", "RX 6800", "RX 6800 XT", "RX 7800 XT", "RX 9070", "RX 7900 XT", "RX 9070 XT"].map(|n| format!("AMD Radeon {n}"));
    let arc = ["A380", "A750", "A770", "B580"].map(|n| format!("Intel(R) Arc(TM) {n} Graphics"));
    for list in [&nvidia[..], &laptop, &radeon, &arc] {
        for vram in [8, 12, 16, 24] {
            for ram in [16, 32] {
                for cpu in [I5, FOUR] {
                    for screen in [HD, QHD, UHD, (3440, 1440), (5120, 1440)] {
                        for wish in [Wish::Smoother, Wish::Balanced, Wish::BestPicture] {
                            for first in ["1080", "auto"] {
                                let mut before = (0, 0.0, 9);
                                for name in list {
                                    let f = at(&pc(name, vram, ram, cpu), screen);
                                    let mut o = Options { resolution: first.into(), ..Default::default() };
                                    fit(&f, wish, &mut o, &mut Saved::default());
                                    let now = (detail(&f, wish), drawn(&f, &o), o.texture_detail);
                                    assert!(now.0 >= before.0 && now.1 >= before.1 && now.2 <= before.2, "{name} {vram} {ram} {screen:?} {wish:?}: {now:?} {before:?}");
                                    before = now;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn cards_fall_into_their_class() {
    for (name, vram, wanted) in [
        ("NVIDIA GeForce GTX 1080 Ti", 11, 1), ("NVIDIA GeForce RTX 2050", 4, 1), ("NVIDIA GeForce RTX 3060 Ti", 8, 3), ("NVIDIA GeForce RTX 2070 SUPER", 8, 2),
        ("NVIDIA GeForce RTX 4070 SUPER", 12, 4), ("NVIDIA GeForce RTX 4070 Ti", 12, 4), ("NVIDIA GeForce RTX 4070 Ti SUPER", 16, 5), ("NVIDIA GeForce RTX 5070", 12, 4), ("NVIDIA GeForce RTX 5070 Ti", 16, 5),
        ("NVIDIA GeForce RTX 4050 Laptop GPU", 6, 1), ("NVIDIA GeForce RTX 4060 Laptop GPU", 8, 2), ("NVIDIA GeForce RTX 4090 Laptop GPU", 16, 5),
        ("NVIDIA GeForce RTX 6090", 32, 0), ("NVIDIA RTX A4000", 16, 0), ("Quadro RTX 5000", 16, 0),
        ("AMD Radeon RX 5700 XT", 8, 1), ("AMD Radeon RX 6700", 10, 2), ("AMD Radeon RX 6700 XT", 12, 3), ("AMD Radeon RX 6800M", 12, 2), ("AMD Radeon RX 7600M XT", 8, 1),
        ("AMD Radeon RX 7900 GRE", 16, 4), ("AMD Radeon RX 7900 XTX", 24, 5), ("AMD Radeon RX 9060 XT", 16, 3), ("AMD Radeon RX 9070 XT", 16, 5),
        ("Intel(R) Arc(TM) A770M Graphics", 16, 1), ("Intel(R) Arc(TM) B570 Graphics", 10, 2),
    ] {
        assert_eq!(at(&pc(name, vram, 16, I5), HD).power, wanted, "{name}");
    }
    assert_eq!(class(&at(&pc("NVIDIA GeForce RTX 6090", 32, 64, FAST), UHD)), 2);
}

#[test]
fn upscaler_and_frames_follow_the_card() {
    let got = |s: &Specs, wish| {
        let mut o = Options { frame_gen: "off".into(), ..Default::default() };
        fit(&at(s, HD), wish, &mut o, &mut Saved::default());
        (o.upscaler, o.frame_gen, o.frame_gen_x)
    };
    for (s, up, frames) in [
        (owner(), "auto", "fsr"),
        (pc("NVIDIA GeForce RTX 4070", 12, 32, FAST), "auto", "dlss"),
        (pc("NVIDIA GeForce RTX 5090", 32, 64, FAST), "auto", "dlss"),
        (pc("AMD Radeon RX 7800 XT", 16, 32, FAST), "auto", "fsr"),
        (pc("Intel(R) Arc(TM) B580 Graphics", 12, 16, I5), "xess", "fsr"),
        (pc("NVIDIA GeForce GTX 1660", 6, 16, I5), "auto", "off"),
    ] {
        for wish in [Wish::Smoother, Wish::Balanced] {
            assert_eq!(got(&s, wish), (up.into(), frames.into(), 2));
        }
    }
    for kind in ["off", "xess", "mvfg", "dlss"] {
        let mut o = Options { frame_gen: kind.into(), frame_gen_x: 3, ..Default::default() };
        fit(&at(&pc("NVIDIA GeForce RTX 4070", 12, 32, FAST), HD), Wish::BestPicture, &mut o, &mut Saved::default());
        assert_eq!((o.frame_gen.as_str(), o.frame_gen_x), (kind, 3));
    }
}

#[test]
fn a_bigger_screen_is_used_only_by_cards_that_carry_it() {
    let shown = |card: &str, vram, now: &str, screen| {
        let mut o = Options { resolution: now.into(), ..Default::default() };
        let f = at(&pc(card, vram, 32, FAST), screen);
        fit(&f, Wish::Balanced, &mut o, &mut Saved::default());
        (size(&o.resolution, screen), o.dlss)
    };
    assert_eq!(shown("NVIDIA GeForce RTX 2060 SUPER", 8, "1080", UHD), (HD, "console".into()));
    assert_eq!(shown("NVIDIA GeForce RTX 2060 SUPER", 8, "1440", QHD), (QHD, "performance".into()));
    assert_eq!(shown("NVIDIA GeForce RTX 2060 SUPER", 8, "4k", UHD), (UHD, "ultraperformance".into()));
    for card in ["RTX 3070", "RTX 3060 Ti", "RTX 4060", "RTX 4060 Ti"] {
        for screen in [QHD, UHD] {
            assert_eq!(shown(&format!("NVIDIA GeForce {card}"), 8, "1080", screen).0, HD, "{card}");
        }
        assert_eq!(shown(&format!("NVIDIA GeForce {card}"), 8, "1440", QHD).0, QHD, "{card}");
    }
    assert_eq!(shown("NVIDIA GeForce RTX 3080", 10, "1080", QHD).0, QHD);
    assert_eq!(shown("NVIDIA GeForce RTX 4090", 12, "1080", UHD).0, QHD);
    assert_eq!(shown("NVIDIA GeForce RTX 4070", 12, "1080", UHD), (QHD, "quality".into()));
    assert_eq!(shown("NVIDIA GeForce RTX 4080", 16, "1080", QHD), (QHD, "ultraquality".into()));
    assert_eq!(shown("NVIDIA GeForce RTX 4080", 16, "1080", UHD), (UHD, "performance".into()));
    assert_eq!(shown("NVIDIA GeForce RTX 4080", 16, "1080", (3440, 1440)).0, (3440, 1440));
    for (card, vram, screen, wanted) in [
        ("NVIDIA GeForce RTX 3070", 8, QHD, HD), ("NVIDIA GeForce RTX 3070", 8, UHD, HD), ("NVIDIA GeForce RTX 3080", 10, QHD, QHD), ("NVIDIA GeForce RTX 3080", 10, UHD, QHD),
        ("NVIDIA GeForce RTX 4090", 12, UHD, QHD), ("NVIDIA GeForce RTX 4090", 15, UHD, QHD), ("NVIDIA GeForce RTX 4090", 16, UHD, UHD), ("NVIDIA GeForce RTX 4060", 8, QHD, HD),
    ] {
        assert_eq!(shown(card, vram, "1080", screen).0, wanted, "{card} {vram} {screen:?}");
    }
    assert_eq!(shown("NVIDIA GeForce RTX 4080", 16, "4k", HD).0, UHD);
}

#[test]
fn only_speed_and_picture_change_and_undo_brings_all_back() {
    let mut mine = Options { invert_mouse: true, mouse_sensitivity: 2.0, prompts: "playstation".into(), haptics: "0".into(), overlay: "mini".into(), discord: false, skip_intro: true, hdr: true, frame_gen: "off".into(), fps_cap: 60, reflex: "on".into(), texture_detail: 2, upscaler: "off".into(), ..Default::default() };
    mine.graphics.gamma = 20;
    mine.graphics.extras.insert("rain".into());
    mine.fixes.insert("LEILA_DOF".into(), true);
    let text = |c: &Config| serde_json::to_value((&c.options, &c.presets.chosen, &c.presets.kept_frame_gen, c.presets.kept_fps_cap)).unwrap();
    for (s, screens) in table() {
        for &screen in screens {
            for first in ["", "low-memory", "slow-processor"] {
                for wish in LADDER {
                    let mut c = cfg();
                    c.options = mine.clone();
                    if let Some(p) = presets::find(first) {
                        presets::apply(p, &mut c.options, &mut c.presets);
                    }
                    let before = text(&c);
                    let sent = c.options.clone();
                    take(&mut c, &at(&s, screen), wish, sent).unwrap();
                    let o = &c.options;
                    assert_eq!((o.invert_mouse, o.mouse_sensitivity, o.prompts.as_str(), o.haptics.as_str(), o.overlay.as_str(), o.discord, o.skip_intro, o.hdr), (true, 2.0, "playstation", "0", "mini", false, true, true));
                    assert_eq!((o.graphics.gamma, o.reflex.as_str(), o.graphics.extras.contains("rain"), o.fixes.contains_key("LEILA_DOF")), (20, "on", true, true));
                    assert_eq!(o.fps_cap, if c.presets.chosen == "slow-processor" { 30 } else { 60 });
                    presets::go_back(&mut c).unwrap();
                    assert_eq!(text(&c), before);
                }
            }
        }
    }
}

fn newcomer(f: &Facts) -> Config {
    let mut c = cfg();
    crate::start_fresh(&mut c, f);
    c
}

#[test]
fn a_new_player_gets_the_plan_of_the_answer_and_balanced_without_one() {
    for (s, screens) in table() {
        for &screen in screens {
            let f = at(&s, screen);
            for wish in [None, Some(Wish::Smoother), Some(Wish::Balanced), Some(Wish::BestPicture)] {
                let mut c = newcomer(&f);
                assert!(c.ask_wish && !c.show_picker);
                let before = c.options.clone();
                first_answer(&mut c, &f, wish, &["LEILA_PACK_COPIES"]).unwrap();
                assert!(!c.ask_wish);
                assert_eq!(c.options.fixes.get("LEILA_PACK_COPIES"), Some(&true));
                let wanted = wish.unwrap_or(Wish::Balanced);
                assert!(plans(&c, &f, "").iter().any(|p| p.wish == wanted && p.on), "{:?} {wish:?}", s.gpu);
                if wanted == Wish::Balanced {
                    assert!(c.presets.undo.is_none());
                } else {
                    presets::go_back(&mut c).unwrap();
                    c.options.fixes.clear();
                    assert_eq!(serde_json::to_value(&c.options).unwrap(), serde_json::to_value(&before).unwrap());
                }
            }
        }
    }
}

#[test]
fn too_slow_goes_two_steps_down_and_could_look_better_one_up() {
    let f = at(&owner(), HD);
    let start = |wish| {
        let mut c = cfg();
        take(&mut c, &f, wish, Options::default()).unwrap();
        c
    };
    let on = |c: &Config| plans(c, &f, "").into_iter().find(|p| p.on).map(|p| p.wish);
    for (from, felt, to) in [
        (Wish::Balanced, Felt::Slow, Wish::Lighter), (Wish::BestPicture, Felt::Slow, Wish::Smoother), (Wish::Smoother, Felt::Slow, Wish::Lightest), (Wish::Lighter, Felt::Slow, Wish::Lightest),
        (Wish::Balanced, Felt::Nicer, Wish::BestPicture), (Wish::Lighter, Felt::Nicer, Wish::Smoother),
    ] {
        let mut c = start(from);
        let before = serde_json::to_value(&c.options).unwrap();
        let (wish, line) = rate(&mut c, &f, felt).unwrap().unwrap();
        println!("{from:?} {felt:?} {wish:?}: {line}");
        assert_eq!((wish, on(&c)), (to, Some(to)));
        assert!(line.ends_with('.'));
        presets::go_back(&mut c).unwrap();
        assert_eq!(serde_json::to_value(&c.options).unwrap(), before);
    }
    for (from, felt) in [(Wish::Lightest, Felt::Slow), (Wish::BestPicture, Felt::Nicer), (Wish::Balanced, Felt::Good)] {
        let mut c = start(from);
        assert_eq!(rate(&mut c, &f, felt).unwrap(), None);
        assert_eq!(on(&c), Some(from));
        assert_eq!(c.run_asked, if felt == Felt::Good { QUESTIONS } else { 0 });
    }
    let mut own = start(Wish::Balanced);
    own.options.sharpening = 0.9;
    assert_eq!(rate(&mut own, &f, Felt::Slow).unwrap(), None);
}

#[test]
fn too_slow_always_makes_the_picture_or_the_world_lighter() {
    for (s, screens) in table() {
        for &screen in screens {
            let f = at(&s, screen);
            for wish in LADDER {
                let mut c = cfg();
                take(&mut c, &f, wish, Options::default()).unwrap();
                let before = c.options.clone();
                if let Some((_, line)) = rate(&mut c, &f, Felt::Slow).unwrap() {
                    assert!(drawn(&f, &c.options) <= drawn(&f, &before) && c.options.texture_detail >= before.texture_detail);
                    assert!(!line.is_empty() && !line.contains("Sharper") && !line.contains("Finer") && !line.contains("Busier"), "{:?} {wish:?} {line}", s.gpu);
                }
            }
        }
    }
}

#[test]
fn an_updating_player_is_not_asked_and_keeps_everything() {
    let old: Config = serde_json::from_str(r#"{"options":{"dlss":"quality","fpsCap":60},"settingsVersion":24}"#).unwrap();
    assert!(!old.ask_wish);
    let mut c = old.clone();
    for wish in [None, Some(Wish::Smoother), Some(Wish::BestPicture)] {
        first_answer(&mut c, &at(&owner(), HD), wish, &["LEILA_PACK_COPIES"]).unwrap();
        assert_eq!(serde_json::to_value(&c).unwrap(), serde_json::to_value(&old).unwrap());
    }
}

#[test]
fn cards_that_will_not_start_say_so() {
    for (card, vram, missing) in [("AMD Radeon RX 580", 8, true), ("AMD Radeon RX 5700", 8, true), ("AMD Radeon RX 6600", 8, false), ("NVIDIA GeForce GTX 1650", 4, false)] {
        let s = pc(card, vram, 16, I5);
        for plan in plans(&cfg(), &at(&s, HD), &card_name(&s)) {
            assert_eq!(plan.reason.contains("will probably not start"), missing, "{}", plan.reason);
        }
    }
}

#[test]
fn the_reasons_are_plain() {
    let mut out = String::new();
    for (s, screens) in table() {
        for &screen in screens {
            for plan in plans(&cfg(), &at(&s, screen), &card_name(&s)) {
                let low = plan.reason.to_lowercase();
                assert!(plan.reason.ends_with('.') && ["fps", "frames per second", "measured", "\u{2014}"].iter().all(|w| !low.contains(w)), "{}", plan.reason);
                let o = &plan.options;
                let names = ["Full", "1 lower", "2 lower"];
                out.push_str(&format!(
                    "| {} {} GB, {} GB{} | {}x{} | {:?} | {}{} | {} | {} | {} | {} | {} |\n",
                    card_name(&s), s.gpu.as_ref().unwrap().vram_mb / 1024 + 1, s.ram_mb / 1024 + 1, if s.cores == 4 { ", 4 cores" } else { "" },
                    screen.0, screen.1, plan.wish, plan.name, if o.graphics.levels.contains_key("fur_display_quality") { " +" } else { "" },
                    launch::resolution(&o.resolution), launch::render_scale(&o.dlss), names[o.texture_detail as usize],
                    if o.upscaler == "auto" { if s.gpu.as_ref().unwrap().name.contains("RTX") { "DLSS" } else { "FSR" } } else { "XeSS" },
                    if plan.wish == Wish::BestPicture && o.frame_gen != "off" { "kept" } else { &o.frame_gen },
                ));
                out.push_str(&format!("> {}\n", plan.reason));
            }
        }
    }
    println!("{out}");
    let base = plans(&cfg(), &at(&owner(), HD), &card_name(&owner()));
    assert!(base[1].reason.starts_with("RTX 2060 SUPER at 1920x1080. "));
}

#[test]
fn frames_the_player_picked_stay_and_impossible_ones_do_not() {
    let after = |card: &str, kind: &str, times, wish| {
        let mut o = Options { frame_gen: kind.into(), frame_gen_x: times, ..Default::default() };
        fit(&at(&pc(card, 12, 32, FAST), HD), wish, &mut o, &mut Saved::default());
        (o.frame_gen, o.frame_gen_x)
    };
    for wish in LADDER {
        for (kind, times) in [("mvfg", 4), ("xess", 2), ("fsr", 4), ("dlss", 3)] {
            assert_eq!(after("NVIDIA GeForce RTX 4070", kind, times, wish), (kind.into(), times));
        }
        assert_eq!(after("AMD Radeon RX 7800 XT", "dlss", 3, wish), ("fsr".into(), 2));
        assert_eq!(after("NVIDIA GeForce RTX 3060", "dlss", 2, wish), ("dlss".into(), 2));
    }
    assert_eq!(after("AMD Radeon RX 7800 XT", "off", 2, Wish::Balanced), ("fsr".into(), 2));
    assert_eq!(after("AMD Radeon RX 7800 XT", "off", 2, Wish::BestPicture), ("off".into(), 2));
}

#[test]
fn a_plan_names_what_it_changes_and_when_the_card_will_not_do() {
    let mut mine = cfg();
    mine.options = Options { frame_gen: "off".into(), upscaler: "off".into(), ..Default::default() };
    mine.options.graphics.extras.insert("sharp-angles".into());
    let f = at(&pc("NVIDIA GeForce RTX 4070", 12, 32, FAST), QHD);
    let told = plans(&mine, &f, "RTX 4070");
    for text in ["Changes the resolution to 2560x1440.", "Changes the upscaler to Auto.", "Turns on DLSS frame generation.", "Picture settings you changed yourself are replaced."] {
        assert!(told[3].reason.contains(text), "{}", told[3].reason);
    }
    assert!(!told[4].reason.contains("Turns on"));
    let sent = mine.options.clone();
    take(&mut mine, &f, Wish::Balanced, sent).unwrap();
    let after = plans(&mine, &f, "RTX 4070");
    assert!(after[3].on && !after[3].reason.contains("Changes") && !after[3].reason.contains("Turns"));
    assert!(!after[2].reason.contains("yourself"));
    for card in ["AMD Radeon RX 580", "AMD Radeon RX 5700"] {
        let f = at(&pc(card, 8, 16, I5), HD);
        if f.no_start {
            assert!(plans(&cfg(), &f, card)[3].reason.contains("will probably not start"));
        }
    }
    assert!(at(&pc("AMD Radeon RX 5700", 8, 16, I5), HD).no_start);
    assert!(!at(&pc("AMD Radeon RX 6600", 8, 16, I5), HD).no_start);
}
