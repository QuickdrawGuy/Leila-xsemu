use crate::{config::Options, engine_ini, launch, picture, system::Specs};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Run {
    pub upscaler: &'static str,
    pub nvidia: bool,
    pub kind: &'static str,
    pub times: Option<u32>,
    pub nvidia_timing: bool,
    pub instead: Option<&'static str>,
}

impl Run {
    pub fn of(cfg: &crate::config::Config, specs: &Specs) -> Self {
        let mode = launch::mode(cfg, specs);
        Self {
            upscaler: mode.up,
            nvidia: specs.gpu.as_ref().is_some_and(|g| g.vendor == "NVIDIA"),
            kind: mode.kind,
            times: mode.times,
            nvidia_timing: launch::nvidia_timing(cfg, specs),
            instead: (mode.kind == "fsr" && (cfg.options.frame_gen == "dlss" || matches!(mode.why, Some("card" | "windows" | "ditto")))).then_some("fsr"),
        }
    }

    fn backend(&self) -> &'static str {
        match self.kind {
            "dlss" if self.nvidia_timing => "streamline",
            _ => "ngx",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Menu,
    Settings,
}

enum Kind {
    Extras(&'static [(&'static str, &'static [&'static str])]),
    Fix(&'static str),
    Own(fn(&Options, Option<&Run>) -> Option<String>, fn(&mut Options, &str) -> bool),
}

struct Shared {
    key: &'static str,
    place: Place,
    always: bool,
    kind: Kind,
}

const fn extra(key: &'static str, list: &'static [(&'static str, &'static [&'static str])]) -> Shared {
    Shared { key, place: Place::Menu, always: false, kind: Kind::Extras(list) }
}

const fn fix(key: &'static str, switch: &'static str) -> Shared {
    Shared { key, place: Place::Menu, always: false, kind: Kind::Fix(switch) }
}

const fn own(key: &'static str, place: Place, always: bool, put: fn(&Options, Option<&Run>) -> Option<String>, take: fn(&mut Options, &str) -> bool) -> Shared {
    Shared { key, place, always, kind: Kind::Own(put, take) }
}

const RESOLUTIONS: [(&str, &str); 12] = [
    ("1920x1080", "1080"),
    ("2560x1440", "1440"),
    ("3440x1440", "3440x1440"),
    ("5120x1440", "5120x1440"),
    ("3840x1200", "3840x1200"),
    ("3840x1600", "3840x1600"),
    ("3840x1080", "3840x1080"),
    ("2560x1080", "2560x1080"),
    ("1920x800", "1920x800"),
    ("3840x2160", "4k"),
    ("1664x936", "936"),
    ("1280x720", "720"),
];

const QUALITIES: [(&str, &str); 7] = [
    ("native", "dlaa"),
    ("ultra quality", "ultraquality"),
    ("console", "console"),
    ("quality", "quality"),
    ("balanced", "balanced"),
    ("performance", "performance"),
    ("ultra performance", "ultraperformance"),
];

const LIMITS: [u32; 14] = [20, 30, 40, 45, 60, 72, 90, 100, 120, 144, 165, 180, 240, 300];
const NO_LIMIT: &str = "no limit";
const GAMES_OWN_LIMIT: u32 = 30;
const TEXTURES: [(&str, u32); 5] = [("full", 0), ("full up close", 4), ("1 level down", 1), ("2 levels down", 2), ("auto", 3)];

fn textures(o: &Options) -> u32 {
    match (o.texture_auto, o.texture_near) {
        (true, _) => 3,
        (_, true) => 4,
        _ => o.texture_detail.min(2),
    }
}

fn limit(cap: u32) -> Option<u32> {
    (cap > 0).then(|| LIMITS.into_iter().min_by_key(|n| n.abs_diff(cap)).unwrap_or(cap))
}

fn yes(on: bool) -> String {
    if on { "1".into() } else { String::new() }
}

fn switched(to: &mut bool, value: &str) -> bool {
    *to = value == "1";
    matches!(value, "" | "0" | "1")
}

fn named(list: &[(&str, &str)], value: &str) -> Option<String> {
    list.iter().find(|(theirs, _)| *theirs == value).map(|(_, ours)| ours.to_string())
}

fn set(to: &mut String, value: Option<String>) -> bool {
    let Some(value) = value else { return false };
    *to = value;
    true
}

const CORES: &str = "LEILA_CORES";
const WINDOW_FENCE: &str = "LEILA_WINDOW_FENCE";
const CARD_WAY: &str = "LEILA_CARD_WINDOW";
const NEW_CARD_WAY: &str = "LEILA_HEAP_DIRECT";
const FRAMES: &str = "frame_generation";
const FRAMES_BY: &str = "frame_generator";

fn frame_count(o: &Options) -> String {
    if o.frame_gen == "off" || o.upscaler == "off" {
        return "off".into();
    }
    let most = match o.frame_gen.as_str() {
        "fsr" if o.fsr_multi && o.frame_gen_x == 4 => 4,
        "fsr" | "ditto" => 2,
        "xess" => 4,
        _ => 6,
    };
    format!("{}x", o.frame_gen_x.clamp(2, most))
}

fn frame_kind(value: &str) -> Option<String> {
    match value {
        "" | "dlss" => Some("dlss".into()),
        "fsr" | "xess" | "mvfg" | "ditto" => Some(value.into()),
        _ => None,
    }
}

fn ran_before(row: &Shared, o: &Options, found: &str) -> bool {
    row.key == FRAMES_BY && !found.is_empty() && o.frame_gen == "dlss" && o.frame_pacing == "leila" && matches!(o.upscaler.as_str(), "auto" | "dlss")
}

fn named_as(to: &mut String, value: &str, usual: &str, known: &[&str]) -> bool {
    if value.is_empty() || value == usual {
        *to = usual.into();
        return true;
    }
    set(to, known.contains(&value).then(|| value.into()))
}

fn picked(value: &str, usual: &str) -> Option<String> {
    Some(if value == usual { String::new() } else { value.into() })
}

fn unless(on: bool) -> Option<String> {
    Some(if on { String::new() } else { "0".into() })
}

fn kept(to: &mut bool, value: &str) -> bool {
    *to = value != "0";
    matches!(value, "" | "0" | "1")
}

const SHARED: &[Shared] = &[
    own("hudless", Place::Menu, false, |o, _| unless(o.hudless), |o, v| kept(&mut o.hudless, v)),
    own("fsr_multi", Place::Menu, false, |o, _| Some(yes(o.fsr_multi)), |o, v| switched(&mut o.fsr_multi, v)),
    own("fg_even_steps", Place::Menu, false, |o, _| Some(yes(o.even_steps)), |o, v| switched(&mut o.even_steps, v)),
    own("room_echo", Place::Menu, false, |o, _| unless(o.reverb), |o, v| kept(&mut o.reverb, v)),
    own("mod_menu", Place::Menu, false, |o, _| unless(o.mod_menu), |o, v| kept(&mut o.mod_menu, v)),
    own("keyboard_mouse", Place::Menu, false, |o, _| unless(o.mouse_keyboard), |o, v| kept(&mut o.mouse_keyboard, v)),
    own("skip_intro", Place::Menu, false, |o, _| Some(yes(o.skip_intro)), |o, v| switched(&mut o.skip_intro, v)),
    own("discord", Place::Menu, false, |o, _| Some(yes(o.discord)), |o, v| switched(&mut o.discord, v)),
    own("long_loads", Place::Menu, false, |o, _| Some(yes(o.watchdog_off)), |o, v| switched(&mut o.watchdog_off, v)),
    own("prompts", Place::Menu, false, |o, _| picked(&o.prompts, "auto"), |o, v| named_as(&mut o.prompts, v, "auto", &["xbox", "playstation", "keys"])),
    own("ds_triggers", Place::Menu, false, |o, _| picked(&o.triggers, "auto"), |o, v| named_as(&mut o.triggers, v, "auto", &["0", "1"])),
    own("ds_haptics", Place::Menu, false, |o, _| picked(&o.haptics, "auto"), |o, v| named_as(&mut o.haptics, v, "auto", &["0", "1"])),
    own("touchpad", Place::Menu, false, |o, _| picked(&o.touchpad, "auto"), |o, v| named_as(&mut o.touchpad, v, "auto", &["map", "split", "off"])),
    own(
        "effect_wait",
        Place::Menu,
        false,
        |o, _| Some(if o.pipeline_wait == 0 { String::new() } else { o.pipeline_wait.min(16).to_string() }),
        |o, v| {
            let ms = if v.is_empty() { Some(0) } else { v.parse().ok().filter(|n| *n <= 16) };
            o.pipeline_wait = ms.unwrap_or(o.pipeline_wait);
            ms.is_some()
        },
    ),
    own(
        "processor",
        Place::Menu,
        false,
        |o, _| Some(if o.fixes.get(CORES) == Some(&true) { "together".into() } else { String::new() }),
        |o, v| {
            match v {
                "together" => _ = o.fixes.insert(CORES.into(), true),
                "" | "fast" => _ = o.fixes.remove(CORES),
                _ => return false,
            }
            true
        },
    ),
    extra("sharp_angles", &[("1", &["sharp-angles"])]),
    extra("fast_textures", &[("1", &["fast-textures"])]),
    extra("steady_light", &[("1", &["steady-light"])]),
    extra("leaf_shadows", &[("1", &["leaf-shadows"])]),
    extra("closed_shadows", &[("1", &["closed-shadows"])]),
    extra("hair_shadows", &[("1", &["hair-shadows"])]),
    extra("glass", &[("soft", &["clean-glass", "soft-glass"]), ("clean", &["clean-glass"])]),
    own(
        "window_fence",
        Place::Menu,
        false,
        |o, _| Some(yes(o.fixes.get(WINDOW_FENCE) == Some(&true))),
        |o, v| {
            if v == "1" {
                o.fixes.insert(WINDOW_FENCE.into(), true);
            } else {
                o.fixes.remove(WINDOW_FENCE);
            }
            matches!(v, "" | "0" | "1")
        },
    ),
    extra("rain", &[("1", &["rain"])]),
    extra("weather", &[("seasons", &["seasons"]), ("classic", &["changing-weather"])]),
    extra("clear_particles", &[("1", &["clear-particles"])]),
    extra("menu_edges", &[("1", &["menu-edges"])]),
    extra("single_bars", &[("1", &["single-bars"])]),
    extra("small_text", &[("1", &["small-text"])]),
    fix("memory_back", "LEILA_CARD_ROOM"),
    extra("memory_ease", &[("1", &["memory-ease"])]),
    extra("whole_world", &[("1", &["whole-world"])]),
    fix("depth_of_field", "LEILA_DOF"),
    fix("light_shapes", "LEILA_MESH_LEAN"),
    own(
        "straight_to_card",
        Place::Menu,
        false,
        |o, _| {
            let on = |switch: &str| o.fixes.get(switch) == Some(&true);
            Some(if on(CARD_WAY) { "0" } else if on(NEW_CARD_WAY) { "2" } else { "" }.into())
        },
        |o, v| {
            o.fixes.remove(CARD_WAY);
            o.fixes.remove(NEW_CARD_WAY);
            match v {
                "0" => _ = o.fixes.insert(CARD_WAY.into(), true),
                "2" => _ = o.fixes.insert(NEW_CARD_WAY.into(), true),
                _ => {}
            }
            matches!(v, "" | "0" | "1" | "2")
        },
    ),
    own(
        "dlss_model",
        Place::Menu,
        false,
        |o, _| Some(match o.dlss_model.as_str() {
            "newest" => String::new(),
            "classic" => "E".into(),
            model => model.into(),
        }),
        |o, v| set(&mut o.dlss_model, match v {
            "" | "auto" => Some("newest".into()),
            "E" => Some("classic".into()),
            "J" | "K" | "L" | "M" => Some(v.into()),
            _ => None,
        }),
    ),
    own("hdr", Place::Menu, false, |o, _| Some(yes(o.hdr)), |o, v| switched(&mut o.hdr, v)),
    own(
        "hdr_brightness",
        Place::Menu,
        false,
        |o, _| Some(if o.paper_white == 150 { String::new() } else { o.paper_white.to_string() }),
        |o, v| {
            let nits = if v.is_empty() { Some(150) } else { v.parse().ok() };
            o.paper_white = nits.unwrap_or(o.paper_white);
            nits.is_some()
        },
    ),
    own(
        "kept_textures",
        Place::Menu,
        false,
        |o, _| Some(o.kept_mips_mb.map(|mb| mb.to_string()).unwrap_or_default()),
        |o, v| {
            o.kept_mips_mb = v.parse().ok();
            v.is_empty() || o.kept_mips_mb.is_some()
        },
    ),
    own(
        "stream_budget",
        Place::Menu,
        false,
        |o, _| Some(o.stream_budget_mb.filter(|mb| *mb > 0).map(|mb| mb.to_string()).unwrap_or_default()),
        |o, v| {
            if v.is_empty() {
                o.stream_budget_mb = o.stream_budget_mb.map(|_| 0);
                return true;
            }
            o.stream_budget_mb = v.parse().ok();
            o.stream_budget_mb.is_some()
        },
    ),
    own("stretch", Place::Menu, false, |o, _| Some(yes(o.stretch)), |o, v| switched(&mut o.stretch, v)),
    own(
        "display_mode",
        Place::Menu,
        true,
        |o, _| Some(if o.fullscreen { "borderless" } else { "" }.into()),
        |o, v| {
            o.fullscreen = v == "borderless";
            matches!(v, "" | "windowed" | "borderless")
        },
    ),
    own(
        "perf_overlay",
        Place::Menu,
        false,
        |o, _| Some(match o.overlay.as_str() {
            "mini" => "mini",
            "medium" => "1",
            _ => "",
        }.into()),
        |o, v| set(&mut o.overlay, match v {
            "" | "0" => Some("off".into()),
            "mini" => Some("mini".into()),
            "1" | "medium" => Some("medium".into()),
            _ => None,
        }),
    ),
    own(
        "resolution",
        Place::Settings,
        true,
        |o, _| Some(launch::resolution(&o.resolution).into()),
        |o, v| {
            let console = if o.console == "series-x" { "4k" } else { "1080" };
            set(&mut o.resolution, if v.is_empty() { Some(console.into()) } else { named(&RESOLUTIONS, v) })
        },
    ),
    own(
        "upscaler",
        Place::Settings,
        true,
        |_, run| run.map(|r| r.upscaler.into()),
        |o, v| set(&mut o.upscaler, match v {
            "" => Some("auto".into()),
            "off" | "dlss" | "fsr" | "xess" => Some(v.into()),
            _ => None,
        }),
    ),
    own(
        "upscaler_mode",
        Place::Settings,
        true,
        |o, _| QUALITIES.iter().find(|(_, ours)| *ours == o.dlss).map(|(theirs, _)| theirs.to_string()),
        |o, v| set(&mut o.dlss, if v.is_empty() { Some("performance".into()) } else { named(&QUALITIES, v) }),
    ),
    own(
        "upscaler_sharpening",
        Place::Settings,
        true,
        |o, _| Some(match (o.sharpening.clamp(0.0, 1.0) * 10.0).round() {
            0.0 => "off".into(),
            10.0 => "1".into(),
            tenths => format!("{:.1}", tenths / 10.0),
        }),
        |o, v| {
            let to = if matches!(v, "" | "off") { Some(0.0) } else { v.parse().ok() };
            o.sharpening = to.unwrap_or(o.sharpening);
            to.is_some()
        },
    ),
    own(
        FRAMES,
        Place::Settings,
        true,
        |o, run| {
            let count = frame_count(o);
            Some(if count != "off" && run.is_some_and(|r| r.instead.is_some()) { "2x".into() } else { count })
        },
        |o, v| {
            if matches!(v, "" | "off") {
                return set(&mut o.frame_gen, Some("off".into()));
            }
            let times = v.strip_suffix('x').and_then(|n| n.parse().ok()).filter(|n| (2..=6).contains(n));
            o.frame_gen_x = times.unwrap_or(o.frame_gen_x);
            times.is_some()
        },
    ),
    own(
        FRAMES_BY,
        Place::Settings,
        true,
        |o, run| match (o.frame_gen.as_str(), run.and_then(|r| r.instead)) {
            ("off", _) => None,
            (_, Some(instead)) => Some(instead.into()),
            ("dlss", _) => Some(String::new()),
            (kind, _) => Some(kind.into()),
        },
        |o, v| match frame_kind(v) {
            Some(_) if o.frame_gen == "off" => true,
            kind => set(&mut o.frame_gen, kind),
        },
    ),
    own(
        "fg_backend",
        Place::Menu,
        true,
        |_, run| run.map(|r| if r.kind == "dlss" { r.backend().into() } else { String::new() }),
        |o, v| set(&mut o.frame_pacing, match v {
            "" | "ngx" => Some("leila".into()),
            "streamline" => Some(v.into()),
            _ => None,
        }),
    ),
    own(
        "reflex",
        Place::Settings,
        true,
        |o, run| run.filter(|r| r.nvidia).map(|_| o.reflex.clone()),
        |o, v| set(&mut o.reflex, match v {
            "" => Some("on".into()),
            "off" | "on" | "boost" => Some(v.into()),
            _ => None,
        }),
    ),
    own(
        "frame_rate",
        Place::Settings,
        true,
        |o, _| Some(limit(o.fps_cap).map_or(NO_LIMIT.into(), |n| n.to_string())),
        |o, v| {
            let to = match v {
                "" => Some(GAMES_OWN_LIMIT),
                NO_LIMIT => Some(0),
                _ => v.parse().ok().map(|n| if n >= 1000 { 0 } else { n }),
            };
            o.fps_cap = to.unwrap_or(o.fps_cap);
            to.is_some()
        },
    ),
    own(
        "texture_detail",
        Place::Settings,
        true,
        |o, _| {
            let level = textures(o);
            TEXTURES.iter().find(|(_, n)| *n == level).map(|(theirs, _)| theirs.to_string())
        },
        |o, v| {
            let level = if v.is_empty() { Some(0) } else { TEXTURES.iter().find(|(theirs, _)| *theirs == v).map(|(_, n)| *n) };
            let Some(level) = level else { return false };
            o.texture_auto = level == 3;
            o.texture_near = level == 4;
            if !o.texture_auto {
                o.texture_detail = if o.texture_near { 1 } else { level };
            }
            true
        },
    ),
];

impl Shared {
    fn put(&self, o: &Options, run: Option<&Run>) -> Option<String> {
        match &self.kind {
            Kind::Own(put, _) => put(o, run),
            Kind::Fix(switch) => Some(if o.fixes.get(*switch) == Some(&true) { "0" } else { "" }.into()),
            Kind::Extras(list) => {
                let on = |ids: &[&str]| ids.iter().all(|id| o.graphics.extras.contains(*id));
                Some(list.iter().find(|(_, ids)| on(ids)).map(|(value, _)| value.to_string()).unwrap_or_default())
            }
        }
    }

    fn take(&self, o: &mut Options, value: &str) -> bool {
        match &self.kind {
            Kind::Own(_, take) => take(o, value),
            Kind::Fix(switch) => {
                if value == "0" {
                    o.fixes.insert(switch.to_string(), true);
                } else {
                    o.fixes.remove(*switch);
                }
                matches!(value, "" | "0" | "1")
            }
            Kind::Extras(list) => {
                let on = list.iter().find(|(v, _)| *v == value);
                if on.is_none() && !matches!(value, "" | "0") {
                    return false;
                }
                o.graphics.extras.retain(|id| !list.iter().any(|(_, ids)| ids.contains(&id.as_str())));
                o.graphics.extras.extend(on.iter().flat_map(|(_, ids)| ids.iter().map(|id| id.to_string())));
                true
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct Agreed {
    file: String,
    ours: String,
}

fn menu_file(data: &Path) -> PathBuf {
    crate::share::title_dir(data).unwrap_or_else(|_| data.join("7952987A")).join("menu_style.ini")
}

pub fn menu_value(data: &Path, key: &str) -> Option<String> {
    let text = engine_ini::read_file(&menu_file(data)).ok()?;
    text.lines().filter_map(|l| l.split_once('=')).filter(|(k, _)| k.trim() == key).last().map(|(_, v)| v.trim().to_owned())
}

static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn set_menu_value(data: &Path, key: &str, value: &str) -> Result<(), String> {
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let old = engine_ini::read_file(&menu_file(data))?;
    let kept = old.lines().filter(|l| !l.split_once('=').is_some_and(|(k, _)| k.trim() == key));
    let mut text: String = kept.map(|l| format!("{l}\n")).collect();
    if !value.is_empty() {
        text.push_str(&format!("{key} = {value}\n"));
    }
    replace(&menu_file(data), &text)
}

fn agreed_file(data: &Path) -> PathBuf {
    menu_file(data).with_extension("ini.leila")
}

fn agreed(data: &Path) -> BTreeMap<String, Agreed> {
    let text = std::fs::read_to_string(agreed_file(data)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut parts = l.split('\t');
            let (key, file, ours) = (parts.next()?, parts.next()?, parts.next()?);
            Some((key.to_owned(), Agreed { file: file.to_owned(), ours: ours.to_owned() }))
        })
        .collect()
}

fn keep_agreed(data: &Path, now: &BTreeMap<String, Agreed>) -> Result<(), String> {
    let text: String = now.iter().map(|(key, a)| format!("{key}\t{}\t{}\n", a.file, a.ours)).collect();
    replace(&agreed_file(data), &text)
}

fn replace(file: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let temp = file.with_extension("shared.part");
    std::fs::write(&temp, text).and_then(|_| std::fs::rename(&temp, file)).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        e.to_string()
    })
}

struct Files {
    menu: Option<String>,
    settings: String,
}

impl Files {
    fn read(data: &Path) -> Result<Self, String> {
        let menu = menu_file(data);
        Ok(Self { menu: if menu.is_file() { Some(engine_ini::read_file(&menu)?) } else { None }, settings: engine_ini::read(data)? })
    }

    fn value(&self, row: &Shared) -> Option<String> {
        if row.place == Place::Settings {
            return engine_ini::value_in(&self.settings, row.key).map(|v| if v == "default" { String::new() } else { v });
        }
        let lines = self.menu.as_ref()?.lines().filter_map(|l| l.split_once('='));
        Some(lines.filter(|(k, _)| k.trim() == row.key).last().map(|(_, v)| v.trim().replace('\t', " ")).unwrap_or_default())
    }
}

pub struct Taken {
    pub options: Options,
    found: Vec<Found>,
}

struct Found {
    key: &'static str,
    file: String,
    known: bool,
}

pub fn taken(data: &Path, o: &Options) -> Option<Taken> {
    let files = Files::read(data).ok()?;
    let known = agreed(data);
    let usual = Options::default();
    let mut out = Taken { options: o.clone(), found: Vec::new() };
    for row in SHARED {
        let Some(found) = files.value(row) else { continue };
        match known.get(row.key) {
            Some(a) if a.file == found => continue,
            None if ran_before(row, o, &found) => {}
            None if row.always || found.is_empty() || row.put(o, None) != row.put(&usual, None) => continue,
            _ => {}
        }
        let mut next = out.options.clone();
        if row.key == FRAMES && next.frame_gen == "off" {
            let by = SHARED.iter().find(|r| r.key == FRAMES_BY).and_then(|r| files.value(r)).unwrap_or_default();
            next.frame_gen = frame_kind(&by).unwrap_or(next.frame_gen);
        }
        let known = row.take(&mut next, &found) && next.validate().is_ok();
        if known {
            out.options = next;
        }
        out.found.push(Found { key: row.key, file: found, known });
    }
    (!out.found.is_empty()).then_some(out)
}

pub fn agree(data: &Path, taken: &Taken) -> Result<(), String> {
    let mut known = agreed(data);
    for found in &taken.found {
        let Some(row) = SHARED.iter().find(|r| r.key == found.key) else { continue };
        let before = known.get(found.key).filter(|_| !found.known).map(|a| a.ours.clone());
        let ours = before.or_else(|| row.put(&taken.options, None)).unwrap_or_else(|| found.file.clone());
        known.insert(found.key.to_string(), Agreed { file: found.file.clone(), ours });
    }
    keep_agreed(data, &known)
}

pub fn write(data: &Path, o: &Options, run: Option<&Run>) -> Result<(), String> {
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let files = Files::read(data)?;
    let before = agreed(data);
    let mut known = before.clone();
    let (mut menu, mut settings) = (Vec::new(), Vec::new());
    for row in SHARED {
        let Some(ours) = row.put(o, run) else { continue };
        let found = files.value(row);
        if found.is_some() && known.get(row.key).is_some_and(|a| a.ours == ours) {
            continue;
        }
        if found.as_deref() != Some(ours.as_str()) {
            match row.place {
                Place::Menu => menu.push((row.key, ours.clone())),
                Place::Settings => settings.push(("picture", row.key, if ours.is_empty() { "default".into() } else { ours.clone() })),
            }
        }
        known.insert(row.key.into(), Agreed { file: ours.clone(), ours });
    }
    if menu.iter().any(|(_, v)| !v.is_empty()) || (files.menu.is_some() && !menu.is_empty()) {
        let old = files.menu.unwrap_or_default();
        let kept = old.lines().filter(|l| !l.split_once('=').is_some_and(|(k, _)| menu.iter().any(|(key, _)| *key == k.trim())));
        let mut text: String = kept.map(|l| format!("{l}\n")).collect();
        for (key, value) in menu.iter().filter(|(_, v)| !v.is_empty()) {
            text.push_str(&format!("{key} = {value}\n"));
        }
        replace(&menu_file(data), &text)?;
    }
    if !settings.is_empty() {
        let mut half = known.clone();
        for (_, key, _) in &settings {
            match before.get(*key) {
                Some(a) => half.insert(key.to_string(), a.clone()),
                None => half.remove(*key),
            };
        }
        if half != before {
            keep_agreed(data, &half)?;
        }
        engine_ini::write(data, &settings)?;
    }
    if known == before { Ok(()) } else { keep_agreed(data, &known) }
}

fn fixes() -> impl Iterator<Item = &'static str> {
    SHARED.iter().filter_map(|row| if let Kind::Fix(switch) = row.kind { Some(switch) } else { None })
}

pub fn shares(switch: &str) -> bool {
    fixes().chain([CORES, WINDOW_FENCE, CARD_WAY, NEW_CARD_WAY, "LEILA_FG_HUDLESS", "LEILA_DS_TRIGGERS"]).any(|k| k == switch)
}

pub fn variables(o: &Options, run: &Run) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: String| out.push((k.to_string(), v));
    set("LEILA_RESOLUTION", launch::resolution(&o.resolution).into());
    set("LEILA_FRAME_RATE", limit(o.fps_cap).unwrap_or(1000).to_string());
    if o.fps_cap > 0 {
        set("LEILA_FRAME_CAP_PACE", "1".into());
    }
    set("LEILA_TEXTURE_DETAIL", match textures(o) {
        3 => "auto".into(),
        4 => "full up close".into(),
        level => level.to_string(),
    });
    set("LEILA_UPSCALER", run.upscaler.into());
    if run.upscaler != "off" {
        set("LEILA_UPSCALER_SCALE", launch::render_scale(&o.dlss).into());
        let s = o.sharpening.clamp(0.0, 1.0);
        set("LEILA_SHARPENING", if s < 0.05 { "off".into() } else { format!("{s:.1}") });
    }
    if run.upscaler == "dlss" && o.dlss_model != "newest" {
        set("LEILA_DLSS_PRESET", if o.dlss_model == "classic" { "E".into() } else { o.dlss_model.clone() });
    }
    if let Some(n) = run.times {
        if run.kind == "dlss" {
            set("LEILA_FG_BACKEND", run.backend().into());
        } else {
            set("LEILA_FRAME_GENERATOR", run.kind.into());
        }
        set("LEILA_FRAME_GENERATION", n.to_string());
    } else {
        set("LEILA_FRAME_GENERATION", "0".into());
    }
    if run.nvidia {
        set("LEILA_REFLEX", o.reflex.clone());
    }
    if o.hdr {
        set("LEILA_HDR", "1".into());
        set("LEILA_HDR_PAPER_WHITE", o.paper_white.clamp(80, 500).to_string());
    }
    set("LEILA_DISPLAY_MODE", if o.fullscreen { "borderless" } else { "windowed" }.into());
    if o.stretch {
        set("LEILA_STRETCH", "1".into());
    }
    if o.overlay != "off" {
        set("LEILA_PERF_OVERLAY", o.overlay.clone());
    }
    if let Some(mb) = o.kept_mips_mb {
        set("LEILA_KEPT_MIPS_MB", mb.to_string());
    }
    set("LEILA_MOD_MENU", if o.mod_menu { "1" } else { "0" }.into());
    set("LEILA_DISCORD", if o.discord { "1" } else { "0" }.into());
    if o.discord {
        set("LEILA_DISCORD_APP_ID", launch::DISCORD_APP.into());
    }
    if o.pipeline_wait > 0 {
        set("LEILA_PIPELINE_WAIT_MS", o.pipeline_wait.min(16).to_string());
    }
    if o.skip_intro {
        set("LEILA_SKIP_INTRO", "1".into());
    }
    if o.watchdog_off {
        set("LEILA_TITLE_WATCHDOG", "0".into());
    }
    if !o.reverb {
        set("LEILA_DSP_REVERB", "0".into());
    }
    if o.fixes.get(CORES) == Some(&true) {
        set(CORES, "together".into());
    }
    if o.fixes.get(WINDOW_FENCE) == Some(&true) {
        set(WINDOW_FENCE, "1".into());
    }
    if !o.hudless {
        set("LEILA_FG_HUDLESS", "0".into());
    }
    if o.fsr_multi {
        set("LEILA_FSR_MULTI", "1".into());
        set("LEILA_FSR_MULTI_BESIDE", "1".into());
    }
    if o.even_steps {
        set("LEILA_FG_EVEN_STEPS", "1".into());
    }
    if !o.mouse_keyboard {
        set("LEILA_KEYBOARD_MOUSE", "0".into());
    }
    for (key, value) in [("LEILA_PROMPTS", &o.prompts), ("LEILA_DS_TRIGGERS", &o.triggers), ("LEILA_DS_HAPTICS", &o.haptics), ("LEILA_DS_TOUCHPAD", &o.touchpad)] {
        if value != "auto" {
            set(key, value.clone());
        }
    }
    for switch in fixes().chain([CARD_WAY]).filter(|k| o.fixes.get(*k) == Some(&true)) {
        set(switch, "0".into());
    }
    if o.fixes.get(NEW_CARD_WAY) == Some(&true) && o.fixes.get(CARD_WAY) != Some(&true) {
        set(NEW_CARD_WAY, "2".into());
    }
    let safe = o.fixes.get(crate::switches::SAFE_PICTURE) == Some(&true);
    for (key, value) in picture::switches(&o.graphics, safe) {
        set(key, value.into());
    }
    out
}

#[derive(Default)]
pub struct Unwritten {
    pub variables: Vec<(String, String)>,
    pub args: Vec<String>,
}

pub fn for_this_run(data: &Path, o: &Options, run: &Run) -> Unwritten {
    let mut out = Unwritten { variables: variables(o, run), args: Vec::new() };
    if let Some(mb) = o.stream_budget_mb.filter(|mb| *mb > 0) {
        out.args = vec!["--stream-budget".into(), mb.to_string()];
    }
    let files = Files::read(data).ok();
    let plain = [crate::switches::PLAIN_SPEED, crate::switches::SAFE_PICTURE].iter().any(|k| o.fixes.get(*k) == Some(&true));
    for row in SHARED {
        let Some((key, value)) = kept_off(row) else { continue };
        let on_in_file = files.as_ref().is_none_or(|f| f.value(row).is_some_and(|v| !v.is_empty()));
        let off_anyway = plain && crate::switches::ON_IN_THE_ENGINE.contains(&key);
        if on_in_file && !off_anyway && !out.variables.iter().any(|(k, _)| k == key) {
            out.variables.push((key.into(), value.into()));
        }
    }
    out
}

fn kept_off(row: &Shared) -> Option<(&'static str, &'static str)> {
    if let Kind::Extras(list) = &row.kind {
        let id = list.first()?.1.first()?;
        let key = picture::EXTRAS.iter().find(|(known, _)| known == id)?.1.first()?.0;
        return Some((key, "0"));
    }
    Some(match row.key {
        "depth_of_field" => ("LEILA_DOF", "1"),
        "light_shapes" => ("LEILA_MESH_LEAN", "1"),
        "memory_back" => ("LEILA_CARD_ROOM", "1"),
        "straight_to_card" => (CARD_WAY, "auto"),
        "dlss_model" => ("LEILA_DLSS_PRESET", "0"),
        "hdr" => ("LEILA_HDR", "0"),
        "kept_textures" => ("LEILA_KEPT_MIPS_MB", "auto"),
        "stretch" => ("LEILA_STRETCH", "0"),
        "hudless" => ("LEILA_FG_HUDLESS", "1"),
        "fsr_multi" => ("LEILA_FSR_MULTI", "0"),
        "fg_even_steps" => ("LEILA_FG_EVEN_STEPS", "0"),
        "room_echo" => ("LEILA_DSP_REVERB", "1"),
        "keyboard_mouse" => ("LEILA_KEYBOARD_MOUSE", "1"),
        "skip_intro" => ("LEILA_SKIP_INTRO", "0"),
        "long_loads" => ("LEILA_TITLE_WATCHDOG", "1"),
        "prompts" => ("LEILA_PROMPTS", "auto"),
        "ds_triggers" => ("LEILA_DS_TRIGGERS", "auto"),
        "ds_haptics" => ("LEILA_DS_HAPTICS", "auto"),
        "touchpad" => ("LEILA_DS_TOUCHPAD", "auto"),
        "effect_wait" => ("LEILA_PIPELINE_WAIT_MS", "0"),
        "processor" => (CORES, "fast"),
        "window_fence" => (WINDOW_FENCE, "0"),
        "perf_overlay" => ("LEILA_PERF_OVERLAY", "0"),
        "frame_generator" => ("LEILA_FRAME_GENERATOR", "dlss"),
        _ => return None,
    })
}

#[cfg(test)]
pub fn whole(cfg: &crate::config::Config, specs: &Specs) -> Vec<(String, String)> {
    let mut out = launch::environment(cfg, specs);
    for (key, value) in variables(&cfg.options, &Run::of(cfg, specs)) {
        if !out.iter().any(|(k, _)| *k == key) {
            out.push((key, value));
        }
    }
    out
}

#[cfg(test)]
mod tests;
