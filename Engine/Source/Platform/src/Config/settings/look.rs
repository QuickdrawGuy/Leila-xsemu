use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use leila_game::settings::{Page, When};

use crate::modules::gameinput::mouse;

use super::State;
use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, UP};

#[derive(Default)]
pub(super) struct Place {
    tab: usize,
    row: Vec<usize>,
    ask_reset: bool,
    pub(super) choosing: Option<usize>,
    pub(super) pad: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    Opt(usize),
    Style,
    Console,
    See,
    Text,
    Heap,
    Start(usize),
    Export,
    Import,
    Copy,
    Restart,
    Quit,
    KeyboardDriving,
    Bind(usize),
    KeysProfile,
    KeysReset,
}

const KEY_SECTIONS: &[(&str, &[&str])] = &[
    (
        "look.section.keys_foot",
        &[
            "move_up", "move_down", "move_left", "move_right", "walk", "crouch", "sprint", "jump", "reload", "cover",
            "enter_vehicle", "interact", "weapon_wheel", "shoot_key", "aim_key", "look_behind", "focus", "right_stick_mouse",
        ],
    ),
    ("look.section.keys_menus", &["menu", "view", "dpad_up", "dpad_down", "dpad_left", "dpad_right"]),
    ("look.section.vehicle", &["handbrake", "horn", "radio_wheel", "headlights"]),
    (
        "look.section.keys_flight",
        &[
            "flight_throttle_up", "flight_throttle_down", "flight_yaw_left", "flight_yaw_right", "flight_pitch_down",
            "flight_pitch_up", "flight_roll_left", "flight_roll_right", "flight_fire", "flight_gear",
        ],
    ),
    ("look.section.keys_puzzle", &["left_stick_drag", "right_stick_drag"]),
];

fn keys_tab() -> Tab {
    let find = |key: &str| mouse::CONTROLS.iter().position(|m| m.key == key);
    let mut sections = vec![Section { title: "look.section.keys_layout", items: vec![Item::KeysProfile, Item::KeysReset] }];
    let mut named = vec![false; mouse::CONTROLS.len()];
    for (title, keys) in KEY_SECTIONS {
        let items: Vec<Item> = keys
            .iter()
            .filter_map(|k| find(k))
            .inspect(|&i| named[i] = true)
            .map(Item::Bind)
            .collect();
        sections.push(Section { title, items });
    }
    let other: Vec<Item> = (0..mouse::CONTROLS.len()).filter(|&i| !named[i]).map(Item::Bind).collect();
    sections.push(Section { title: "look.section.other", items: other });
    Tab { name: "look.tab.keys", sections }
}

fn key_names(text: &str) -> Vec<String> {
    if text.starts_with('(') {
        return Vec::new();
    }
    text.split(',').map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()).collect()
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
}

const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    (
        "look.tab.display",
        &[
            ("", &["+panel_shown", "+panel_view"]),
            ("look.section.output", &["*console", "+display_mode", "resolution", "frame_rate", "sync_interval", "+menu_rate"]),
            ("look.section.image", &["gamma", "exposure", "turn_fix", "no_letterbox"]),
            (
                "look.section.looks",
                &["+clean_picture", "+yellow", "+dark_corners", "+dark_edges", "+heat_haze", "+screen_overlay", "+flares", "+aim_dark"],
            ),
            ("look.section.sound", &["+volume", "+mute_background", "+sound_device", "+room_echo"]),
            ("look.section.language", &["language", "game_language"]),
            ("look.section.output", &["+stretch", "+single_bars", "+small_text", "+hdr", "+hdr_brightness", "+menu_edges"]),
            ("look.section.game", &["+skip_intro", "+photo_pictures", "+discord", "+long_loads"]),
            ("look.section.menu", &["+mod_menu", "+shader_bar", "*see", "*text", "*export", "*import", "*restart", "*quit"]),
        ],
    ),
    (
        "look.tab.controls",
        &[
            ("look.section.mouse", &["+sensitivity", "+ads_sensitivity", "+invert_y", "+wheel_invert"]),
            ("look.section.camera", &["first_person", "+vehicle_auto_center"]),
            ("look.section.vehicle", &["*keyboard_driving"]),
            ("look.section.pad", &[
                "+keyboard_mouse", "+controls", "+prompts", "+ds_triggers", "+ds_trigger_strength", "+ds_lightbar", "+ds_haptics", "+haptics_gain",
                "+touchpad", "+ds_speaker", "+ds_speaker_volume", "+ds_speaker_radio", "+pad_lights",
            ]),
        ],
    ),
    (
        "look.tab.hud",
        &[
            ("look.section.indicators", &["+advisor"]),
            (
                "look.section.panels",
                &["+perf_overlay", "+panel_corner", "+panel_scale", "+panel_opacity", "+panel_color"],
            ),
            ("look.section.panel_small", &["+panel_small_detail"]),
        ],
    ),
    (
        "look.tab.memory",
        &[("look.section.memory", &["+stream_budget", "+card_budget", "+kept_textures", "+memory_back", "+memory_ease", "+card_pack", "+pc_memory", "+reset_clean", "+whole_world", "+light_shapes", "+straight_to_card", "+graphics_card", "*heap", "nvapi_cvv"]), ("look.section.processor", &["+processor", "+cores_fit", "+effect_wait"]),
            ("look.section.experiments", &["+card_uploads", "+upload_order", "+save_beside", "+storage_held", "+lists_ahead", "+late_unmap", "+volume_alias", "+card_tables", "+async_compute", "+native_draws"]),
            ("look.section.compare", &["+compare", "*copy"])],
    ),
    (
        "look.tab.upscaling",
        &[
            ("look.section.upscaler", &["upscaler", "scaling_mode", "upscaler_mode", "upscaler_sharpening", "smooth_reflections", "fsr_ray_regeneration", "dlss_nr", "dlss_nr_intensity", "dlss_nr_structure", "dlss_nr_tone", "dlss_nr_skin", "dlss_nr_model", "dlss_nr_automask"]),
            ("look.section.rt", &[
                "rt_quality", "ray_reconstruction", "raw_reflections", "rr_preset", "rr_hit_distance",
                "rr_title_reactive", "rr_short_history", "rr_skip_spatial", "rt_sample_grid",
            ]),
            ("look.section.foveation", &["foveation", "foveation_width", "foveation_transition", "foveation_edge"]),
            ("look.section.detail", &["taa", "texture_detail", "+graphics_preset"]),
            ("look.section.dlss", &["+dlss_model", "+clear_particles"]),
        ],
    ),
    (
        "look.tab.frames",
        &[
            ("look.section.generation", &["frame_generator", "frame_generation", "+fsr_multi", "+fg_even_steps", "+card_pace", "+warp_smooth", "+fg_wake", "+fg_own_queue", "+fg_backend", "+hudless"]),
            ("look.section.compat", &["+mfg_unlocker"]),
            ("look.section.latency", &["reflex", "antilag2", "frame_warp", "frame_warp_strength", "frame_warp_lead"]),
            ("look.section.blur", &["motion_blur", "motion_blur_limit", "motion_blur_scale"]),
        ],
    ),
];

const UNTESTED_TABS: [&str; 4] = ["look.tab.quality", "look.tab.shadows", "look.tab.textures", "look.tab.water"];

const EXTRA_ROWS: [&[(&str, &[&str])]; 4] = [
    &[
        ("look.section.extras", &["steady_light", "glass", "window_fence", "depth_of_field"]),
        ("look.section.weather", &["rain", "weather"]),
    ],
    &[("look.section.extras", &["shadow_detail", "leaf_shadows", "closed_shadows", "hair_shadows"])],
    &[("look.section.extras", &["sharp_angles", "fast_textures", "texture_scale"])],
    &[],
];

fn untested_tab(key: &str) -> usize {
    if key.contains("shadow") || key.starts_with("rt_") {
        1
    } else if key.starts_with("water") || key.starts_with("volumetrics") {
        3
    } else if key.starts_with("tex_")
        || key.contains("lod")
        || key.contains("texture")
        || key.contains("mip")
        || key.contains("cull")
        || key.contains("decoration")
        || key == "object_detail_distance"
        || key == "draw_scale"
    {
        2
    } else {
        0
    }
}

fn blocked(opt: &super::Opt) -> Option<&'static str> {
    super::why_not(opt.def).filter(|_| opt.wanted.is_none())
}

const KEPT_OFF: &[&str] = &["rt_quality", "ray_reconstruction", "raw_reflections", "frame_warp", "fsr_ray_regeneration", "foveation"];

fn locked(key: &str, off: bool, launcher: bool, other: impl FnOnce() -> String) -> String {
    match (launcher, off && KEPT_OFF.contains(&key)) {
        (true, true) => t("look.start.kept_off").to_owned(),
        (true, false) => t("look.start.launcher").to_owned(),
        _ => other(),
    }
}

pub(super) fn from_launcher() -> bool {
    std::env::var("LEILA_LAUNCHER").is_ok_and(|v| v.trim() == "1")
}

fn tabs(s: &State) -> Vec<Tab> {
    let find = |key: &str| s.opts.iter().position(|o| o.def.key == key);
    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            if k == "*style" {
                                return Some(Item::Style);
                            }
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if k == "*heap" {
                                return Some(Item::Heap);
                            }
                            if k == "*restart" {
                                return Some(Item::Restart);
                            }
                            if k == "*quit" {
                                return Some(Item::Quit);
                            }
                            if k == "*export" {
                                return Some(Item::Export);
                            }
                            if k == "*copy" {
                                return Some(Item::Copy);
                            }
                            if k == "*import" {
                                return Some(Item::Import);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;
                            placed[o] = true;
                            Some(Item::Opt(o))
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture)
        .map(Item::Opt)
        .collect();
    tabs[0].sections.push(Section { title: "look.section.other", items: other });
    let after_controls = tabs.iter().position(|t| t.name == "look.tab.controls").map_or(tabs.len(), |i| i + 1);
    tabs.insert(after_controls, keys_tab());
    let mut untested: Vec<Vec<Item>> = vec![Vec::new(); UNTESTED_TABS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        if opt.def.page == Page::Untested {
            untested[untested_tab(opt.def.key)].push(Item::Opt(o));
        }
    }
    for ((name, items), extras) in UNTESTED_TABS.iter().zip(untested).zip(EXTRA_ROWS) {
        let mut sections: Vec<Section> = extras
            .iter()
            .map(|(title, keys)| Section {
                title,
                items: keys.iter().filter_map(|key| super::extra::start(key)).map(Item::Start).collect(),
            })
            .collect();
        sections.push(Section { title: name, items });
        tabs.push(Tab { name, sections });
    }
    for t in &mut tabs {
        t.sections.retain(|s| !s.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    tabs
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    leila_core::i18n::text(key)
}

fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    match *item {
        Item::Opt(o) if s.opts[o].env.is_none() && blocked(&s.opts[o]).is_none() => Some((super::picks(&s.opts[o]).len(), menu::index(&s.opts[o]))),
        Item::Style => Some((2, usize::from(menu::classic(s)))),
        Item::Text => Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0))),
        Item::Heap => {
            let now = super::extra::asked().or(super::extra::heap().flatten());
            Some((super::extra::HEAPS.len(), super::extra::HEAPS.iter().position(|&mb| Some(mb) == now).unwrap_or(0)))
        }
        Item::Start(i) if !super::extra::fixed(i) && super::extra::blocked(s, i).is_none() => Some((super::extra::STARTS[i].all().len(), super::extra::current(s, i))),
        Item::See => Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0))),
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        Item::KeysProfile => Some((mouse::Profile::ALL.len(), menu::keys_profile_index())),
        _ => None,
    }
}

fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Opt(o) => {
            let pick = menu::pick(&s.opts[o], to);
            if s.opts[o].wanted != pick {
                menu::change(s, o, pick);
            }
        }
        Item::Style => {
            if (to == 1) != menu::classic(s) {
                menu::switch_style(s);
            }
        }
        Item::Text => menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0)),
        Item::Heap => {
            let mb = super::extra::HEAPS[to];
            let now = super::extra::asked().or(super::extra::heap().flatten());
            if Some(mb) != now && !super::extra::set_heap(mb) {
                s.menu.note = Some(t("look.heap.refused").to_owned());
            }
        }
        Item::Start(i) => {
            if super::extra::current(s, i) != to {
                super::extra::set(s, i, to);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::KeysProfile => menu::set_keys_profile(s, to),
        Item::Restart | Item::Quit | Item::Export | Item::Import | Item::Copy | Item::Bind(_) | Item::KeysReset => {}
    }
}

pub(super) fn act_on(s: &mut State, act: u32) {
    let tabs = tabs(s);
    let n = tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    let armed = s.menu.note.as_deref() == Some(t("look.restart.again"));
    let quit_armed = s.menu.note.as_deref() == Some(t("look.quit.again"));
    let said = s.menu.note.take();
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            if list.iter().any(|i| matches!(i, Item::Bind(_))) {
                menu::reset_keys(s);
            }
            for item in &list {
                if let Item::Opt(o) = *item
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
                if let Item::Start(i) = *item
                    && !matches!(super::extra::STARTS[i].key, "panel_shown" | "panel_view")
                {
                    super::extra::reset(s, i, from_launcher());
                }
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }
    if let Some(k) = s.menu.look.choosing {
        let Some((n, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        if act & UP != 0 {
            s.menu.look.choosing = Some((k + n - 1) % n);
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some((k + 1) % n);
        } else if act & CONFIRM != 0 {
            if !refused(s, list[at], k, said.as_deref()) {
                s.menu.look.choosing = None;
                set_to(s, list[at], k);
            }
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.look.row[tab] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.look.row[tab] = (at + 1) % list.len();
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((n, now)) = list.get(at).and_then(|i| values_of(s, i))
        && n > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        match list.get(at) {
            Some(Item::Export) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::export(s));
                }
            }
            Some(Item::Copy) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(t(super::compared::copy()).to_owned());
                }
            }
            Some(Item::Import) => {
                if act & CONFIRM != 0 {
                    s.menu.note = Some(super::share::start_import(s));
                }
            }
            Some(Item::Restart) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.restart.again").to_owned());
                    } else if !super::extra::restart() {
                        s.menu.note = Some(t("look.restart.failed").to_owned());
                    }
                }
            }
            Some(Item::Quit) => {
                if act & CONFIRM != 0 {
                    if quit_armed {
                        super::extra::quit(s);
                    } else {
                        s.menu.note = Some(t("look.quit.again").to_owned());
                    }
                }
            }
            Some(Item::Style) => {
                if act & RESET == 0 || menu::classic(s) {
                    menu::switch_style(s);
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(0);
                let n = TEXTS.len();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                menu::set_value(s, "text", (to != 0).then_some(TEXTS[to].0));
            }
            Some(Item::Heap) => {
                if act & RESET == 0 {
                    let now = super::extra::asked().or(super::extra::heap().flatten());
                    let to = match now {
                        Some(1024) if !back => 2048,
                        Some(2048) if back => 1024,
                        Some(mb @ (1024 | 2048)) => mb,
                        _ => if back { 2048 } else { 1024 },
                    };
                    if Some(to) != now && !super::extra::set_heap(to) {
                        s.menu.note = Some(t("look.heap.refused").to_owned());
                    }
                }
            }
            Some(&Item::Start(i)) if super::extra::STARTS[i].key == "graphics_preset" => {
                if act & CONFIRM != 0 {
                    super::extra::toggle_performance_preset(s);
                } else if act & RIGHT != 0 {
                    super::extra::apply_performance_preset(s);
                } else if act & (RESET | LEFT) != 0 {
                    super::extra::restore_performance_preset(s);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                s.menu.note = Some(locked("", false, from_launcher(), || t("look.start.fixed").to_owned()));
            }
            Some(&Item::Start(i)) if super::extra::blocked(s, i).is_some() => {
                s.menu.note = super::extra::blocked(s, i).map(|why| t(why).to_owned());
            }
            Some(&Item::Start(i)) if act & RESET != 0 => super::extra::reset(s, i, from_launcher()),
            Some(&Item::Start(i)) => {
                let n = super::extra::STARTS[i].all().len();
                let now = super::extra::current(s, i);
                let to = if back { (now + n - 1) % n } else { (now + 1) % n };
                super::extra::set(s, i, to);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(&Item::Bind(i)) => {
                if act & CONFIRM != 0 {
                    menu::start_rebind(s, i);
                } else if act & RESET != 0 {
                    menu::default_key(s, i);
                }
            }
            Some(Item::KeysProfile) => {
                let n = mouse::Profile::ALL.len();
                let now = menu::keys_profile_index();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                if to != now {
                    menu::set_keys_profile(s, to);
                }
            }
            Some(Item::KeysReset) => {
                if act & CONFIRM != 0 {
                    s.menu.look.ask_reset = true;
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(&Item::Opt(o)) => match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
                Some(var) => {
                    let off = value_of(&s.opts[o]) == Some(0.0);
                    s.menu.note = Some(locked(s.opts[o].def.key, off, from_launcher(), || {
                        leila_core::i18n::format("menu.note.fixed_by_env", &[&var])
                    }));
                }
                None if act & RESET != 0 => menu::change(s, o, None),
                None if blocked(&s.opts[o]).is_some() => {
                    s.menu.note = blocked(&s.opts[o]).map(|why| t(why).to_owned());
                }
                None => {
                    let picks = super::picks(&s.opts[o]);
                    let another = menu::own_pick(s.opts[o].def, from_launcher()).is_some();
                    let mut next = menu::index(&s.opts[o]);
                    for _ in 0..picks.len() {
                        next = menu::step(next, picks.len(), back, another);
                        if super::bar(&s.opts[o], picks[next]).is_none() {
                            break;
                        }
                    }
                    menu::change(s, o, picks[next]);
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        menu::close(s);
    }
}

fn refused(s: &mut State, item: Item, to: usize, said: Option<&str>) -> bool {
    let Item::Opt(o) = item else { return false };
    let pick = menu::pick(&s.opts[o], to);
    let Some(why) = super::bar(&s.opts[o], pick) else { return false };
    let kinds = s.opts.iter().position(|o| o.def.key == "frame_generator" && o.env.is_none());
    let other = kinds.filter(|_| s.opts[o].def.key == "frame_generation" && leila_gpu::dlssfg::offers(OWN_FRAMES));
    let Some(kind) = other else {
        s.menu.note = Some(t(why).to_owned());
        return true;
    };
    let offer = format!("{} {}", t(why), t("look.why.again"));
    if said != Some(offer.as_str()) {
        s.menu.note = Some(offer);
        return true;
    }
    let own = s.opts[kind].def.choices.iter().position(|c| c.value == f64::from(OWN_FRAMES));
    menu::change(s, kind, own);
    menu::change(s, o, pick);
    s.menu.look.choosing = None;
    true
}

const OWN_FRAMES: u32 = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    Switch(bool),
    Choice,
    Key(bool),
}

#[derive(Clone)]
enum Line {
    Heading(String),
    Row { label: String, value: String, values: Vec<String>, control: Control, dim: bool, pending: bool },
}

#[derive(Clone)]
struct View {
    chinese: bool,
    title: String,
    changed: Vec<usize>,
    tabs: Vec<String>,
    tab: usize,
    lines: Vec<Line>,
    picked: usize,
    help_title: String,
    help_text: String,
    options: Vec<(String, bool)>,
    barred: Vec<usize>,
    pub(super) choosing: Option<usize>,
    notes: Vec<String>,
    foot_note: Option<String>,
    pad: bool,
    ask_reset: bool,
    see: u8,
    text: f32,
    words: Words,
}

#[derive(Clone)]
struct Words {
    options: String,
    buttons: [(String, char); 5],
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese { text.to_owned() } else { text.to_uppercase() }
}

const TEXTS: [(&str, &str, f32); 4] =
    [("small", "look.text.small", 1.0), ("medium", "look.text.medium", 1.12), ("large", "look.text.large", 1.25), ("xlarge", "look.text.xlarge", 1.4)];

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[0])
}

pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

pub(super) fn text_names() -> Vec<&'static str> {
    TEXTS.iter().map(|t| t.0).collect()
}

fn heap_name(mb: Option<u32>) -> String {
    match mb {
        Some(mb) => format!("{mb} MiB"),
        None => format!("512 MiB ({})", t("look.heap.driver_default")),
    }
}

fn console_name(series_s: bool) -> &'static str {
    if series_s { "Xbox Series S" } else { "Xbox Series X" }
}

fn view(s: &State) -> View {
    let chinese = leila_core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let style_words = [t("look.menu_style.new").to_owned(), t("look.menu_style.classic").to_owned()];
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut changed = Vec::new();
    let mut pending_any = false;
    for section in &tabs[tab].sections {
        if !section.title.is_empty() {
            lines.push(Line::Heading(upper(t(section.title), chinese)));
        }
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            lines.push(match *item {
                Item::Style => Line::Row {
                    label: t("look.menu_style.label").to_owned(),
                    value: style_words[usize::from(menu::classic(s))].clone(),
                    values: style_words.to_vec(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Export => Line::Row {
                    label: t("look.share.export.label").to_owned(),
                    value: t("look.share.export.value").to_owned(),
                    values: vec![t("look.share.export.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Copy => Line::Row {
                    label: t("look.compare.copy.label").to_owned(),
                    value: t("look.compare.copy.value").to_owned(),
                    values: vec![t("look.compare.copy.value").to_owned()],
                    control: Control::Choice,
                    dim: super::compared::last().is_none(),
                    pending: false,
                },
                Item::Import => Line::Row {
                    label: t("look.share.import.label").to_owned(),
                    value: t("look.share.import.value").to_owned(),
                    values: vec![t("look.share.import.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Restart => Line::Row {
                    label: t("look.restart.label").to_owned(),
                    value: t("look.restart.value").to_owned(),
                    values: vec![t("look.restart.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Quit => Line::Row {
                    label: t("look.quit.label").to_owned(),
                    value: t("look.quit.value").to_owned(),
                    values: vec![t("look.quit.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Bind(i) => {
                    let meta = &mouse::CONTROLS[i];
                    let waiting = menu::rebinding(s) == Some(i);
                    let value = if waiting { t("look.keys.waiting").to_owned() } else { mouse::format_binding(meta.key) };
                    Line::Row {
                        label: meta.label.to_owned(),
                        value: value.clone(),
                        values: vec![value],
                        control: Control::Key(waiting),
                        dim: false,
                        pending: false,
                    }
                }
                Item::KeysProfile => {
                    let names: Vec<String> = mouse::Profile::ALL.iter().map(|p| p.label().to_owned()).collect();
                    Line::Row {
                        label: t("look.keys.profile.label").to_owned(),
                        value: names[menu::keys_profile_index()].clone(),
                        values: names,
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    }
                }
                Item::KeysReset => Line::Row {
                    label: t("look.keys.reset.label").to_owned(),
                    value: t("look.keys.reset.value").to_owned(),
                    values: vec![t("look.keys.reset.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    let pending = on != crate::vehicle::keyboard_driving();
                    pending_any |= pending;
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending,
                    }
                }
                Item::Text => Line::Row {
                    label: t("look.text.label").to_owned(),
                    value: t(text_size(s).1).to_owned(),
                    values: TEXTS.iter().map(|x| t(x.1).to_owned()).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Heap => {
                    let read = super::extra::heap();
                    let pending = super::extra::asked().is_some_and(|a| Some(Some(a)) != read);
                    pending_any |= pending;
                    let shown = super::extra::asked().map(Some).or(read);
                    Line::Row {
                        label: t("look.heap.label").to_owned(),
                        value: shown.map_or_else(|| t("look.heap.unknown").to_owned(), heap_name),
                        values: super::extra::HEAPS.iter().map(|&mb| heap_name(Some(mb))).collect(),
                        control: Control::Choice,
                        dim: read.is_none(),
                        pending,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let at = super::extra::seen(s, i);
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> = o.all().iter().map(|v| super::extra::name(v.1).to_owned()).collect();
                    let off_on = o.all().len() == 2 && o.all().iter().all(|v| v.1.starts_with("menu.choice.o"));
                    Line::Row {
                        label: t(&format!("look.start.{}.label", o.key)).to_owned(),
                        value: values[at].clone(),
                        control: if off_on { Control::Switch(o.all()[at].0 == "1") } else { Control::Choice },
                        values,
                        dim: fixed || super::extra::why_not(s, i).is_some(),
                        pending: false,
                    }
                }
                Item::See => Line::Row {
                    label: t("look.see.label").to_owned(),
                    value: format!("{} %", menu::see(s)),
                    values: menu::SEES.iter().map(|v| format!("{v} %")).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::console::current() == crate::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    if opt.env.is_none() && opt.wanted.is_some() {
                        changed.push(lines.len());
                    }
                    let label = menu::setting_label(opt.def).to_owned();
                    match &opt.env {
                        Some((text, at)) => {
                            let shown = opt
                                .def
                                .choices
                                .iter()
                                .find(|c| (c.value - *at).abs() < 1e-4)
                                .map_or_else(|| text.clone(), |c| c.text.to_owned());
                            Line::Row {
                                label,
                                value: shown.clone(),
                                values: vec![shown],
                                control: Control::Choice,
                                dim: true,
                                pending: false,
                            }
                        }
                        None => {
                            let picks = super::picks(opt);
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let control = match opt.wanted {
                                Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                _ => Control::Choice,
                            };
                            let pending = opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let values: Vec<String> = picks.into_iter().map(|p| with_size(s, opt, p, opt.display_text(p))).collect();
                            let value = with_size(s, opt, opt.wanted, opt.display_text(opt.wanted));
                            Line::Row { label, value, values, control, dim: unused(s, opt) || super::why_not(opt.def).is_some(), pending }
                        }
                    }
                }
            });
        }
    }
    let mut barred = Vec::new();
    let (help_title, help_text, options, mut notes) = match list.get(at) {
        Some(Item::Style) => (
            t("look.menu_style.label").to_owned(),
            t("look.menu_style.about").to_owned(),
            vec![(style_words[0].clone(), !menu::classic(s)), (style_words[1].clone(), menu::classic(s))],
            Vec::new(),
        ),
        Some(Item::Export) => (
            t("look.share.export.label").to_owned(),
            leila_core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Copy) => (
            t("look.compare.copy.label").to_owned(),
            t("look.compare.copy.about").to_owned(),
            Vec::new(),
            super::compared::last().map(|line| format!("\t{line}")).into_iter().collect(),
        ),
        Some(Item::Import) => (
            t("look.share.import.label").to_owned(),
            t("look.share.import.about").to_owned(),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Restart) => (
            t("look.restart.label").to_owned(),
            t("look.restart.about").to_owned(),
            Vec::new(),
            Vec::new(),
        ),
        Some(Item::Quit) => (
            t("look.quit.label").to_owned(),
            t("look.quit.about").to_owned(),
            Vec::new(),
            Vec::new(),
        ),
        Some(&Item::Bind(i)) => {
            let meta = &mouse::CONTROLS[i];
            let mut notes = Vec::new();
            if menu::rebinding(s) == Some(i) {
                notes.push(t("look.keys.press").to_owned());
            }
            if !mouse::mnk_enabled() {
                notes.push(t("look.keys.mnk_off").to_owned());
            }
            let mine = key_names(&mouse::format_binding(meta.key));
            let shared: Vec<&str> = mouse::CONTROLS
                .iter()
                .enumerate()
                .filter(|&(j, m)| j != i && key_names(&mouse::format_binding(m.key)).iter().any(|k| mine.contains(k)))
                .map(|(_, m)| m.label)
                .collect();
            if !shared.is_empty() {
                notes.push(leila_core::i18n::format("look.keys.shared", &[&shared.join(", ")]));
            }
            let default = match mouse::classic_binding(meta.key) {
                Some(v) if v.eq_ignore_ascii_case("none") => t("look.keys.none").to_owned(),
                Some(v) => v.to_owned(),
                None if meta.default_text == "none" => t("look.keys.none").to_owned(),
                None => meta.default_text.to_owned(),
            };
            notes.push(format!("\t{}", leila_core::i18n::format("look.keys.default", &[&default])));
            notes.push(format!("\t{}", t("look.keys.how")));
            (meta.label.to_owned(), meta.about.to_owned(), Vec::new(), notes)
        }
        Some(Item::KeysProfile) => (
            t("look.keys.profile.label").to_owned(),
            t("look.keys.profile.about").to_owned(),
            mouse::Profile::ALL.iter().enumerate().map(|(j, p)| (p.label().to_owned(), j == menu::keys_profile_index())).collect(),
            vec![format!("\t{}", t("look.keys.saved"))],
        ),
        Some(Item::KeysReset) => (
            t("look.keys.reset.label").to_owned(),
            t("look.keys.reset.about").to_owned(),
            Vec::new(),
            vec![format!("\t{}", t("look.keys.saved"))],
        ),
        Some(Item::KeyboardDriving) => (
            t("controls.keyboard_driving.label").to_owned(),
            t("controls.about.keyboard_driving").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::keyboard_driving_wanted()),
                (t("menu.choice.on").to_owned(), mouse::keyboard_driving_wanted()),
            ],
            Vec::new(),
        ),
        Some(Item::Text) => (
            t("look.text.label").to_owned(),
            t("look.text.about").to_owned(),
            TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
            Vec::new(),
        ),
        Some(Item::Heap) => {
            let read = super::extra::heap();
            let mut notes = vec![t("look.heap.admin").to_owned()];
            if read.is_none() {
                notes.push(t("look.heap.unknown").to_owned());
            }
            if let Some(a) = super::extra::asked() {
                notes.push(format!("\t{}", leila_core::i18n::format("look.heap.asked", &[&heap_name(Some(a))])));
            }
            (
                t("look.heap.label").to_owned(),
                t("look.heap.about").to_owned(),
                super::extra::HEAPS.iter().map(|&mb| (heap_name(Some(mb)), read == Some(Some(mb)))).collect(),
                notes,
            )
        }
        Some(&Item::Start(i)) => {
            let o = &super::extra::STARTS[i];
            let at = super::extra::seen(s, i);
            let mut notes = if matches!(
                o.key,
                "display_mode"
                    | "graphics_preset"
                    | "ds_trigger_strength"
                    | "ds_lightbar"
                    | "haptics_gain"
            ) || o.key.starts_with("panel_")
                || (o.key == "ds_haptics" && crate::modules::gameinput::dualsense_haptics_live())
            {
                Vec::new()
            } else {
                vec![t("look.console.next").to_owned()]
            };
            if super::extra::fixed(i) {
                notes.push(locked("", false, from_launcher(), || {
                    leila_core::i18n::format("look.start.fixed_by", &[&o.first.unwrap_or("")])
                }));
            }
            if let Some(why) = super::extra::why_not(s, i) {
                notes.insert(0, t(why).to_owned());
            }
            if o.key == "straight_to_card" {
                notes.push(format!("\t{}", t(leila_gpu::heapfeed::card_way())));
                notes.extend(leila_gpu::card_way_hint().map(|hint| t(hint).to_owned()));
            }
            if o.key == "compare"
                && let Some(status) = leila_gpu::compare::status()
            {
                notes.extend(leila_gpu::compare::words(&status).into_iter().map(|w| format!("\t{w}")));
            }
            if super::extra::left_out(i) {
                notes.push(t("look.start.safe").to_owned());
            }
            (
                t(&format!("look.start.{}.label", o.key)).to_owned(),
                t(&format!("look.start.{}.about", o.key)).to_owned(),
                o.all().iter().enumerate().map(|(j, v)| (super::extra::name(v.1).to_owned(), j == at)).collect(),
                notes,
            )
        }
        Some(Item::See) => (
            t("look.see.label").to_owned(),
            t("look.see.about").to_owned(),
            menu::SEES.iter().map(|&v| (format!("{v} %"), v == menu::see(s))).collect(),
            Vec::new(),
        ),
        Some(Item::Console) => {
            let chosen = menu::series_s(s);
            let running = crate::console::current() == crate::console::Console::SeriesS;
            let mut notes = vec![t("look.console.next").to_owned()];
            if menu::console_fixed() {
                notes.push(t("look.console.cli").to_owned());
            }
            notes.push(format!("\t{}", leila_core::i18n::format("menu.status.this_run", &[&console_name(running)])));
            (
                t("look.console.label").to_owned(),
                t("look.console.about").to_owned(),
                vec![(console_words[0].clone(), !chosen), (console_words[1].clone(), chosen)],
                notes,
            )
        }
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            let layer = opt.def.target.layer_default().is_some();
            let short = leila_core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
            let shown = opt.display_text(None);
            let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
            let detail = shown.strip_prefix(short).map(str::trim).and_then(|d| d.strip_prefix('(')).and_then(|d| d.strip_suffix(')'));
            let default_text = match detail {
                Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                _ => whose.to_owned(),
            };
            let mut options = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];
            options.extend(super::picks(opt).into_iter().skip(1).map(|p| (with_size(s, opt, p, opt.display_text(p)), opt.wanted == p)));
            let mut notes = Vec::new();
            if let Some(why) = super::why_not(opt.def) {
                notes.push(t(why).to_owned());
            } else if matches!(opt.def.key, "frame_generation" | "frame_generator") && unused(s, opt) {
                notes.push(t("look.why.count_none").to_owned());
            } else if opt.def.key == "ray_reconstruction" && unused(s, opt) {
                notes.push(t("look.why.rr_dlss").to_owned());
            } else {
                let picks = super::picks(opt);
                barred = (0..picks.len()).filter(|&k| super::bar(opt, picks[k]).is_some()).collect();
                let on = s.menu.look.choosing.filter(|k| barred.contains(k)).or(barred.first().copied());
                let why = on.and_then(|k| super::bar(opt, picks[k]));
                notes.extend(why.map(|why| t(why).to_owned()));
            }
            if matches!(opt.def.key, "scaling_mode" | "upscaler_mode") {
                let (w, h) = output_size(s);
                notes.push(leila_core::i18n::format("look.res.output", &[&format!("{w} × {h}")]));
                if unused(s, opt) {
                    notes.push(t(if opt.def.key == "scaling_mode" { "look.res.unused_upscaler" } else { "look.res.needs_upscaler" }).to_owned());
                }
            }
            match (&opt.env, opt.def.env) {
                (Some((text, at)), Some(var)) => {
                    notes.push(locked(opt.def.key, *at == 0.0, from_launcher(), || {
                        leila_core::i18n::format("menu.effect.env", &[&var, text])
                    }));
                }
                _ => {
                    let when = opt.when(s.live);
                    let soon = matches!(when, When::Now | When::Reset);
                    let running = if opt.wanted != opt.running && !soon {
                        leila_core::i18n::format("menu.status.this_run", &[&opt.display_text(opt.running)])
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    notes.push(format!("{}\t{running}", super::file::when_localized(when)));
                }
            }
            if opt.env.is_none() {
                let key = if opt.def.target.layer_default().is_some() { "look.default.layer" } else { "look.default.title" };
                notes.push(format!("	{}", t(key)));
            }
            if s.manager.is_none() && opt.def.target.in_block() {
                notes.push(t("menu.status.no_hooks").to_owned());
            }
            (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned(), options, notes)
        }
        None => (String::new(), String::new(), Vec::new(), Vec::new()),
    };
    let foot_note = match &s.menu.note {
        Some(note) => Some(note.clone()),
        None if pending_any => Some(t("look.pending_restart").to_owned()),
        None => None,
    };
    View {
        chinese,
        title: t(tabs[tab].name).to_owned(),
        changed,
        tabs: tabs.iter().map(|t_| upper(t(t_.name), chinese)).collect(),
        tab,
        lines,
        picked,
        help_title: upper(&help_title, chinese),
        help_text,
        options,
        barred,
        choosing: s.menu.look.choosing,
        notes,
        foot_note,
        pad: s.menu.look.pad,
        ask_reset: s.menu.look.ask_reset,
        see: menu::see(s),
        text: text_size(s).2,
        words: Words {
            options: t("look.options").to_owned(),
            buttons: [
                (upper(t("look.foot.reset_all"), chinese), 'Y'),
                (upper(t("look.foot.reset_default"), chinese), 'X'),
                (upper(t("look.foot.switch_tab"), chinese), 'T'),
                (upper(t("look.foot.select"), chinese), 'A'),
                (upper(t("look.foot.back"), chinese), 'B'),
            ],
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t("look.reset.text").to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
        },
    }
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

fn output_size(s: &State) -> (u32, u32) {
    match opt_of(s, "resolution").and_then(value_of) {
        Some(v) => leila_game::settings::size_of(v),
        None if crate::console::current() == crate::console::Console::SeriesS => (1920, 1080),
        None => (3840, 2160),
    }
}

fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" => upscaler_on(s),
        "upscaler_mode" | "frame_generation" | "frame_generator" => !upscaler_on(s),
        "ray_reconstruction" => opt_of(s, "upscaler").and_then(value_of).is_some_and(|v| v != 1.0),
        _ => false,
    }
}

fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title.map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let r = match &opt.env {
                Some((_, v)) => *v,
                None => pick.map_or(0.5, |i| opt.def.choices[i].value),
            };
            Some(upscaler_size((w, h), r))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · {a} × {b}"),
        None => text,
    }
}

fn upscaler_size(output: (u32, u32), r: f64) -> (u32, u32) {
    let (w, h) = leila_gpu::dlss::render_size_at(output.0 as i32, output.1 as i32, r);
    (w as u32, h as u32)
}

pub(super) fn show(s: &State) -> bool {
    if s.opts.is_empty() {
        return false;
    }
    let v = view(s);
    if Canvas::new(32, 32, v.chinese).is_none() {
        return false;
    }
    leila_gpu::overlay::show_painted(Arc::new(move |w, h| paint(&v, w, h)));
    true
}

type Rgb = (u8, u8, u8);

const NIGHT_TOP: Rgb = (57, 27, 64);
const NIGHT_LOW: Rgb = (33, 14, 40);
const VEIL: Rgb = (24, 9, 31);
const EDGE: Rgb = (128, 85, 120);
const RULE: Rgb = (85, 54, 76);
const PICKED: Rgb = (109, 56, 91);
const PANEL: Rgb = (34, 16, 42);
const TEXT: Rgb = (251, 242, 248);
const SOFT: Rgb = (205, 181, 210);
const DIM: Rgb = (170, 145, 177);
const TEAL: Rgb = (244, 169, 210);
const BLUE: Rgb = (247, 182, 201);
const VIOLET: Rgb = (255, 158, 122);
const AMBER: Rgb = (245, 207, 98);
const OFF: Rgb = (104, 65, 90);
const CAP: Rgb = (50, 24, 49);
const CAP_EDGE: Rgb = (151, 98, 127);

const TITLE_FACE: &str = "Bahnschrift";
const BODY_FACE: &str = "Segoe UI";
const CHINESE_FACE: &str = "Microsoft YaHei UI";

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;

type Font = (&'static str, u32, i32);

struct Canvas {
    dc: *mut c_void,
    bitmap: *mut c_void,
    old: *mut c_void,
    bits: *mut u8,
    w: i32,
    h: i32,
    fonts: HashMap<Font, *mut c_void>,
    chinese: bool,
}

impl Canvas {
    fn new(w: u32, h: u32, chinese: bool) -> Option<Canvas> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32),
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas { dc, bitmap, old, bits: bits.cast(), w: w as i32, h: h as i32, fonts: HashMap::new(), chinese })
        }
    }

    fn px(&mut self) -> &mut [u8] {
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }

    fn font(&mut self, (face, px, weight): Font) -> *mut c_void {
        let face = if self.chinese { CHINESE_FACE } else { face };
        *self.fonts.entry((face, px, weight)).or_insert_with(|| {
            let name: Vec<u16> = face.encode_utf16().chain([0]).collect();
            unsafe { CreateFontW(-(px as i32), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, 0, 0, ANTIALIASED_QUALITY, 0, name.as_ptr()) }
        })
    }

    fn width(&mut self, text: &str, font: Font) -> f32 {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = GdiSize { cx: 0, cy: 0 };
        unsafe {
            SelectObject(self.dc, f);
            GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut size);
        }
        size.cx as f32
    }

    fn text(&mut self, x: f32, mid: f32, text: &str, font: Font, (r, g, b): Rgb) {
        let f = self.font(font);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let top = mid - font.1 as f32 * if font.0 == BODY_FACE { 0.70 } else { 0.62 };
        unsafe {
            SelectObject(self.dc, f);
            SetTextColor(self.dc, u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16);
            TextOutW(self.dc, x.round() as i32, top.round() as i32, wide.as_ptr(), wide.len() as i32);
        }
    }

    fn text_right(&mut self, right: f32, mid: f32, text: &str, font: Font, rgb: Rgb) {
        let w = self.width(text, font);
        self.text(right - w, mid, text, font, rgb);
    }

    fn fitted(&mut self, text: &str, font: Font, room: f32) -> String {
        if self.width(text, font) <= room {
            return text.to_owned();
        }
        let chars: Vec<char> = text.chars().collect();
        for n in (0..chars.len()).rev() {
            let cut = chars[..n].iter().collect::<String>().trim_end().to_owned() + "…";
            if self.width(&cut, font) <= room {
                return cut;
            }
        }
        String::new()
    }

    fn wrap(&mut self, text: &str, font: Font, room: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        let cjk = text.chars().any(|c| leila_core::i18n::char_width(c) > 1);
        let pieces: Vec<String> =
            if cjk { text.chars().map(String::from).collect() } else { text.split_whitespace().map(|w| format!("{w} ")).collect() };
        for p in pieces {
            let next = format!("{line}{p}");
            if !line.is_empty() && self.width(next.trim_end(), font) > room {
                lines.push(line.trim_end().to_owned());
                line = p;
            } else {
                line = next;
            }
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines
    }

    fn put(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: Rgb, a: f32, solid: bool) {
        if x < 0 || y < 0 || x >= w || y >= h || a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let i = (y * w + x) as usize * 4;
        let p = &mut px[i..i + 4];
        if a == 1.0 {
            Self::fill(p, rgb, solid);
            return;
        }
        let (r, g, b) = rgb;
        p[0] = mix(p[0], b, a);
        p[1] = mix(p[1], g, a);
        p[2] = mix(p[2], r, a);
        if solid {
            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
        }
    }

    fn fill(px: &mut [u8], (r, g, b): Rgb, solid: bool) {
        let bytes = [b, g, r];
        for p in px.chunks_exact_mut(4) {
            p[..3].copy_from_slice(&bytes);
            if solid {
                p[3] = 255;
            }
        }
    }

    fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: Rgb, a: f32, solid: bool) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let (left, right) = ((x0.floor() as i32).max(0), (x1.ceil() as i32).min(w));
        let (inner_left, inner_right) = ((x0.ceil() as i32).max(left), (x1.floor() as i32).min(right));
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
            let mut x = left;
            while x < right {
                if x == inner_left && inner_left < inner_right && a * cy >= 1.0 {
                    let at = (y * w) as usize * 4;
                    Self::fill(
                        &mut px[at + inner_left as usize * 4..at + inner_right as usize * 4],
                        rgb,
                        solid,
                    );
                    x = inner_right;
                    continue;
                }
                let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, rgb, a * cx * cy, solid);
                x += 1;
            }
        }
    }

    fn gradient(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, left: Rgb, right: Rgb) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        let span = (x1 - x0).max(1.0);
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
            let t = ((x as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
            let c = mix_rgb(left, right, t);
            for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                Self::put(px, w, h, x, y, c, cx * cy, true);
            }
        }
    }

    fn shape(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), rgb: Rgb, a: f32, solid: bool, d: impl Fn(f32, f32) -> f32) {
        let (w, h) = (self.w, self.h);
        let px = self.px();
        for y in (y0.floor() as i32 - 1).max(0)..(y1.ceil() as i32 + 1).min(h) {
            for x in (x0.floor() as i32 - 1).max(0)..(x1.ceil() as i32 + 1).min(w) {
                let cover = (0.5 - d(x as f32 + 0.5, y as f32 + 0.5)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    Self::put(px, w, h, x, y, rgb, a * cover, solid);
                }
            }
        }
    }

    fn capsule(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb) {
        let r = h / 2.0;
        let (ax, bx, cy) = (x + r, x + w - r, y + r);
        self.shape((x, y, x + w, y + h), rgb, 1.0, true, |px, py| {
            let qx = px.clamp(ax, bx);
            ((px - qx).powi(2) + (py - cy).powi(2)).sqrt() - r
        });
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, rgb: Rgb) {
        self.shape((cx - r, cy - r, cx + r, cy + r), rgb, 1.0, true, |px, py| ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, t: f32, rgb: Rgb) {
        self.shape((cx - r - t, cy - r - t, cx + r + t, cy + r + t), rgb, 1.0, true, |px, py| {
            (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r).abs() - t / 2.0
        });
    }

    fn line(&mut self, (ax, ay): (f32, f32), (bx, by): (f32, f32), t: f32, rgb: Rgb) {
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let r = t / 2.0;
        let b = (ax.min(bx) - r, ay.min(by) - r, ax.max(bx) + r, ay.max(by) + r);
        self.shape(b, rgb, 1.0, true, |px, py| {
            let s = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
            ((px - ax - s * dx).powi(2) + (py - ay - s * dy).powi(2)).sqrt() - r
        });
    }

    fn chevron(&mut self, x: f32, y: f32, h: f32, right: bool, rgb: Rgb) {
        let w = h * 0.45 * if right { 1.0 } else { -1.0 };
        let t = (h * 0.13).max(1.4);
        self.line((x - w / 2.0, y - h / 2.0), (x + w / 2.0, y), t, rgb);
        self.line((x + w / 2.0, y), (x - w / 2.0, y + h / 2.0), t, rgb);
    }

    fn finish(mut self) -> Vec<[u8; 4]> {
        to_rgba(self.px())
    }
}

fn to_rgba(px: &[u8]) -> Vec<[u8; 4]> {
    fn rgba(bgra: u32) -> [u8; 4] {
        let rgba = (bgra & 0xFF00_FF00) | (bgra >> 16 & 0xFF) | (bgra & 0xFF) << 16;
        (rgba | (u32::from(rgba >> 24 == 0) * 0xFF00_0000)).to_le_bytes()
    }
    let n = px.len() / 4;
    #[cfg(target_arch = "x86_64")]
    {
        if n >= 8 && std::arch::is_x86_feature_detected!("avx2") {
            let mut out: Vec<[u8; 4]> = Vec::with_capacity(n);
            unsafe {
                let dst = out.as_mut_ptr().cast::<u8>();
                let mut at = avx2_bgra_to_rgba(px, dst, n);
                while at < n {
                    let p = &px[at * 4..at * 4 + 4];
                    let bytes = rgba(u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(at * 4), 4);
                    at += 1;
                }
                out.set_len(n);
            }
            return out;
        }
    }
    let whole = &px[..n * 4];
    let (head, words, tail) = unsafe { whole.align_to::<u32>() };
    if head.is_empty() && tail.is_empty() {
        words.iter().map(|&w| rgba(u32::from_le(w))).collect()
    } else {
        whole
            .chunks_exact(4)
            .map(|p| rgba(u32::from_le_bytes([p[0], p[1], p[2], p[3]])))
            .collect()
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn avx2_bgra_to_rgba(src: &[u8], dst: *mut u8, pixels: usize) -> usize {
    use std::arch::x86_64::*;
    unsafe {
        let shuffle = _mm256_setr_epi8(
            2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15, 2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8,
            11, 14, 13, 12, 15,
        );
        let alpha = _mm256_set1_epi32(0xFF00_0000u32 as i32);
        let zero = _mm256_setzero_si256();
        let mut i = 0usize;
        while i + 8 <= pixels {
            let v = _mm256_loadu_si256(src.as_ptr().add(i * 4).cast::<__m256i>());
            let bgra = _mm256_shuffle_epi8(v, shuffle);
            let is_zero = _mm256_cmpeq_epi8(bgra, zero);
            let rgba = _mm256_or_si256(bgra, _mm256_and_si256(is_zero, alpha));
            _mm256_storeu_si256(dst.add(i * 4).cast::<__m256i>(), rgba);
            i += 8;
        }
        i
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

fn mix(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn mix_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    (mix(a.0, b.0, t), mix(a.1, b.1, t), mix(a.2, b.2, t))
}

#[derive(Clone, Copy)]
struct Geo {
    k: f32,
    ox: f32,
    oy: f32,
    text: f32,
}

impl Geo {
    fn x(&self, v: f32) -> f32 {
        self.ox + v * self.k
    }
    fn y(&self, v: f32) -> f32 {
        self.oy + v * self.k
    }
    fn s(&self, v: f32) -> f32 {
        v * self.k
    }
    fn px(&self, v: f32) -> u32 {
        (v * self.k * self.text).round().max(8.0) as u32
    }
}

fn rounded(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> impl Fn(f32, f32) -> f32 + Copy {
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
    move |px, py| {
        let (qx, qy) = ((px - cx).abs() - hx, (py - cy).abs() - hy);
        let x = qx.max(0.0);
        let y = qy.max(0.0);
        let q = if x == 0.0 || y == 0.0 { x + y } else { x.hypot(y) };
        q + qx.max(qy).min(0.0) - r
    }
}

fn panel(c: &mut Canvas, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32, rgb: Rgb, a: f32) {
    c.shape((x0, y0, x1, y1), rgb, a, true, rounded(x0, y0, x1, y1, r));
}

fn edge(c: &mut Canvas, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32, t: f32, rgb: Rgb, a: f32) {
    let d = rounded(x0, y0, x1, y1, r);
    c.shape((x0, y0, x1, y1), rgb, a, true, move |px, py| d(px, py).abs() - t / 2.0);
}

fn aurora_bar(c: &mut Canvas, x0: f32, y0: f32, x1: f32, y1: f32) {
    let xm = (x0 + x1) / 2.0;
    c.gradient(x0, y0, xm, y1, TEAL, BLUE);
    c.gradient(xm, y0, x1, y1, BLUE, VIOLET);
}

#[allow(clippy::too_many_arguments)]
fn draw_control(
    c: &mut Canvas,
    geo: Geo,
    control: Control,
    value: &str,
    values: &[String],
    mid: f32,
    right: f32,
    picked: bool,
    dim: bool,
    font: Font,
    label_end: f32,
    yes_no: (&str, &str),
) {
    match control {
        Control::Switch(on) => {
            let (wd, ht) = (geo.s(52.0), geo.s(26.0));
            let x = right - wd;
            c.capsule(x, mid - ht / 2.0, wd, ht, if on { TEAL } else { OFF });
            let r = ht / 2.0 - geo.s(4.0);
            let (cx, knob) = if on { (x + wd - ht / 2.0, NIGHT_LOW) } else { (x + ht / 2.0, SOFT) };
            c.disc(cx, mid, r, knob);
            let ink = if picked { PANEL } else if dim { DIM } else if on { TEAL } else { SOFT };
            c.text_right(x - geo.s(14.0), mid, if on { yes_no.0 } else { yes_no.1 }, font, ink);
        }
        Control::Choice => {
            let ink = if picked { PANEL } else if dim { DIM } else { SOFT };
            let many = values.len() > 1;
            let at = values.iter().position(|v| v == value);
            let pips = many && values.len() <= 12 && at.is_some();
            let vmid = if pips { mid - geo.s(5.0) } else { mid };
            let arrows = many;
            let end = if arrows { right - geo.s(24.0) } else { right };
            let room = (end - label_end - geo.s(60.0)).max(geo.s(160.0));
            let shown = c.fitted(value, font, room);
            let vw = c.width(&shown, font);
            c.text_right(end, vmid, &shown, font, ink);
            if arrows {
                let ch = geo.s(14.0);
                c.chevron(right - geo.s(6.0), vmid, ch, true, ink);
                c.chevron(end - vw - geo.s(18.0), vmid, ch, false, ink);
            }
            if let (true, Some(i)) = (pips, at) {
                let step = geo.s(10.0);
                let span = step * (values.len() - 1) as f32;
                let x0 = end - vw / 2.0 - span / 2.0;
                for n in 0..values.len() {
                    let on = n == i;
                    c.disc(x0 + step * n as f32, mid + geo.s(15.0), geo.s(if on { 2.8 } else { 2.2 }), if on { TEAL } else { OFF });
                }
            }
        }
        Control::Key(waiting) => {
            let key_font = (TITLE_FACE, geo.px(17.0), 600);
            let h = geo.s(30.0) * geo.text;
            let r = geo.s(7.0);
            let line = geo.s(1.5).max(1.0);
            let keys = if waiting { vec![value.to_owned()] } else { key_names(value) };
            if keys.is_empty() {
                c.text_right(right, mid, value, font, if dim { DIM } else { SOFT });
                return;
            }
            let mut x = right;
            for k in keys.iter().rev() {
                let kw = c.width(k, key_font);
                let cw = (kw + geo.s(22.0)).max(h);
                if x - cw < label_end + geo.s(24.0) {
                    break;
                }
                let b = (x - cw, mid - h / 2.0, x, mid + h / 2.0);
                panel(c, b, r, CAP, 1.0);
                let rim = if waiting { AMBER } else if picked { TEAL } else { CAP_EDGE };
                edge(c, b, r, line, rim, 1.0);
                let ink = if waiting { AMBER } else if dim { DIM } else { TEXT };
                c.text(x - cw / 2.0 - kw / 2.0, mid, k, key_font, ink);
                x -= cw + geo.s(8.0);
            }
        }
    }
}

fn keycap(c: &mut Canvas, geo: Geo, right: f32, mid: f32, word: &str, key: char, pad: bool) -> f32 {
    let key_font = (TITLE_FACE, geo.px(16.0), 600);
    let word_font = (BODY_FACE, geo.px(20.0), 400);
    let h = geo.s(28.0) * geo.text;
    let cap_w = if pad && key != 'T' {
        let r = h / 2.0;
        c.disc(right - r, mid, r, CAP_EDGE);
        let color = match key {
            'A' => (122, 212, 138),
            'B' => (242, 115, 122),
            'X' => (111, 168, 255),
            _ => AMBER,
        };
        c.disc(right - r, mid, r - geo.s(1.5), color);
        let k = key.to_string();
        let kw = c.width(&k, key_font);
        c.text(right - r - kw / 2.0, mid, &k, key_font, PANEL);
        h
    } else {
        let k = match key {
            'T' if pad => "LB / RB",
            'T' => "Q / E",
            'A' => "ENTER",
            'X' => "SPACE",
            'Y' => "F",
            _ => "ESC",
        };
        let kw = c.width(k, key_font);
        let cw = (kw + geo.s(20.0)).max(h);
        let b = (right - cw, mid - h / 2.0, right, mid + h / 2.0);
        panel(c, b, geo.s(7.0), CAP, 1.0);
        edge(c, b, geo.s(7.0), geo.s(1.5).max(1.0), CAP_EDGE, 1.0);
        c.text(right - cw / 2.0 - kw / 2.0, mid, k, key_font, TEXT);
        cw
    };
    let ww = c.width(word, word_font);
    let x = right - cap_w - geo.s(10.0) - ww;
    c.text(x, mid, word, word_font, SOFT);
    x
}

fn paint_threads() -> usize {
    let available = std::thread::available_parallelism().map_or(1, |n| n.get());
    parse_paint_threads(std::env::var("LEILA_MENU_PAINT_THREADS").ok().as_deref(), available)
}

fn parse_paint_threads(value: Option<&str>, available: usize) -> usize {
    let Some(value) = value else {
        return 1;
    };
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        available.clamp(1, 8)
    } else {
        value.parse::<usize>().map_or(1, |n| n.clamp(1, 32))
    }
}

fn fill_pattern(dst: &mut [u8], p: [u8; 4]) {
    let block = [p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3]];
    let full = (dst.len() / 16) * 16;
    for c in dst[..full].chunks_exact_mut(16) {
        c.copy_from_slice(&block);
    }
    let rest = &mut dst[full..];
    for c in rest.chunks_exact_mut(4) {
        c.copy_from_slice(&p);
    }
    let tail = rest.len() % 4;
    if tail != 0 {
        let start = rest.len() - tail;
        for i in 0..tail {
            rest[start + i] = p[i];
        }
    }
}

struct Bg<'a> {
    w: usize,
    top: f32,
    height: f32,
    r: f32,
    cy: f32,
    hy: f32,
    glow_a: (f32, f32),
    glow_b: (f32, f32),
    reach: f32,
    reach_hi2: f32,
    veil_a: f32,
    card_a: f32,
    veil_px: [u8; 4],
    first_x: usize,
    last_x: usize,
    first_y: usize,
    last_y: usize,
    qx: &'a [f32],
    dxa: &'a [f32],
    dxb: &'a [f32],
}

#[allow(clippy::too_many_arguments)]
fn background(
    c: &mut Canvas,
    w: u32,
    h: u32,
    geo: Geo,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    see: f32,
) {
    let px = c.px();
    let stride = w as usize * 4;
    let mut fade = Vec::with_capacity(stride);
    for x in 0..w {
        let t = ((x as f32 - geo.x(500.0)) / geo.s(1250.0)).clamp(0.0, 1.0);
        let alpha = (0.97 - 0.74 * t * t * (3.0 - 2.0 * t)) * (1.0 - see * 0.7);
        fade.extend_from_slice(&[VEIL.2, VEIL.1, VEIL.0, (alpha * 255.0).max(1.0) as u8]);
    }
    for row in px.chunks_exact_mut(stride) {
        row.copy_from_slice(&fade);
    }
    let left = x0.round() as usize;
    let top = y0.round() as usize;
    let width = (x1.round() as usize - left).min(w as usize - left);
    let height = (y1.round() as usize - top).min(h as usize - top);
    type CardCache = ((usize, usize, u32, u32), Vec<u8>);
    static CACHE: std::sync::Mutex<Option<CardCache>> = std::sync::Mutex::new(None);
    let key = (width, height, geo.k.to_bits(), see.to_bits());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_none_or(|(old, _)| *old != key) {
        let mut bytes = vec![0; width * height * 4];
        let bounds = (0.0, 0.0, width as f32, height as f32);
        paint_background(&mut bytes, width, height, geo, bounds, see, paint_threads());
        *cache = Some((key, bytes));
    }
    if let Some((_, bytes)) = cache.as_ref() {
        for (i, row) in bytes.chunks_exact(width * 4).enumerate() {
            let start = (top + i) * stride + left * 4;
            let dst = &mut px[start..start + row.len()];
            dst.copy_from_slice(row);
            for x in (0..width).take(geo.s(27.0).ceil() as usize) {
                for j in [x, width - 1 - x] {
                    let at = j * 4;
                    if dst[at..at + 3] == [VEIL.2, VEIL.1, VEIL.0] {
                        dst[at + 3] = fade[(left + j) * 4 + 3];
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_background(
    px: &mut [u8],
    w: usize,
    h: usize,
    geo: Geo,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    see: f32,
    threads: usize,
) {
    if w == 0 || h == 0 {
        return;
    }
    let threads = threads.clamp(1, h);
    let veil_a = 0.45 * (1.0 - see);
    let card_a = (1.0 - see).max(0.2);
    let glow_a = (geo.x(360.0), geo.y(120.0));
    let glow_b = (geo.x(1640.0), geo.y(980.0));
    let reach = geo.s(760.0);
    let (top, height) = (y0, y1 - y0);
    let r = geo.s(26.0);
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
    let qx: Vec<f32> = (0..w).map(|x| ((x as f32 + 0.5) - cx).abs() - hx).collect();
    let dxa: Vec<f32> = (0..w).map(|x| x as f32 + 0.5 - glow_a.0).collect();
    let dxb: Vec<f32> = (0..w).map(|x| x as f32 + 0.5 - glow_b.0).collect();
    let in_x = |x: usize| {
        let fx = x as f32 + 0.5;
        fx > x0 - 1.0 && fx < x1 + 1.0
    };
    let first_x = (0..w).find(|&x| in_x(x)).unwrap_or(w);
    let last_x = (first_x..w).rev().find(|&x| in_x(x)).map_or(first_x, |x| x + 1);
    let in_y = |y: usize| {
        let fy = y as f32 + 0.5;
        fy > y0 - 1.0 && fy < y1 + 1.0
    };
    let first_y = (0..h).find(|&y| in_y(y)).unwrap_or(h);
    let last_y = (first_y..h).rev().find(|&y| in_y(y)).map_or(first_y, |y| y + 1);
    let reach_hi = reach * 1.001;
    let ctx = Bg {
        w,
        top,
        height,
        r,
        cy,
        hy,
        glow_a,
        glow_b,
        reach,
        reach_hi2: reach_hi * reach_hi,
        veil_a,
        card_a,
        veil_px: [
            VEIL.2,
            VEIL.1,
            VEIL.0,
            (veil_a * 255.0).round().clamp(1.0, 255.0) as u8,
        ],
        first_x,
        last_x,
        first_y,
        last_y,
        qx: &qx,
        dxa: &dxa,
        dxb: &dxb,
    };
    let row_bytes = w * 4;
    if threads <= 1 {
        background_rows(px, 0, h, &ctx);
    } else {
        let chunk = h.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (index, chunk_px) in px.chunks_mut(chunk * row_bytes).enumerate() {
                let row0 = index * chunk;
                let rows = chunk_px.len() / row_bytes;
                let ctx = &ctx;
                scope.spawn(move || background_rows(chunk_px, row0, rows, ctx));
            }
        });
    }
}

fn background_rows(px: &mut [u8], row0: usize, rows: usize, b: &Bg<'_>) {
    let row_bytes = b.w * 4;
    for ly in 0..rows {
        let y = row0 + ly;
        let row = &mut px[ly * row_bytes..(ly + 1) * row_bytes];
        if y < b.first_y || y >= b.last_y {
            fill_pattern(row, b.veil_px);
            continue;
        }
        let fy = y as f32 + 0.5;
        let qy = (fy - b.cy).abs() - b.hy;
        let ypos = qy.max(0.0);
        let dy_a = fy - b.glow_a.1;
        let dy_b = fy - b.glow_b.1;
        let dy_a2 = dy_a * dy_a;
        let dy_b2 = dy_b * dy_b;
        let base = mix_rgb(NIGHT_TOP, NIGHT_LOW, ((fy - b.top) / b.height).clamp(0.0, 1.0));
        let (left_end, right_start) = (b.first_x * 4, b.last_x * 4);
        fill_pattern(&mut row[..left_end], b.veil_px);
        fill_pattern(&mut row[right_start..], b.veil_px);
        for x in b.first_x..b.last_x {
            let qx = b.qx[x];
            let xpos = qx.max(0.0);
            let q = if xpos == 0.0 || ypos == 0.0 { xpos + ypos } else { xpos.hypot(ypos) };
            let d = q + qx.max(qy).min(0.0) - b.r;
            let cover = (0.5 - d).clamp(0.0, 1.0);
            let dst = &mut row[x * 4..x * 4 + 4];
            if cover > 0.0 {
                let dx_a = b.dxa[x];
                let ga = if dx_a * dx_a + dy_a2 > b.reach_hi2 {
                    0.0
                } else {
                    (1.0 - dx_a.hypot(dy_a) / b.reach).max(0.0).powi(2) * 0.18
                };
                let dx_b = b.dxb[x];
                let gb = if dx_b * dx_b + dy_b2 > b.reach_hi2 {
                    0.0
                } else {
                    (1.0 - dx_b.hypot(dy_b) / b.reach).max(0.0).powi(2) * 0.16
                };
                let inner = if ga == 0.0 { base } else { mix_rgb(base, TEAL, ga) };
                let col = if gb == 0.0 { inner } else { mix_rgb(inner, VIOLET, gb) };
                let col = mix_rgb(VEIL, col, cover);
                let a = b.veil_a + (b.card_a - b.veil_a) * cover;
                dst.copy_from_slice(&[
                    col.2,
                    col.1,
                    col.0,
                    (a * 255.0).round().clamp(1.0, 255.0) as u8,
                ]);
            } else {
                dst.copy_from_slice(&b.veil_px);
            }
        }
    }
}

fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    if w < 64 || h < 36 {
        return None;
    }
    let mut c = Canvas::new(w, h, v.chinese)?;
    let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    let geo = Geo { k, ox: 0.0, oy: (h as f32 - 1080.0 * k) / 2.0, text: v.text };
    let see = f32::from(v.see) / 100.0;
    let card_box = (0.0, 0.0, w as f32, h as f32);
    let card = rounded(0.0, 0.0, w as f32, h as f32, 0.0);
    let help_box = (geo.x(1050.0), geo.y(205.0), geo.x(1640.0), geo.y(930.0));
    background(&mut c, w, h, geo, help_box, see);
    edge(&mut c, help_box, geo.s(26.0), geo.s(1.0), EDGE, 0.7);
    let side = geo.s(66.0).round() as usize;
    let pixels = c.px();
    for y in 0..side {
        for x in 0..side {
            let color = (255, 255, 255);
            Canvas::put(pixels, w as i32, h as i32, geo.x(64.0) as i32 + x as i32,
                geo.y(44.0) as i32 + y as i32, color, leila_gpu::overlay::leila_mark(x, y, side), true);
        }
    }
    c.text(geo.x(148.0), geo.y(79.0), "L E I L A", (TITLE_FACE, geo.s(24.0) as u32, 600), TEXT);
    let label_font = (BODY_FACE, geo.px(22.0), 400);
    let label_strong = (TITLE_FACE, geo.px(22.0), 600);
    let head_font = (TITLE_FACE, geo.px(16.0), 700);
    let help_font = (BODY_FACE, geo.px(21.0), 400);
    let help_strong = (TITLE_FACE, geo.px(21.0), 600);

    let (top, bottom): (f32, f32) = (270.0, 940.0);
    let (lx0, lx1): (f32, f32) = (78.0, 958.0);
    let (row_h, head_h, head_gap) = (60.0, 44.0, 14.0);
    let tab_font = (TITLE_FACE, geo.px(17.0), 600);
    let slots = v.tabs.len().clamp(1, 11);
    let start = v.tab.saturating_sub(slots / 2).min(v.tabs.len().saturating_sub(slots));
    let step = 1090.0 / slots as f32;
    for (x, key) in [(284.0, "LB"), (1444.0, "RB")] {
        let bounds = (geo.x(x), geo.y(62.0), geo.x(x + 44.0), geo.y(92.0));
        edge(&mut c, bounds, geo.s(15.0), geo.s(1.2), SOFT, 0.9);
        c.text(geo.x(x + 12.0), geo.y(77.0), key, (TITLE_FACE, geo.s(15.0) as u32, 600), TEXT);
    }
    for (i, name) in v.tabs.iter().enumerate().skip(start).take(slots) {
        let name = c.fitted(name, tab_font, geo.s(step - 8.0));
        let width = c.width(&name, tab_font);
        let x = geo.x(340.0 + ((i - start) as f32 + 0.5) * step) - width / 2.0;
        c.text(x, geo.y(78.0), &name, tab_font, if i == v.tab { TEXT } else { SOFT });
        if i == v.tab {
            aurora_bar(&mut c, x, geo.y(99.0), x + width, geo.y(102.0));
        }
    }
    let title_font = (TITLE_FACE, geo.px(60.0), 600);
    let title = c.fitted(&v.title, title_font, geo.s(862.0));
    c.text(geo.x(90.0), geo.y(178.0), &title, title_font, TEXT);
    let summary = if leila_core::i18n::language().starts_with("en") {
        match v.changed.len() {
            1 => "1 setting changed from the default".to_owned(),
            n => format!("{n} settings changed from the default"),
        }
    } else {
        format!("{}  ·  {}", v.words.options, v.lines.iter().filter(|l| matches!(l, Line::Row { .. })).count())
    };
    c.text(geo.x(90.0), geo.y(242.0), &summary, help_font, SOFT);
    let mut ys: Vec<(f32, f32)> = Vec::with_capacity(v.lines.len());
    let mut y = top;
    for (i, l) in v.lines.iter().enumerate() {
        let tall = if matches!(l, Line::Heading(_)) {
            if i > 0 {
                y += head_gap;
            }
            head_h
        } else {
            row_h
        };
        ys.push((y, y + tall));
        y += tall;
    }
    let content_end = y;
    let mut scroll: f32 = 0.0;
    if let Some(&(_, end)) = ys.get(v.picked) {
        let at = v.picked;
        let first = if at > 0 && matches!(v.lines[at - 1], Line::Heading(_)) { at - 1 } else { at };
        if end > bottom {
            scroll = end - bottom;
        }
        if ys[first].0 - scroll < top {
            scroll = ys[first].0 - top;
        }
    }
    scroll = scroll.clamp(0.0, (content_end - bottom).max(0.0));
    let yes_no = (t("menu.choice.on"), t("menu.choice.off"));
    for (i, (l, &(y0, y1))) in v.lines.iter().zip(&ys).enumerate() {
        let (y0, y1) = (y0 - scroll, y1 - scroll);
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            continue;
        }
        if matches!(l, Line::Heading(_)) && ys.get(i + 1).is_some_and(|&(_, next)| next - scroll > bottom + 0.5) {
            continue;
        }
        let mid = geo.y((y0 + y1) / 2.0);
        match l {
            Line::Heading(title) => {
                let hy = geo.y(y1 - 14.0);
                c.text(geo.x(lx0 + 8.0), hy, title, head_font, TEAL);
                let hw = c.width(title, head_font);
                let lx = geo.x(lx0 + 8.0) + hw + geo.s(14.0);
                if lx < geo.x(lx1) {
                    c.rect(lx, hy, geo.x(lx1), hy + geo.s(1.0).max(1.0), RULE, 1.0, true);
                }
            }
            Line::Row { label, value, values, control, dim, pending } => {
                let picked = i == v.picked;
                if picked {
                    let radius = geo.s(12.0);
                    let (left, right) = (geo.x(lx0), geo.x(lx1));
                    for y in geo.y(y0).round() as i32..geo.y(y1).round() as i32 {
                        let dy = ((y as f32 + 0.5 - mid).abs() - geo.s(30.0) + radius).max(0.0);
                        let inset = radius - (radius * radius - dy * dy).max(0.0).sqrt();
                        let split = (left + (right - left) * 0.6).round();
                        c.gradient(left + inset, y as f32, split, y as f32 + 1.0, TEAL, BLUE);
                        c.gradient(split, y as f32, right - inset, y as f32 + 1.0, BLUE, VIOLET);
                    }
                }
                let f = if picked { label_strong } else { label_font };
                let ink = if picked { PANEL } else if *dim { DIM } else { TEXT };
                let label = c.fitted(label, f, geo.s(432.0));
                c.text(geo.x(lx0 + 20.0), mid, &label, f, ink);
                let mut label_end = geo.x(lx0 + 20.0) + c.width(&label, f);
                if v.changed.contains(&i) {
                    c.disc(label_end + geo.s(16.0), mid, geo.s(4.0), if picked { PANEL } else { TEAL });
                    label_end += geo.s(26.0);
                }
                if *pending {
                    let x = label_end + geo.s(12.0);
                    c.capsule(x, mid - geo.s(11.0), geo.s(88.0), geo.s(22.0), AMBER);
                    c.text(x + geo.s(10.0), mid, "RESTART", (TITLE_FACE, geo.s(14.0) as u32, 600), PANEL);
                    label_end += geo.s(110.0);
                }
                draw_control(&mut c, geo, *control, value, values, mid, geo.x(lx1 - 18.0), picked, *dim, label_font, label_end, yes_no);
            }
        }
    }
    let total = content_end - top;
    if total > bottom - top + 0.5 {
        let (bx0, bx1) = (geo.x(967.0), geo.x(970.0));
        c.rect(bx0, geo.y(top), bx1, geo.y(bottom), RULE, 1.0, true);
        let shown = (bottom - top) / total;
        let t0 = top + (bottom - top) * (scroll / total);
        let t1 = (t0 + (bottom - top) * shown).min(bottom);
        c.rect(bx0, geo.y(t0), bx1, geo.y(t1), BLUE, 0.9, true);
    }

    let (hx0, hx1): (f32, f32) = (1082.0, 1608.0);
    let room = geo.s(hx1 - hx0);
    let mut hy = 248.0;
    if let Some(Line::Heading(text)) = v.lines.iter().take(v.picked).rev().find(|l| matches!(l, Line::Heading(_))) {
        let section = c.fitted(text, head_font, room);
        c.text(geo.x(hx0), geo.y(hy), &section, head_font, TEAL);
    }
    hy += 54.0;
    let heading = (TITLE_FACE, geo.px(34.0), 600);
    for line in c.wrap(&v.help_title, heading, room).into_iter().take(3) {
        c.text(geo.x(hx0), geo.y(hy), &line, heading, TEXT);
        hy += 48.0;
    }
    hy += 12.0;
    let step = 30.0 * v.text;
    let option_end = if v.notes.is_empty() { 905.0 } else { 805.0 };
    for l in c.wrap(&v.help_text, help_font, room) {
        if hy > option_end - 110.0 {
            break;
        }
        c.text(geo.x(hx0), geo.y(hy), &l, help_font, SOFT);
        hy += step;
    }
    if v.options.len() > 1 {
        hy += 16.0;
        c.text(geo.x(hx0), geo.y(hy), &upper(&v.words.options, v.chinese), head_font, DIM);
        hy += 36.0;
        let visible = ((option_end - hy) / 36.0).max(0.0) as usize + 1;
        let active = v.choosing.or_else(|| v.options.iter().position(|o| o.1)).unwrap_or(0);
        let start = active.saturating_sub(visible / 2).min(v.options.len().saturating_sub(visible));
        for (n, (o, current)) in v.options.iter().enumerate().skip(start) {
            if hy > option_end {
                break;
            }
            if v.choosing == Some(n) {
                panel(&mut c, (geo.x(hx0 - 10.0), geo.y(hy - 17.0), geo.x(hx1 + 10.0), geo.y(hy + 17.0)), geo.s(8.0), PICKED, 1.0);
            }
            let (cx, cy) = (geo.x(hx0 + 9.0), geo.y(hy));
            let out = v.barred.contains(&n);
            c.ring(cx, cy, geo.s(7.0), geo.s(1.8), if *current { TEAL } else { DIM });
            if *current {
                c.disc(cx, cy, geo.s(3.6), TEAL);
            }
            let o = c.fitted(o, help_font, room - geo.s(30.0));
            c.text(geo.x(hx0 + 28.0), cy, &o, if *current { help_strong } else { help_font }, if *current { TEXT } else if out { DIM } else { SOFT });
            hy += 36.0;
        }
    }
    if !v.notes.is_empty() {
        hy += 14.0;
        for note in &v.notes {
            let (warn, plain) = note.split_once('\t').unwrap_or((note.as_str(), ""));
            for (part, ink) in [(warn, AMBER), (plain, SOFT)] {
                for l in c.wrap(part, help_font, room) {
                    if hy > 904.0 {
                        break;
                    }
                    c.text(geo.x(hx0), geo.y(hy), &l, help_font, ink);
                    hy += step;
                }
            }
        }
    }

    let foot_mid = geo.y(1020.0);
    let mut right = w as f32 - geo.s(90.0);
    for (word, key) in v.words.buttons.iter().rev() {
        let label = c.fitted(word, (BODY_FACE, geo.px(20.0), 400), geo.s(185.0));
        right = keycap(&mut c, geo, right, foot_mid, &label, *key, v.pad) - geo.s(26.0);
    }
    if let Some(note) = &v.foot_note {
        let f = (BODY_FACE, geo.px(20.0), 400);
        let room = (right - geo.x(218.0)).max(0.0);
        let note = c.fitted(note, f, room);
        c.disc(geo.x(194.0), foot_mid, geo.s(3.5), AMBER);
        c.text(geo.x(206.0), foot_mid, &note, f, AMBER);
    }

    if v.ask_reset {
        c.shape(card_box, VEIL, 0.72, true, card);
        let d = (geo.x(590.0), geo.y(380.0), geo.x(1330.0), geo.y(700.0));
        panel(&mut c, d, geo.s(20.0), NIGHT_TOP, 1.0);
        edge(&mut c, d, geo.s(20.0), geo.s(1.5).max(1.0), EDGE, 1.0);
        aurora_bar(&mut c, geo.x(630.0), geo.y(384.0), geo.x(1290.0), geo.y(384.0) + geo.s(3.0));
        let big = (TITLE_FACE, geo.px(32.0), 600);
        let mut yy = 440.0;
        for l in c.wrap(&v.words.reset_title, big, geo.s(660.0)) {
            c.text(geo.x(630.0), geo.y(yy), &l, big, TEXT);
            yy += 42.0;
        }
        yy += 8.0;
        for l in c.wrap(&v.words.reset_text, help_font, geo.s(660.0)) {
            if yy > 620.0 {
                break;
            }
            c.text(geo.x(630.0), geo.y(yy), &l, help_font, SOFT);
            yy += 30.0;
        }
        let bm = geo.y(658.0);
        let r = keycap(&mut c, geo, geo.x(1290.0), bm, &v.words.no, 'B', v.pad) - geo.s(26.0);
        keycap(&mut c, geo, r, bm, &v.words.yes, 'A', v.pad);
    }
    Some((w, h, c.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untested_tabs() {
        assert_eq!(untested_tab("shadow_soft_shadows"), 1);
        assert_eq!(untested_tab("rt_local_shadows"), 1);
        assert_eq!(untested_tab("water_quality"), 3);
        assert_eq!(untested_tab("texture_distance_hd_models"), 2);
        assert_eq!(untested_tab("object_detail_distance"), 2);
        assert_eq!(untested_tab("draw_scale"), 2);
        assert_eq!(untested_tab("crowd_density"), 0);
        assert_eq!(untested_tab("traffic_density"), 0);
        assert_eq!(untested_tab("lighting_quality"), 0);
    }

    #[test]
    fn a_locked_row_says_where_it_was_chosen() {
        let other = || "other".to_owned();
        assert_eq!(locked("upscaler", true, true, other), t("look.start.launcher"));
        assert_eq!(locked("ray_reconstruction", true, true, other), t("look.start.kept_off"));
        assert_eq!(locked("ray_reconstruction", false, true, other), t("look.start.launcher"));
        assert_eq!(locked("ray_reconstruction", true, false, other), "other");
    }

    #[test]
    fn every_picture_start_option_has_one_row() {
        let layout = LAYOUT.iter().flat_map(|(_, sections)| sections.iter()).flat_map(|(_, keys)| keys.iter());
        let extras = EXTRA_ROWS.iter().flat_map(|sections| sections.iter()).flat_map(|(_, keys)| keys.iter());
        let rows: Vec<&str> = layout.filter_map(|k| k.strip_prefix('+')).chain(extras.copied()).collect();
        for key in super::super::extra::PICTURE {
            assert_eq!(rows.iter().filter(|r| *r == key).count(), 1, "{key}");
        }
    }

    #[test]
    fn every_option_has_a_row_and_is_in_the_shared_list() {
        use leila_game::settings::SETTINGS;
        let opt = |def| super::super::Opt { def, wanted: None, running: None, queued: None, kept: false, title: None, env: None, host: None };
        let s = State {
            path: std::path::PathBuf::new(),
            file: super::super::file::File::parse(""),
            opts: SETTINGS.iter().map(opt).collect(),
            menu: super::super::menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let items: Vec<Item> = tabs(&s).iter().flat_map(rows).collect();
        let count = |wanted: Item| items.iter().filter(|i| **i == wanted).count();
        let mut list = Vec::new();
        for (o, def) in SETTINGS.iter().enumerate() {
            assert_eq!(count(Item::Opt(o)), 1, "{} has no row", def.key);
            list.push(format!("setting {}", def.key));
        }
        for (i, start) in super::super::extra::STARTS.iter().enumerate() {
            assert_eq!(count(Item::Start(i)), 1, "{} has no row", start.key);
            list.push(format!("start {}", start.key));
        }
        list.sort();
        let shared: Vec<&str> = include_str!("../../../testdata/menu-options.txt").lines().collect();
        assert_eq!(list, shared);
    }

    #[test]
    fn the_upscaler_mode_size_is_the_one_the_upscaler_gets() {
        assert_eq!(upscaler_size((1920, 1080), 1.0), (1920, 1072));
        assert_eq!(upscaler_size((1920, 1080), 0.5), (960, 544));
        assert_eq!(upscaler_size((1920, 1080), 0.77), (1472, 832));
        assert_eq!(upscaler_size((1920, 1080), 2.0 / 3.0), (1280, 720));
        assert_eq!(upscaler_size((5120, 1440), 1.0), (4096, 1152));
        assert_eq!(upscaler_size((3840, 2160), 1.0), (3840, 2160));
    }

    #[test]
    fn controls_tab_includes_keyboard_driving_toggle() {
        let controls = LAYOUT
            .iter()
            .find(|(tab, _)| *tab == "look.tab.controls")
            .expect("controls tab");
        assert!(
            controls
                .1
                .iter()
                .any(|(_, items)| items.contains(&"*keyboard_driving"))
        );
    }

    fn bare_state() -> State {
        State {
            path: std::env::temp_dir().join(format!("leila-look-quit-{}", std::process::id())).join("settings.ini"),
            file: super::super::file::File::parse(""),
            opts: Vec::new(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        }
    }

    #[test]
    fn display_starts_with_a_single_counter_switch() {
        let layout = tabs(&bare_state());
        let display = layout.iter().find(|t| t.name == "look.tab.display").unwrap();
        let item = Item::Start(super::super::extra::start("panel_shown").unwrap());
        assert_eq!(rows(display)[0], item);
        assert_eq!(layout.iter().flat_map(rows).filter(|i| *i == item).count(), 1);
        let mode = Item::Start(super::super::extra::start("panel_view").unwrap());
        assert_eq!(rows(display).get(1), Some(&mode));
    }

    #[test]
    fn quit_is_the_last_row_of_the_menu_section_after_restart() {
        let tabs = tabs(&bare_state());
        let display = tabs.iter().find(|t| t.name == "look.tab.display").expect("display tab");
        let items = &display.sections.iter().find(|s| s.title == "look.section.menu").expect("menu section").items;
        assert_eq!(items[items.len() - 2..], [Item::Restart, Item::Quit]);
    }

    #[test]
    fn quit_asks_first_and_quits_on_the_next_enter() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut s = bare_state();
        let tabs = tabs(&s);
        let tab = tabs.iter().position(|t| t.name == "look.tab.display").expect("display tab");
        let row = rows(&tabs[tab]).iter().position(|&i| i == Item::Quit).expect("quit row");
        s.menu.look.tab = tab;
        s.menu.look.row = vec![0; tabs.len()];
        s.menu.look.row[tab] = row;
        let asked = || Some(t("look.quit.again").to_owned());
        act_on(&mut s, CONFIRM);
        assert_eq!(s.menu.note, asked());
        assert!(!super::super::extra::QUIT_ASKED.load(SeqCst));
        act_on(&mut s, DOWN);
        act_on(&mut s, UP);
        assert_eq!(s.menu.look.row[tab], row);
        assert_eq!(s.menu.note, None);
        act_on(&mut s, CONFIRM);
        assert_eq!(s.menu.note, asked(), "asks again after being disarmed");
        assert!(!super::super::extra::QUIT_ASKED.load(SeqCst));
        act_on(&mut s, CONFIRM);
        assert!(super::super::extra::QUIT_ASKED.load(SeqCst));
    }

    fn sample(ask_reset: bool) -> View {
        let row = |label: &str, control| Line::Row {
            label: label.into(),
            value: "b".into(),
            values: vec!["a".into(), "b".into()],
            control,
            dim: false,
            pending: true,
        };
        View {
            chinese: false,
            title: "LEILA SETTINGS".into(),
            changed: vec![1],
            tabs: (0..7).map(|i| format!("TAB NUMBER {i}")).collect(),
            tab: 5,
            lines: vec![Line::Heading("H".into()), row("one", Control::Choice), row("two", Control::Switch(true))],
            picked: 1,
            help_title: "T".into(),
            help_text: "some help text that wraps".into(),
            options: vec![("a".into(), true), ("b".into(), false)],
            barred: vec![1],
            choosing: None,
            notes: vec!["note\tplain".into()],
            foot_note: Some("pending".into()),
            pad: false,
            ask_reset,
            see: 20,
            text: 1.0,
            words: Words {
                options: "Options".into(),
                buttons: [('Y', "RESET ALL"), ('X', "RESET"), ('T', "TAB"), ('A', "SELECT"), ('B', "BACK")].map(|(k, w)| (w.to_owned(), k)),
                reset_title: "RESET?".into(),
                reset_text: "text".into(),
                yes: "YES".into(),
                no: "NO".into(),
            },
        }
    }

    #[test]
    fn plum_layout_scales_to_wide_outputs() {
        for (w, h) in [(1920, 1080), (3440, 1440)] {
            let mut v = sample(false);
            v.tabs.resize(11, "LONG LOCALIZED SECTION NAME".into());
            let (_, _, px) = paint(&v, w, h).unwrap();
            let at = |x: u32, y: u32| px[((y * h / 1080) * w + x * h / 1080) as usize];
            assert!(at(90, 344)[0] > 220);
            assert!(at(10, 400)[3] > at(1800, 400)[3]);
        }
    }

    #[test]
    fn paints() {
        for ask in [false, true] {
            let (w, h, px) = paint(&sample(ask), 1280, 720).expect("painted");
            assert_eq!(px.len(), (w * h) as usize);
            assert!(px.iter().any(|p| p[3] == 255));
        }
        let (_, _, px) = paint(&sample(false), 1280, 720).unwrap();
        assert!(px.iter().any(|p| p[3] > 0 && p[3] < 255));
    }

    #[test]
    #[ignore = "writes a picture; run with LEILA_MENU_SHOT"]
    fn look_picture() {
        let Some(path) = std::env::var_os("LEILA_MENU_SHOT") else { return };
        let (w, h, px) = paint(&sample(false), 1920, 1080).unwrap();
        let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
        for p in px {
            ppm.extend_from_slice(&p[..3]);
        }
        std::fs::write(path, ppm).unwrap();
    }

    fn reference_rgba(px: &[u8]) -> Vec<[u8; 4]> {
        px.chunks_exact(4)
            .map(|p| [p[2], p[1], p[0], if p[3] == 0 { 255 } else { p[3] }])
            .collect()
    }

    #[test]
    fn to_rgba_matches_the_byte_conversion() {
        let src: Vec<u8> = (0..1032u32).map(|i| (i.wrapping_mul(37) % 251) as u8).collect();
        for len in [0usize, 4, 12, 28, 30, 32, 36, 64, 100, 1024] {
            for off in 0..4 {
                let slice = &src[off..off + len];
                assert_eq!(to_rgba(slice), reference_rgba(slice), "len {len} off {off}");
            }
        }
        assert_eq!(
            to_rgba(&[1, 2, 3, 0, 4, 5, 6, 204, 7, 8, 9, 255]),
            vec![[3u8, 2, 1, 255], [6, 5, 4, 204], [9, 8, 7, 255]]
        );
    }

    #[test]
    fn rounded_without_sqrt_is_bit_identical_to_hypot() {
        let old = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
            let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
            move |px: f32, py: f32| {
                let (qx, qy) = ((px - cx).abs() - hx, (py - cy).abs() - hy);
                qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
            }
        };
        for &(x0, y0, x1, y1, r) in &[
            (-10.0, -5.0, 50.0, 30.0, 4.0),
            (150.0, 96.0, 1770.0, 984.0, 26.0),
            (0.0, 0.0, 0.0, 0.0, 0.0),
            (10.3, 20.7, 11.1, 21.2, 0.4),
        ] {
            let fast = rounded(x0, y0, x1, y1, r);
            let reference = old(x0, y0, x1, y1, r);
            let (lo_x, hi_x, lo_y, hi_y) = (x0 - 2.0, x1 + 2.0, y0 - 2.0, y1 + 2.0);
            for iy in 0..25 {
                for ix in 0..25 {
                    let fx = lo_x + (hi_x - lo_x) * (ix as f32 + 0.5) / 25.0;
                    let fy = lo_y + (hi_y - lo_y) * (iy as f32 + 0.5) / 25.0;
                    assert_eq!(
                        fast(fx, fy).to_bits(),
                        reference(fx, fy).to_bits(),
                        "{x0},{y0},{x1},{y1} at {fx},{fy}"
                    );
                }
            }
        }
    }

    #[test]
    fn rect_fills_as_each_pixel_put() {
        let (w, h) = (40, 24);
        let rects = [
            (0.0, 0.0, 40.0, 24.0, 1.0),
            (2.3, 1.6, 30.7, 20.2, 1.0),
            (-5.5, 3.0, 12.25, 9.75, 1.0),
            (4.0, 4.0, 4.6, 30.0, 1.0),
            (1.5, 2.5, 38.5, 21.5, 0.6),
            (10.0, 10.0, 20.0, 12.0, 1.7),
        ];
        let rgb = PICKED;
        for solid in [false, true] {
            for (x0, y0, x1, y1, a) in rects {
                let start: Vec<u8> = (0..w * h * 4).map(|i| (i * 37 % 251) as u8).collect();
                let mut c = Canvas::new(w as u32, h as u32, false).unwrap();
                c.px().copy_from_slice(&start);
                c.rect(x0, y0, x1, y1, rgb, a, solid);
                let mut want = start.clone();
                for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
                    let cy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).clamp(0.0, 1.0);
                    for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
                        let cx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).clamp(0.0, 1.0);
                        let (a, i) = ((a * cx * cy).min(1.0), ((y * w + x) * 4) as usize);
                        if a <= 0.0 {
                            continue;
                        }
                        let p = &mut want[i..i + 4];
                        (p[0], p[1], p[2]) = (mix(p[0], rgb.2, a), mix(p[1], rgb.1, a), mix(p[2], rgb.0, a));
                        if solid {
                            let old = if p[3] == 0 { 255.0 } else { f32::from(p[3]) };
                            p[3] = (old + (255.0 - old) * a).round().clamp(1.0, 255.0) as u8;
                        }
                    }
                }
                assert!(c.px() == want.as_slice(), "rect {x0},{y0} to {x1},{y1} at {a}, solid {solid}");
            }
        }
    }

    #[test]
    fn finish_gives_rgba_with_gdi_letters_solid() {
        let mut c = Canvas::new(3, 1, false).unwrap();
        c.px().copy_from_slice(&[1, 2, 3, 0, 10, 20, 30, 204, 7, 8, 9, 255]);
        assert_eq!(c.finish(), vec![[3u8, 2, 1, 255], [30, 20, 10, 204], [9, 8, 7, 255]]);
    }

    fn reference_background(
        w: u32,
        h: u32,
        geo: Geo,
        card_box: (f32, f32, f32, f32),
        see: f32,
    ) -> Vec<u8> {
        let (x0, y0, x1, y1) = card_box;
        let r = geo.s(26.0);
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
        let card = move |fx: f32, fy: f32| {
            let (qx, qy) = ((fx - cx).abs() - hx, (fy - cy).abs() - hy);
            qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
        };
        let veil_a = 0.45 * (1.0 - see);
        let card_a = (1.0 - see).max(0.2);
        let glow_a = (geo.x(360.0), geo.y(120.0));
        let glow_b = (geo.x(1640.0), geo.y(980.0));
        let reach = geo.s(760.0);
        let (top, height) = (y0, y1 - y0);
        let mut px = vec![0u8; (w as usize * h as usize * 4) as usize];
        for y in 0..h as usize {
            let fy = y as f32 + 0.5;
            let base = mix_rgb(NIGHT_TOP, NIGHT_LOW, ((fy - top) / height).clamp(0.0, 1.0));
            for x in 0..w as usize {
                let fx = x as f32 + 0.5;
                let cover = (0.5 - card(fx, fy)).clamp(0.0, 1.0);
                let (col, a) = if cover > 0.0 {
                    let ga = (1.0 - (fx - glow_a.0).hypot(fy - glow_a.1) / reach).max(0.0).powi(2) * 0.18;
                    let gb = (1.0 - (fx - glow_b.0).hypot(fy - glow_b.1) / reach).max(0.0).powi(2) * 0.16;
                    let col = mix_rgb(mix_rgb(base, TEAL, ga), VIOLET, gb);
                    (mix_rgb(VEIL, col, cover), veil_a + (card_a - veil_a) * cover)
                } else {
                    (VEIL, veil_a)
                };
                let i = (y * w as usize + x) * 4;
                px[i..i + 4].copy_from_slice(&[
                    col.2,
                    col.1,
                    col.0,
                    (a * 255.0).round().clamp(1.0, 255.0) as u8,
                ]);
            }
        }
        px
    }

    #[test]
    fn background_matches_the_per_pixel_loop() {
        for (w, h) in [(64u32, 36u32), (97, 55), (160, 90)] {
            let k = (w as f32 / 1920.0).min(h as f32 / 1080.0);
            let geo = Geo {
                k,
                ox: 0.0,
                oy: (h as f32 - 1080.0 * k) / 2.0,
                text: 1.0,
            };
            let card_box = (geo.x(150.0), geo.y(96.0), geo.x(1770.0), geo.y(984.0));
            for see in [0.0f32, 0.2, 0.8] {
                let want = reference_background(w, h, geo, card_box, see);
                for threads in [1usize, 2, 4] {
                    let mut got = vec![0u8; w as usize * h as usize * 4];
                    paint_background(&mut got, w as usize, h as usize, geo, card_box, see, threads);
                    assert!(got == want, "{w}x{h} see {see} threads {threads}");
                }
            }
        }
    }

    #[test]
    fn paint_threads_parsing_defaults_off_and_clamps() {
        assert_eq!(parse_paint_threads(None, 16), 1);
        for off in ["", "  ", "0", "off", "junk"] {
            assert_eq!(parse_paint_threads(Some(off), 16), 1, "{off:?}");
        }
        for n in 1usize..=32 {
            assert_eq!(parse_paint_threads(Some(&n.to_string()), 16), n);
        }
        assert_eq!(parse_paint_threads(Some("99"), 16), 32);
        assert_eq!(parse_paint_threads(Some(" AUTO "), 16), 8);
        assert_eq!(parse_paint_threads(Some("auto"), 4), 4);
        assert_eq!(parse_paint_threads(Some("auto"), 1), 1);
    }
}
