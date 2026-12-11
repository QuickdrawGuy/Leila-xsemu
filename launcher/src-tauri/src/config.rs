use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Graphics {
    pub detail_distance: f32,
    pub grass: f32,
    pub small_objects: f32,
    pub decorations: u32,
    pub texture_sharpness: f32,
    pub fog: String,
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
}

impl Graphics {
    pub fn preset(name: &str) -> Graphics {
        let base = Graphics {
            detail_distance: 1.0,
            grass: 0.45,
            small_objects: 1.0,
            decorations: 1,
            texture_sharpness: -0.5,
            fog: "standard".into(),
            long_shadows: false,
            particle_shadows: false,
            tinted_shadows: false,
            ambient_occlusion: 2,
            water_reflections: "medium".into(),
            screen_reflections: false,
            motion_blur: false,
            motion_blur_strength: 1.0,
            sharpen: true,
            sharpen_strength: 1.0,
            fsr_sharpness: 0.2,
            tree_tessellation: false,
            damage_models: true,
            gamma: 15,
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
    pub watchdog_off: bool,
    #[serde(skip_deserializing)]
    pub profile_run: bool,
    pub mod_menu: bool,
    pub rt_shadows: bool,
    pub fullscreen: bool,
    pub hdr: bool,
    pub mouse_keyboard: bool,
    pub english_keyboard: bool,
    pub starter_pipelines: Option<bool>,
    pub graphics: Graphics,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            preset: "medium".into(),
            console: "series-s".into(),
            resolution: "1080".into(),
            upscaler: "auto".into(),
            dlss: "quality".into(),
            dlss_model: "newest".into(),
            frame_gen: "off".into(),
            frame_gen_x: 2,
            frame_pacing: "streamline".into(),
            fps_cap: 0,
            texture_detail: 0,
            watchdog_off: true,
            profile_run: false,
            mod_menu: true,
            rt_shadows: true,
            fullscreen: true,
            hdr: false,
            mouse_keyboard: true,
            english_keyboard: true,
            starter_pipelines: None,
            graphics: Graphics::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub game_dir: Option<PathBuf>,
    pub install_dir: PathBuf,
    pub options: Options,
    pub preloaded: Option<String>,
    pub starter_done: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { game_dir: None, install_dir: default_install_dir(), options: Options::default(), preloaded: None, starter_done: None }
    }
}

fn default_install_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Leila")
}

fn config_path() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("Leila").join("config.json")
}

impl Config {
    pub fn exists() -> bool {
        config_path().is_file()
    }

    pub fn load() -> Config {
        std::fs::read_to_string(config_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| e.to_string())
    }

    pub fn data_dir(&self) -> PathBuf {
        self.install_dir.join("data")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.install_dir.join("cache")
    }

    pub fn home_dir(&self) -> PathBuf {
        self.install_dir.join("home")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.install_dir.join("logs")
    }

    pub fn nvidia_dir(&self) -> PathBuf {
        self.install_dir.join("nvidia")
    }
}

pub const GAME_EXE: &str = "game_scarlett_master.exe";
