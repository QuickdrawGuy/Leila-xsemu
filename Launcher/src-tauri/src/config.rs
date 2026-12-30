use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Graphics {
    pub detail_distance: f32,
    pub grass: f32,
    pub small_objects: f32,
    pub decorations: u32,
    pub texture_sharpness: f32,
    pub fog: String,
    pub full_volumetrics: bool,
    pub long_shadows: bool,
    pub particle_shadows: bool,
    pub tinted_shadows: bool,
    pub ambient_occlusion: u32,
    pub water_reflections: String,
    pub screen_reflections: bool,
    pub motion_blur: bool,
    pub motion_blur_strength: f32,
    pub sharpen: bool,
    pub sharpen_strength: f32,
    pub fsr_sharpness: f32,
    pub tree_tessellation: bool,
    pub damage_models: bool,
    pub gamma: u32,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub levels: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub extras: std::collections::BTreeSet<String>,
}

impl Graphics {
    pub fn preset(name: &str) -> Graphics {
        let base = Graphics {
            detail_distance: 1.0,
            grass: 0.5,
            small_objects: 1.0,
            decorations: 1,
            texture_sharpness: -1.5,
            fog: "standard".into(),
            full_volumetrics: false,
            long_shadows: false,
            particle_shadows: false,
            tinted_shadows: false,
            ambient_occlusion: 2,
            water_reflections: "medium".into(),
            screen_reflections: false,
            motion_blur: true,
            motion_blur_strength: 1.0,
            sharpen: true,
            sharpen_strength: 1.0,
            fsr_sharpness: 0.2,
            tree_tessellation: false,
            damage_models: true,
            gamma: 15,
            levels: Default::default(),
            extras: Default::default(),
        };
        match name {
            "max" => Graphics {
                detail_distance: 0.3,
                grass: 0.0,
                small_objects: 3.0,
                decorations: 3,
                texture_sharpness: 1.0,
                ambient_occlusion: 1,
                water_reflections: "lowest".into(),
                sharpen: false,
                damage_models: false,
                ..base
            },
            "low" => Graphics {
                detail_distance: 0.5,
                grass: 0.2,
                small_objects: 2.0,
                decorations: 2,
                texture_sharpness: 0.0,
                ambient_occlusion: 1,
                water_reflections: "low".into(),
                sharpen: false,
                ..base
            },
            "high" => Graphics {
                detail_distance: 1.0,
                grass: 0.8,
                small_objects: 1.0,
                decorations: 1,
                texture_sharpness: -1.0,
                fog: "high".into(),
                long_shadows: true,
                particle_shadows: true,
                ambient_occlusion: 2,
                water_reflections: "medium".into(),
                screen_reflections: true,
                ..base
            },
            "more-fps" | "high-fps" | "max-fps" => {
                let mut levels = crate::picture::levels(crate::picture::SERIES_S);
                for (from, list) in [("more-fps", crate::picture::MORE_FPS), ("high-fps", crate::picture::HIGH_FPS), ("max-fps", crate::picture::MAX_FPS)] {
                    levels.extend(crate::picture::levels(list));
                    if from == name {
                        break;
                    }
                }
                Graphics { levels, ..base }
            }
            "series-s" => Graphics { levels: crate::picture::levels(crate::picture::SERIES_S), ..base },
            "cinematic" => {
                let mut levels = crate::picture::levels(crate::picture::SERIES_X);
                levels.extend(crate::picture::levels(crate::picture::CINEMATIC));
                Graphics { levels, ..base }
            }
            "series-x" => Graphics { levels: crate::picture::levels(crate::picture::SERIES_X), ..base },
            "ps5-pro" => {
                let mut levels = crate::picture::levels(crate::picture::SERIES_S);
                levels.extend(crate::picture::levels(crate::picture::PS5_PRO));
                Graphics { levels, extras: crate::picture::extras(crate::picture::PS5_PRO_EXTRAS), ..base }
            }
            "maximum" => Graphics {
                levels: crate::picture::levels(crate::picture::MAXIMUM),
                extras: crate::picture::extras(crate::picture::MAXIMUM_EXTRAS),
                ..base
            },
            _ => base,
        }
    }
}

impl Default for Graphics {
    fn default() -> Self {
        Graphics::preset("medium")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    pub preset: String,
    pub console: String,
    pub resolution: String,
    pub upscaler: String,
    pub dlss: String,
    pub dlss_model: String,
    pub frame_gen: String,
    pub frame_gen_x: u32,
    pub frame_pacing: String,
    pub fps_cap: u32,
    pub texture_detail: u32,
    pub texture_auto: bool,
    pub texture_near: bool,
    pub sharpening: f32,
    pub reflex: String,
    pub watchdog_off: bool,
    pub mod_menu: bool,
    pub discord: bool,
    pub rt_shadows: bool,
    pub fullscreen: bool,
    pub hdr: bool,
    pub mouse_keyboard: bool,
    pub fixes: std::collections::BTreeMap<String, bool>,
    pub overlay: String,
    pub prompts: String,
    pub triggers: String,
    pub haptics: String,
    pub touchpad: String,
    pub mouse_sensitivity: f32,
    pub invert_mouse: bool,
    pub reverb: bool,
    pub pipeline_wait: u32,
    pub cpu_threads: u32,
    pub stream_budget_mb: Option<u32>,
    pub skip_intro: bool,
    pub kept_mips_mb: Option<u32>,
    pub hudless: bool,
    pub fsr_multi: bool,
    pub even_steps: bool,
    pub paper_white: u32,
    pub stretch: bool,
    pub dlss_log: bool,
    pub graphics: Graphics,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            preset: "medium".into(),
            console: "series-s".into(),
            resolution: "1080".into(),
            upscaler: "auto".into(),
            dlss: "console".into(),
            dlss_model: "newest".into(),
            frame_gen: "fsr".into(),
            frame_gen_x: 2,
            frame_pacing: "streamline".into(),
            fps_cap: 0,
            texture_detail: 1,
            texture_auto: false,
            texture_near: false,
            sharpening: 0.3,
            reflex: "boost".into(),
            watchdog_off: false,
            mod_menu: true,
            discord: true,
            rt_shadows: false,
            fullscreen: true,
            hdr: false,
            mouse_keyboard: true,
            fixes: Default::default(),
            overlay: "off".into(),
            prompts: "auto".into(),
            triggers: "auto".into(),
            haptics: "auto".into(),
            touchpad: "auto".into(),
            mouse_sensitivity: 1.0,
            invert_mouse: false,
            reverb: true,
            pipeline_wait: 0,
            cpu_threads: 0,
            stream_budget_mb: None,
            skip_intro: false,
            kept_mips_mb: None,
            hudless: true,
            fsr_multi: false,
            even_steps: false,
            paper_white: 150,
            stretch: false,
            dlss_log: false,
            graphics: Graphics::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Winter,
    Contrast,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub theme: Theme,
    pub language: String,
    pub my_pc: Option<crate::hardware::Pc>,
    pub show_picker: bool,
    pub ask_wish: bool,
    pub run_asked: u32,
    pub game_dir: Option<PathBuf>,
    pub install_dir: PathBuf,
    pub options: Options,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub managed_picture: std::collections::BTreeSet<crate::enhancements::Feature>,
    pub presets: crate::presets::Saved,
    #[serde(default)]
    pub settings_version: u32,
    pub dismissed: Vec<String>,
    pub offer_import: bool,
    pub logs_folder: Option<PathBuf>,
    pub warp_file: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Config { my_pc: None, show_picker: false, ask_wish: false, run_asked: 0, theme: Theme::default(), language: "auto".into(), game_dir: None, install_dir: default_install_dir(), options: Options::default(), managed_picture: Default::default(), presets: Default::default(), settings_version: SETTINGS_VERSION, dismissed: Vec::new(), offer_import: false, logs_folder: None, warp_file: None }
    }
}
pub const CHANNEL: &str = env!("LEILA_BUILD_CHANNEL");
pub const PRODUCT: &str = env!("LEILA_PRODUCT");
pub const TITLE: &str = env!("LEILA_TITLE");
pub const RELEASE_PRODUCT: &str = "Leila";
pub const SETTINGS_VERSION: u32 = 25;

pub fn laid_over(shown: &Options, sent: Options, now: &Options) -> Options {
    let value = |o: &Options| serde_json::to_value(o).ok();
    let (Some(shown), Some(theirs), Some(now)) = (value(shown), value(&sent), value(now)) else { return sent };
    let next = laid(Some(&shown), Some(&theirs), Some(&now));
    next.and_then(|v| serde_json::from_value::<Options>(v).ok()).filter(|o| o.validate().is_ok()).unwrap_or(sent)
}

fn laid(shown: Option<&Value>, sent: Option<&Value>, now: Option<&Value>) -> Option<Value> {
    if sent == shown {
        return now.cloned();
    }
    match (shown, sent, now) {
        (Some(Value::Object(shown)), Some(Value::Object(sent)), Some(Value::Object(now))) => {
            let keys: std::collections::BTreeSet<&String> = shown.keys().chain(sent.keys()).chain(now.keys()).collect();
            let next = keys.into_iter().filter_map(|k| Some((k.clone(), laid(shown.get(k), sent.get(k), now.get(k))?)));
            Some(Value::Object(next.collect()))
        }
        (Some(Value::Array(shown)), Some(Value::Array(sent)), Some(Value::Array(now))) => {
            let kept = now.iter().filter(|v| sent.contains(v) || !shown.contains(v));
            let added = sent.iter().filter(|v| !shown.contains(v) && !now.contains(v));
            Some(Value::Array(kept.chain(added).cloned().collect()))
        }
        _ => sent.cloned(),
    }
}

fn base(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn default_install_dir() -> PathBuf {
    base("LOCALAPPDATA").join(PRODUCT)
}

fn config_path() -> PathBuf {
    base("APPDATA").join(PRODUCT).join("config.json")
}

fn release_config_path() -> PathBuf {
    base("APPDATA").join(RELEASE_PRODUCT).join("config.json")
}
pub fn install_dir_of(config: &Path, default: PathBuf) -> Option<PathBuf> {
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(config).ok()?).ok()?;
    let named = value.get("installDir").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    Some(named.map_or(default, PathBuf::from))
}
pub fn release_install() -> Option<PathBuf> {
    if CHANNEL == "release" {
        return None;
    }
    install_dir_of(&release_config_path(), base("LOCALAPPDATA").join(RELEASE_PRODUCT))
}
pub fn import_source(config: &Path, default: PathBuf) -> Option<PathBuf> {
    Some(install_dir_of(config, default)?.join("data")).filter(|d| d.is_dir())
}
pub fn release_data() -> Option<PathBuf> {
    release_install()?;
    import_source(&release_config_path(), base("LOCALAPPDATA").join(RELEASE_PRODUCT))
}
pub fn release_config() -> Option<Config> {
    if CHANNEL == "release" {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(release_config_path()).ok()?).ok()
}

static LOCK: Mutex<()> = Mutex::new(());
static WAS_RESET: AtomicBool = AtomicBool::new(false);

type Parsed = Result<Config, Vec<u8>>;

fn read_at(path: &Path) -> Result<Option<Parsed>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).map_err(|_| bytes))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Leila could not read its settings. {e}")),
    }
}

fn path_in(text: &str, key: &str) -> Option<PathBuf> {
    let rest = text.split_once(format!("\"{key}\"").as_str())?.1.trim_start().strip_prefix(':')?;
    let value = serde_json::Deserializer::from_str(rest).into_iter::<String>().next()?.ok()?;
    Some(PathBuf::from(value)).filter(|p| p.is_absolute())
}

fn salvage(bytes: &[u8], first: Config) -> (Config, bool) {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}');
    let mut cfg = first;
    let mut options = false;
    if let Ok(serde_json::Value::Object(old)) = serde_json::from_str(text) {
        let Ok(mut kept) = serde_json::to_value(&cfg) else { return (cfg, false) };
        for (key, value) in old {
            let mut next = kept.clone();
            next[key.as_str()] = value;
            let fits = serde_json::from_value::<Config>(next.clone()).is_ok_and(|c| c.options.validate().is_ok());
            if fits {
                options |= key == "options";
                kept = next;
            }
        }
        cfg = serde_json::from_value(kept).unwrap_or(cfg);
    } else {
        if let Some(dir) = path_in(text, "installDir").filter(|d| d.is_dir()) {
            cfg.install_dir = dir;
        }
        cfg.game_dir = path_in(text, "gameDir").filter(|d| d.join(GAME_EXE).is_file());
    }
    if !options {
        cfg.settings_version = SETTINGS_VERSION;
    }
    (cfg, options)
}

fn recover_at(path: &Path, bytes: &[u8], first: Config) -> Result<(Config, bool), String> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let aside = path.with_file_name(format!("config.damaged-{secs}.json"));
    std::fs::rename(path, aside).map_err(|e| format!("Leila's settings are damaged and could not be reset. {e}"))?;
    WAS_RESET.store(true, Ordering::SeqCst);
    Ok(salvage(bytes, first))
}

impl Config {
    pub fn was_reset() -> bool {
        WAS_RESET.load(Ordering::SeqCst)
    }

    pub fn repair() -> Result<Option<bool>, String> {
        let _guard = LOCK.lock().map_err(|_| "Could not lock launcher settings")?;
        let path = config_path();
        let Some(Err(bytes)) = read_at(&path)? else { return Ok(None) };
        let (cfg, options) = recover_at(&path, &bytes, Self::first())?;
        cfg.save()?;
        Ok(Some(options))
    }

    pub fn instance() -> std::io::Result<std::fs::File> {
        let path = config_path().with_extension("lock");
        std::fs::create_dir_all(path.parent().unwrap())?;
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
        file.try_lock()?;
        Ok(file)
    }

    pub fn folder() -> PathBuf {
        config_path().parent().map(Path::to_path_buf).unwrap_or_default()
    }

    pub fn exists() -> bool {
        config_path().is_file()
    }

    pub fn load() -> Config {
        match read_at(&config_path()) {
            Ok(Some(Ok(cfg))) => cfg,
            _ => Self::first(),
        }
    }

    pub fn first() -> Config {
        Self::first_on(crate::system::screen())
    }

    fn first_on(screen: (u32, u32)) -> Config {
        let mut cfg = Config::default();
        if crate::launch::wide_screen(screen) {
            cfg.options.resolution = "auto".into();
        }
        cfg
    }

    pub fn update(change: impl FnOnce(&mut Config)) -> Result<Config, String> {
        Self::try_update(|cfg| { change(cfg); Ok(()) })
    }

    pub fn try_update(change: impl FnOnce(&mut Config) -> Result<(), String>) -> Result<Config, String> {
        let _guard = LOCK.lock().map_err(|_| "Could not lock launcher settings")?;
        let path = config_path();
        let mut cfg = match read_at(&path)? {
            Some(Ok(cfg)) => cfg,
            Some(Err(bytes)) => recover_at(&path, &bytes, Self::first())?.0,
            None => Self::first(),
        };
        change(&mut cfg)?;
        cfg.save()?;
        Ok(cfg)
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let temp = path.with_extension("json.part");
        let mut file = std::fs::File::create(&temp).map_err(|e| e.to_string())?;
        file.write_all(text.as_bytes()).and_then(|_| file.sync_all()).map_err(|e| e.to_string())?;
        drop(file);
        std::fs::rename(temp, path).map_err(|e| e.to_string())
    }

    pub fn set_options(&mut self, next: Options) {
        self.options = next;
    }

    pub fn data_dir(&self) -> PathBuf {
        self.install_dir.join("data")
    }

    pub fn cache_dir(&self) -> PathBuf {
        crate::paths::cache_dir(&self.install_dir, &crate::engine::cache_build())
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.logs_folder.clone().unwrap_or_else(|| self.install_dir.join("logs"))
    }

    pub fn nvidia_dir(&self) -> PathBuf {
        self.install_dir.join("nvidia")
    }
}

pub const GAME_EXE: &str = "game_scarlett_master.exe";

impl Options {
    pub fn validate(&self) -> Result<(), String> {
        let g = &self.graphics;
        for (field, value, allowed) in [
            ("preset", &self.preset, "max low medium high series-s series-x cinematic maximum custom ps5-pro more-fps high-fps max-fps"),
            ("console", &self.console, "series-s series-x"),
            ("resolution", &self.resolution, "auto 720 936 1080 1080to1440 1440 1920x800 2560x1080 3840x1080 3840x1200 3840x1600 3440x1440 5120x1440 4k"),
            ("upscaler", &self.upscaler, "auto off fsr dlss xess"),
            ("quality", &self.dlss, "console dlaa ultraquality quality balanced performance ultraperformance"),
            ("reflex", &self.reflex, "off on boost"),
            ("model", &self.dlss_model, "classic newest J K L M"),
            ("frame generation", &self.frame_gen, "off fsr dlss xess mvfg ditto"),
            ("pacing", &self.frame_pacing, "leila streamline"),
            ("overlay", &self.overlay, "off mini medium"),
            ("prompts", &self.prompts, "auto keys xbox playstation"),
            ("triggers", &self.triggers, "auto 0 1"),
            ("haptics", &self.haptics, "auto 0 1"),
            ("touchpad", &self.touchpad, "auto map split off"),
            ("reflections", &g.water_reflections, "lowest low medium high"),
        ] {
            if !allowed.split_whitespace().any(|s| s == value) {
                return Err(format!("Unsupported {field} in launcher settings."));
            }
        }
        if !(0.0..=1.0).contains(&self.sharpening)
            || !matches!(self.stream_budget_mb, None | Some(0 | 2000 | 2500 | 3000 | 4000 | 5000 | 6000))
            || !matches!(self.kept_mips_mb, None | Some(128 | 256 | 512))
            || !(2..=6).contains(&self.frame_gen_x) || self.texture_detail > 2
            || !matches!(self.fps_cap, 0 | 20..=300) || self.pipeline_wait > 16
            || !crate::switches::THREAD_CHOICES.contains(&self.cpu_threads)
            || !(80..=500).contains(&self.paper_white) || !(0.25..=3.0).contains(&self.mouse_sensitivity)
            || !(0.3..=1.2).contains(&g.detail_distance) || !(0.0..=1.0).contains(&g.grass)
            || !(0.5..=3.0).contains(&g.small_objects) || g.decorations > 3
            || !(-1.5..=1.0).contains(&g.texture_sharpness) || !(1..=4).contains(&g.ambient_occlusion)
            || !(0.2..=1.5).contains(&g.motion_blur_strength) || !(0.1..=2.0).contains(&g.sharpen_strength)
            || !(0.0..=1.0).contains(&g.fsr_sharpness) || g.gamma > 30 || !crate::picture::supported(g) {
            return Err("A launcher setting is outside its supported range.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_was_changed_in_the_window_goes_over_the_choices_made_in_the_game() {
        let set = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        let mut shown = Options::default();
        shown.graphics.extras = set(&["rain", "sharp-angles"]);
        shown.fixes.insert("LEILA_DOF".into(), true);
        let mut now = shown.clone();
        now.resolution = "1440".into();
        now.graphics.gamma = 21;
        now.graphics.extras = set(&["sharp-angles", "steady-light"]);
        now.graphics.levels.insert("mirror_quality".into(), "ultra".into());
        let mut sent = shown.clone();
        sent.overlay = "mini".into();
        sent.graphics.extras = set(&["rain", "menu-edges"]);
        sent.fixes.remove("LEILA_DOF");
        let got = laid_over(&shown, sent.clone(), &now);
        assert_eq!((got.resolution.as_str(), got.graphics.gamma, got.overlay.as_str()), ("1440", 21, "mini"));
        assert_eq!(got.graphics.extras, set(&["steady-light", "menu-edges"]));
        assert_eq!(got.graphics.levels.get("mirror_quality").map(String::as_str), Some("ultra"));
        assert!(!got.fixes.contains_key("LEILA_DOF"));
        let text = |o: &Options| serde_json::to_string(o).unwrap();
        assert_eq!(text(&laid_over(&shown, sent.clone(), &shown)), text(&sent));
        assert_eq!(text(&laid_over(&shown, shown.clone(), &now)), text(&now));
        sent.resolution = "4k".into();
        assert_eq!(laid_over(&shown, sent, &now).resolution, "4k");
    }

    #[test]
    fn old_settings_get_safe_defaults() {
        let cfg: Config = serde_json::from_str(r#"{"options":{"graphics":{"depthOfField":false},"preset":"low","englishKeyboard":true,"rootSrv":true,"preloadThreads":8}}"#).unwrap();
        assert_eq!(cfg.theme, Theme::Dark);
        assert_eq!(cfg.options.overlay, "off");
        assert_eq!(cfg.settings_version, 0);
        cfg.options.validate().unwrap();
        assert!(!cfg.offer_import);
        let mut newer = cfg.options.clone();
        newer.graphics.extras.extend(["hair-shadows".into(), "small-text".into()]);
        newer.validate().unwrap();
        let back: Options = serde_json::from_str(&serde_json::to_string(&newer).unwrap()).unwrap();
        assert_eq!(back.graphics.extras, newer.graphics.extras);
    }

    #[test]
    fn older_settings_keep_every_choice_and_the_same_engine_values() {
        let old = r#"{"settingsVersion":22,"options":{"preset":"custom","console":"series-x","textureDetail":0,"rtShadows":true,"fixes":{"LEILA_WATER_UNWRITTEN":false,"LEILA_DOF":true},"graphics":{"detailDistance":0.75,"grass":1.0,"smallObjects":0.5,"decorations":0,"textureSharpness":-1.0,"fog":"high","fullVolumetrics":true,"longShadows":true,"particleShadows":true,"tintedShadows":true,"ambientOcclusion":4,"waterReflections":"high","screenReflections":true,"motionBlur":false,"motionBlurStrength":1.0,"sharpen":true,"sharpenStrength":1.0,"fsrSharpness":0.2,"treeTessellation":true,"damageModels":false,"gamma":18}}}"#;
        let cfg: Config = serde_json::from_str(old).unwrap();
        cfg.options.validate().unwrap();
        assert!(cfg.options.graphics.levels.is_empty() && cfg.options.graphics.extras.is_empty());
        let sent: std::collections::HashMap<_, _> = crate::game_settings::engine_values(&cfg.options).into_iter().map(|(_, k, v)| (k, v)).collect();
        for (key, value) in [
            ("object_detail_distance", "0.75"), ("grass_lod", "1"), ("small_cull_threshold", "0.5"), ("decoration_texture_shift", "0"),
            ("volumetrics_raymarch_resolution_unclamped", "on"), ("shadow_long_shadows", "on"), ("shadow_particle_shadows", "on"),
            ("shadow_alpha_tinted_shadows", "on"), ("ssro_sample_count", "4"), ("water_reflection_res_x", "1024"), ("water_reflection_ssr", "on"),
            ("tree_tessellation_enabled", "on"), ("damage_models_enabled", "off"), ("rt_dynamic_shadows", "on"), ("gamma", "18"),
            ("mirror_quality", "medium"), ("volumetrics_quality", "high"), ("water_quality", "high"),
        ] {
            assert_eq!(sent[key], value, "{key}");
        }
        assert_eq!(sent.len(), crate::game_settings::engine_values(&Options::default()).len());
        let back: Config = serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(serde_json::to_string(&back.options).unwrap(), serde_json::to_string(&cfg.options).unwrap());
        assert!(!serde_json::to_string(&cfg.options).unwrap().contains("levels"));
    }

    #[test]
    fn defaults_are_the_measured_console_setup() {
        let o = Options::default();
        o.validate().unwrap();
        assert_eq!((o.console.as_str(), o.dlss.as_str(), o.texture_detail, o.frame_gen.as_str(), o.reflex.as_str()), ("series-s", "console", 1, "fsr", "boost"));
        assert_eq!((o.graphics.grass, o.graphics.texture_sharpness, o.graphics.motion_blur), (0.5, -1.5, true));
    }

    #[test]
    fn test_channel_keeps_its_own_config_and_install() {
        let release_config = base("APPDATA").join("Leila").join("config.json");
        let release_install = base("LOCALAPPDATA").join("Leila");
        if CHANNEL == "release" {
            assert_eq!((config_path(), default_install_dir()), (release_config, release_install));
            return;
        }
        assert_eq!(PRODUCT, "Leila Test");
        assert_eq!(config_path(), base("APPDATA").join("Leila Test").join("config.json"));
        assert_eq!(default_install_dir(), base("LOCALAPPDATA").join("Leila Test"));
        assert_ne!(config_path().parent(), release_config.parent());
        assert!(!default_install_dir().starts_with(&release_install) && !release_install.starts_with(default_install_dir()));
        assert_eq!(release_config_path(), release_config);
    }

    #[test]
    fn damaged_settings_are_put_aside_and_what_is_readable_is_kept() {
        let dir = std::env::temp_dir().join(format!("leila-damaged-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let game = dir.join("game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join(GAME_EXE), b"").unwrap();
        let file = dir.join("config.json");
        assert!(read_at(&file).unwrap().is_none());

        let mine = Config { install_dir: dir.clone(), game_dir: Some(game.clone()), options: Options { texture_detail: 2, ..Default::default() }, ..Default::default() };
        let text = serde_json::to_string_pretty(&mine).unwrap();
        let unknown = text.replacen("\"dark\"", "\"a newer theme\"", 1);
        let cut = &text[..text.find("\"options\"").unwrap() + 40];
        for (damaged, options) in [(unknown.as_str(), true), (cut, false), ("", false), ("\0\0\0\0", false)] {
            std::fs::write(&file, damaged).unwrap();
            let Some(Err(bytes)) = read_at(&file).unwrap() else { panic!("{damaged:?} should not be readable") };
            let (cfg, kept) = recover_at(&file, &bytes, Config::default()).unwrap();
            assert_eq!(kept, options);
            assert_eq!(cfg.options.texture_detail, if options { 2 } else { 1 });
            assert_eq!(cfg.theme, Theme::Dark);
            if damaged.len() > 10 {
                assert_eq!((cfg.install_dir, cfg.game_dir), (dir.clone(), Some(game.clone())));
            } else {
                assert_eq!((cfg.install_dir, cfg.game_dir), (default_install_dir(), None));
            }
            assert!(!file.exists());
        }
        let aside = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("config.damaged-")).count();
        assert!(aside >= 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wide_screens_start_at_their_own_size() {
        assert_eq!(Config::first_on((3440, 1440)).options.resolution, "auto");
        assert_eq!(Config::first_on((5120, 1440)).options.resolution, "auto");
        assert_eq!(Config::first_on((1920, 1080)).options.resolution, Options::default().resolution);
    }

    #[test]
    fn official_install_is_read_from_its_config() {
        let dir = std::env::temp_dir().join(format!("leila-release-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.json");
        let fallback = dir.join("default");
        assert_eq!(install_dir_of(&file, fallback.clone()), None, "no official config, no offer");
        std::fs::write(&file, r#"{"installDir":"D:\\Games\\Leila","theme":"winter"}"#).unwrap();
        assert_eq!(install_dir_of(&file, fallback.clone()), Some(PathBuf::from(r"D:\Games\Leila")));
        std::fs::write(&file, r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(install_dir_of(&file, fallback.clone()), Some(fallback.clone()));
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(install_dir_of(&file, fallback.clone()), None);
        let install = dir.join("Official Leila");
        std::fs::write(&file, format!(r#"{{"installDir":{:?}}}"#, install.to_string_lossy())).unwrap();
        assert_eq!(import_source(&file, fallback.clone()), None, "an install without data has nothing to import");
        std::fs::create_dir_all(install.join("data")).unwrap();
        assert_eq!(import_source(&file, fallback.clone()), Some(install.join("data")));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(import_source(&file, fallback), None, "no official config, no offer");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
