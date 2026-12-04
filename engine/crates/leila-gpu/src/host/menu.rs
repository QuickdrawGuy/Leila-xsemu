use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_ESCAPE, VK_F1, VK_LBUTTON, VK_LEFT, VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_UP,
};

use super::font::{Canvas, Face, Rgb, border, bpp, glyph, layout_scale, s, shadow, text_px, theme, ui_scale};
use super::{Host, HostList, transition};

const COLUMNS: u32 = 60;
const ROWS: usize = 20;
#[cfg(test)]
const LINES: u32 = ROWS as u32 + 9;
const TITLE: &str = "LEILA SETTINGS";
const PRELOAD: usize = 0;
const ABOUT_PRELOAD: [&str; 3] = [
    "MAKES EVERY SHADER AHEAD, THEN STARTS THE GAME AGAIN.",
    "TAKES A WHILE: MAYBE A LONG TIME, DEPENDING ON HARDWARE.",
    "A LATER UPDATE OF THIS BUILD MAY NEED A NEW PRELOAD.",
];
const CLEAR: usize = 1;
const ABOUT_CLEAR: [&str; 3] = [
    "DELETES THE SHADERS AND PIPELINES MADE SO FAR AND RESTARTS.",
    "THE FIRST START AFTER IT MAY MISS PARTS OF THE PICTURE:",
    "START ONCE MORE, OR PRELOAD SHADERS. SAVES ARE KEPT.",
];
const CONFIRM_CLEAR: &str = "ENTER AGAIN: SAVE, CLOSE THE GAME AND CLEAR SHADERS";
const RESET: usize = 2;
const EXPORT: usize = 3;
const IMPORT: usize = 4;
const ABOUT_EXPORT: [&str; 3] = [
    "MAKES A ZIP OF YOUR SAVE IN SAVES, IN THE FOLDER OF",
    "GAME_SCARLETT_MASTER.EXE. SEND THAT ZIP TO SHARE IT.",
    "YOUR SAVE STAYS AS IT IS. GAME SETTINGS ARE LEFT OUT.",
];
const ABOUT_IMPORT: [&str; 3] = [
    "PUT A SAVE ZIP INTO SAVES, IN THE FOLDER OF",
    "GAME_SCARLETT_MASTER.EXE, THEN PRESS ENTER HERE AND",
    "PICK IT FROM THE LIST. YOUR GAME SETTINGS ARE KEPT.",
];
const PICK_TITLE: &str = "IMPORT SAVE";
const PICK_HINT: &str = "ESC GOES BACK";
const PICK_HELP: &str = "UP/DOWN PICK  ENTER TWICE IMPORTS IT";
const PICK_NONE: &str = "NONE YET: PUT A SAVE ZIP INTO SAVES IN THE GAME FOLDER";
const PICK_BACK: &str = "BACK TO THE SETTINGS";
const ABOUT_PICK: [&str; 3] = [
    "THE SAVE ZIPS IN SAVES, IN THE GAME FOLDER, NEWEST FIRST.",
    "ENTER TWICE: THE GAME RESTARTS WITH THE SAVE PICKED.",
    "YOUR OLD SAVE IS ZIPPED INTO SAVES FIRST, SO IT IS KEPT.",
];
const CONFIRM_IMPORT: &str = "ENTER AGAIN: IMPORT IT AND RESTART THE GAME";
const IMPORT_NAME: usize = 56;

fn shown_name(name: &str) -> String {
    name.chars()
        .map(|c| c.to_ascii_uppercase())
        .map(|c| if c.is_ascii() && glyph(c as u8) != glyph(b'#') { c } else { '-' })
        .take(IMPORT_NAME)
        .collect()
}

const MFG: &str = "LEILA_MFG_UNLOCKER";
const FORCE_MFG: &str = "LEILA_FORCE_MFG_RTX40";
const ABOUT_FORCE_MFG: [&str; 3] = [
    "RTX 40: 3X DLSS FRAME GEN THROUGH MFG UNLOCKER (A MOD).",
    "NO FLIP METERING ON RTX 40: PACING IS LESS EVEN THAN 2X.",
    "IF THE CARD GIVES FEWER, 2X STAYS. APPLIES AT NEXT START.",
];
const ABOUT_MFG: [&str; 3] = [
    "A MOD, NOT OURS: DLSS FRAME GEN ON RTX 20 AND 30 CARDS.",
    "ON: DOWNLOADED FROM ITS GITHUB, RUN WITH DLSS FRAME GEN.",
    "NVIDIA DOES NOT SUPPORT IT. IF THE GAME FAILS, TURN IT OFF.",
];
const DLSS: &str = "LEILA_MENU_DLSS";
const ABOUT_NO_DLSS: [&str; 3] = [
    "NVIDIA DLSS FILES MISSING (ABOUT 70 MB FROM NVIDIA).",
    "IN LEILA PLAY, SAVE AND RESTART NOW TO DOWNLOAD.",
    "FOR THE SCRIPT LAUNCHER, RUN GET-NVIDIA-DLSS.CMD.",
];
const ABOUT_FRAMEGEN_RESTART: [&str; 3] = [
    "RESTART REQUIRED TO ENABLE FRAME GENERATION: THIS RUN",
    "STARTED WITHOUT IT. SAVE AND RESTART NOW TURNS IT ON.",
    "AFTER THAT IT CHANGES, OR TURNS OFF, LIVE.",
];
const FRAMEGEN: &str = "LEILA_MENU_FRAMEGEN";
const CONSOLE: &str = "LEILA_MENU_CONSOLE";
const X_RES: &str = "LEILA_MENU_RES";
const S_RES: &str = "LEILA_MENU_S_RES";
const S_OUT: &str = "LEILA_MENU_S_OUT";
const S_OUT_4K_NOTE: &str = "UNDER 10 GB OF VIDEO MEMORY 4K MAY STRUGGLE OR CRASH";
const PRESET: &str = "LEILA_MENU_PRESET";
const HUD_SIDE: &str = "LEILA_HUD_SIDE";
const PRESET_ASK: &str = "PRESS ENTER TO APPLY THIS PRESET";
const PRESET_DONE: &str = "PRESET APPLIED: RESOLUTION, RAY TRACING, DLSS AND TEXTURES SET BY IT";
const RT: &str = "LEILA_MENU_RT";
const PAGE: &str = "LEILA_MENU_PAGE";

fn page_of(var: &str) -> &'static str {
    match var {
        X_RES | S_RES | S_OUT | CONSOLE | DLSS | RT | ADAPTER | "LEILA_DLSS_PRESET" | SHARPEN | SHARPENER | "LEILA_MENU_FPS" => "picture",
        "LEILA_AMBIENT" | "LEILA_SHADOW_LIFT" | "LEILA_PROBE_NEUTRAL" | "LEILA_AMBIENT_SPECULAR"
        | "LEILA_AMBIENT_AIR" | "LEILA_WATER_LIGHT" | "LEILA_LEAVE_OUT" | "LEILA_PAINTED_EVERY" => "lighting",
        "LEILA_INPLACE_VIEW" | "LEILA_VRAM_BUDGET_MB" | "LEILA_SOFT_VIEWS" | "LEILA_TEXTURE_NO_WAIT"
        | "LEILA_TEXTURE_QUALITY" | "LEILA_WC_NO_BACK" => "memory",
        FRAMEGEN | "LEILA_MENU_FG_TYPE" | "LEILA_MOVIE_GATE" | MFG | FORCE_MFG => "framegen",
        "LEILA_FPS_LINE" | HUD_SIDE | "LEILA_FULLSCREEN" | "LEILA_HDR" => "display",
        v if v == "LEILA_PANEL" || v.starts_with("LEILA_PANEL_") => "stats",
        "LEILA_CONTROLS" | "LEILA_MOUSE_CAPTURE" | "LEILA_MNK" | BINDS | "LEILA_VEHICLE_AUTO_CENTER"
        | "LEILA_IME_ENGLISH" | "LEILA_KEY_STICK_MENU" => "controls",
        HOME_ROW | CACHE_ROW => "tools",
        _ => "advanced",
    }
}
const S_MODES: [(&str, &str); 4] = [("720", "quality"), ("626", "balanced"), ("540", "performance"), ("360", "ultraperformance")];
const ABOUT_S_RES: [&str; 3] = [
    "THE SIZE THE GAME RENDERS AT. THE PICTURE IS 1920X1080.",
    "OTHER THAN 720 NEEDS DLSS: 720 QUALITY, 626 BALANCED, 540",
    "PERFORMANCE, 360 ULTRA PERF. NO DLAA: IT STOPS THE GAME.",
];
const CONFIRM_PRELOAD: &str = "ENTER AGAIN: SAVE, CLOSE THE GAME AND PRELOAD";
const REPO: &str = "GITHUB.COM/TSHADOFR/LEILA";
const UPLOADS: usize = 4;

struct Item {
    var: &'static str,
    label: &'static str,
    values: &'static [(&'static str, &'static str)],
    live: bool,
}

impl Item {
    fn values(&self) -> &'static [(&'static str, &'static str)] {
        match self.var {
            ADAPTER => adapters(),
            HOME_ROW => folder_choices(false),
            CACHE_ROW => folder_choices(true),
            _ => self.values,
        }
    }
}

const HOME_ROW: &str = "LEILA_MENU_HOME";
const CACHE_ROW: &str = "LEILA_MENU_CACHE_DIR";
const FOLDERS_FILE: &str = "folders.txt";
const FOLDER_KEYS: [(&str, &str, &str); 2] =
    [(HOME_ROW, "LEILA_HOME", "MOVE_HOME_FROM"), (CACHE_ROW, "LEILA_CACHE_DIR", "MOVE_CACHE_FROM")];

fn folders_file() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|b| std::path::PathBuf::from(b).join("leila").join(FOLDERS_FILE))
}

fn folder_lines() -> Vec<(String, String)> {
    let text = folders_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    let mut all: Vec<(String, String)> = Vec::new();
    for (k, v) in text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')) {
        let (k, v) = (k.trim().to_owned(), v.trim().to_owned());
        all.retain(|(old, _)| *old != k);
        all.push((k, v));
    }
    all
}

fn picked_folder(row: &str) -> String {
    let Some((_, key, _)) = FOLDER_KEYS.iter().find(|(r, _, _)| *r == row) else { return String::new() };
    folder_lines().into_iter().find(|(k, _)| k == key).map(|(_, v)| v).unwrap_or_default()
}

fn folders_in_use() -> (std::path::PathBuf, Option<std::path::PathBuf>) {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let home = set("LEILA_HOME").or_else(|| set("LOCALAPPDATA").map(|b| b.join("leila"))).unwrap_or_default();
    (home, crate::pipeline::cache_root())
}

fn shown_folder(path: &str) -> String {
    path.replace('\\', "/").chars().map(|c| if c.is_ascii() { c.to_ascii_uppercase() } else { '?' }).collect()
}

fn folder_choices(cache: bool) -> &'static [(&'static str, &'static str)] {
    static HOME: std::sync::OnceLock<&'static [(&'static str, &'static str)]> = std::sync::OnceLock::new();
    static CACHE: std::sync::OnceLock<&'static [(&'static str, &'static str)]> = std::sync::OnceLock::new();
    (if cache { &CACHE } else { &HOME }).get_or_init(|| {
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let mut all: Vec<(&'static str, &'static str)> =
            vec![("", if cache { "DEFAULT CACHE FOLDER" } else { "DEFAULT (APPDATA ON C:)" })];
        for (letter, free_gb) in fixed_drives() {
            let path = if cache { format!("{letter}:\\leila-cache") } else { format!("{letter}:\\leila") };
            let shown = format!("{} ({free_gb} GB FREE)", shown_folder(&path));
            all.push((leak(path), leak(shown)));
        }
        let picked = picked_folder(if cache { CACHE_ROW } else { HOME_ROW });
        if !picked.is_empty() && !all.iter().any(|(v, _)| v.eq_ignore_ascii_case(&picked)) {
            let shown = shown_folder(&picked);
            all.push((leak(picked), leak(shown)));
        }
        Box::leak(all.into_boxed_slice())
    })
}

#[cfg(windows)]
fn fixed_drives() -> Vec<(char, u64)> {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut all = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        let mut free = 0u64;
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
            continue;
        }
        all.push((letter, free >> 30));
    }
    all
}

#[cfg(not(windows))]
fn fixed_drives() -> Vec<(char, u64)> {
    Vec::new()
}

fn save_folders(picked: &[(&str, String)]) -> io::Result<()> {
    let Some(file) = folders_file() else { return Err(io::Error::other("no %LOCALAPPDATA%")) };
    let mut lines = folder_lines();
    let (home, cache) = folders_in_use();
    for (row, value) in picked {
        let Some((_, key, from)) = FOLDER_KEYS.iter().find(|(r, _, _)| r == row) else { continue };
        lines.retain(|(k, _)| k != key);
        lines.push(((*key).to_owned(), value.clone()));
        let now = if *row == HOME_ROW { Some(&home) } else { cache.as_ref() };
        if let Some(now) = now && !lines.iter().any(|(k, _)| k == from) {
            lines.push(((*from).to_owned(), now.display().to_string()));
        }
    }
    if let Some(cache) = cache
        && picked.iter().any(|(r, _)| *r == HOME_ROW)
        && !lines.iter().any(|(k, _)| k == "MOVE_CACHE_FROM")
    {
        lines.push(("MOVE_CACHE_FROM".to_owned(), cache.display().to_string()));
    }
    let mut text = String::from("# The folders picked in F1 (TOOLS). Empty: the default.\r\n");
    for (k, v) in &lines {
        text.push_str(&format!("{k}={v}\r\n"));
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_whole(&file, text.as_bytes())
}

const ADAPTER: &str = "LEILA_ADAPTER";

fn adapters() -> &'static [(&'static str, &'static str)] {
    static ALL: std::sync::OnceLock<&'static [(&'static str, &'static str)]> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let mut all: Vec<(&'static str, &'static str)> = vec![("", "AUTO")];
        #[cfg(windows)]
        unsafe {
            use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
            if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
                for i in 0.. {
                    let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                    let Ok(desc) = adapter.GetDesc1() else { continue };
                    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || (desc.DedicatedVideoMemory as u64) < (2 << 30) {
                        continue;
                    }
                    let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                    let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_owned();
                    if all.iter().any(|(v, _)| *v == name) {
                        continue;
                    }
                    let gb = (desc.DedicatedVideoMemory as u64 + (512 << 20)) >> 30;
                    let shown = format!("{} {gb} GB", name.trim_start_matches("NVIDIA ").trim_start_matches("GeForce ").to_ascii_uppercase());
                    all.push((Box::leak(name.into_boxed_str()), Box::leak(shown.into_boxed_str())));
                }
            }
        }
        Box::leak(all.into_boxed_slice())
    })
}

const SHARPEN: &str = crate::sharpen::SWITCH;
const SHARPENER: &str = crate::sharpen::SHARPENER;
const ON_UNSET: &[(&str, &str)] = &[("1", "ON"), ("", "OFF")];
const UNSET_ON: &[(&str, &str)] = &[("", "OFF"), ("1", "ON")];
const SHOWN_HIDDEN: &[(&str, &str)] = &[("", "SHOWN"), ("0", "HIDDEN")];
const STAGES: &[(&str, &str)] = &[("2", "2"), ("1", "1"), ("0", "0 OFF")];
const ABOUT_SHADOW_LIFT: [&str; 3] = [
    "BRIGHTENS DARK SCENE PIXELS BEFORE THE INTERFACE.",
    "0% IS OFF, 100% IS THE MAXIMUM GRAY LIFT.",
    "APPLIES LIVE AND SAVES WITHOUT RESTARTING.",
];

const PRESET_ROWS: &[&str] = &[
    "LEILA_MENU_CONSOLE",
    X_RES,
    S_RES,
    DLSS,
    RT,
    "LEILA_AMBIENT",
    "LEILA_AMBIENT_SPECULAR",
    "LEILA_AMBIENT_AIR",
    "LEILA_PAINTED_EVERY",
    "LEILA_TEXTURE_QUALITY",
];

#[rustfmt::skip]
const PRESETS: &[(&str, &[(&str, &str)])] = &[
    ("ultra", &[("LEILA_MENU_CONSOLE", "series-s"), (S_RES, "540"), (X_RES, "1080to1440"), (DLSS, "performance"), (RT, "off"),
        ("LEILA_AMBIENT", ""), ("LEILA_AMBIENT_SPECULAR", ""), ("LEILA_AMBIENT_AIR", ""), ("LEILA_PAINTED_EVERY", ""), ("LEILA_TEXTURE_QUALITY", "low")]),
    ("low", &[("LEILA_MENU_CONSOLE", "series-s"), (S_RES, "540"), (X_RES, "1080to1440"), (DLSS, "performance"), (RT, "off"),
        ("LEILA_AMBIENT", "0.8"), ("LEILA_AMBIENT_SPECULAR", "1"), ("LEILA_AMBIENT_AIR", "1"), ("LEILA_PAINTED_EVERY", ""), ("LEILA_TEXTURE_QUALITY", "half")]),
    ("medium", &[("LEILA_MENU_CONSOLE", "series-s"), (S_RES, "720"), (X_RES, "1080to1440"), (DLSS, "quality"), (RT, "off"),
        ("LEILA_AMBIENT", "0.8"), ("LEILA_AMBIENT_SPECULAR", "1"), ("LEILA_AMBIENT_AIR", "1"), ("LEILA_PAINTED_EVERY", ""), ("LEILA_TEXTURE_QUALITY", "half")]),
    ("high", &[("LEILA_MENU_CONSOLE", "series-x"), (X_RES, "1080to1440"), (S_RES, "720"), (DLSS, "quality"), (RT, "off"),
        ("LEILA_AMBIENT", "0.8"), ("LEILA_AMBIENT_SPECULAR", "1"), ("LEILA_AMBIENT_AIR", "1"), ("LEILA_PAINTED_EVERY", ""), ("LEILA_TEXTURE_QUALITY", "medium")]),
    ("veryhigh", &[("LEILA_MENU_CONSOLE", "series-x"), (X_RES, "1440"), (S_RES, "720"), (DLSS, "dlaa"), (RT, "software"),
        ("LEILA_AMBIENT", "0.8"), ("LEILA_AMBIENT_SPECULAR", "1"), ("LEILA_AMBIENT_AIR", "1"), ("LEILA_PAINTED_EVERY", ""), ("LEILA_TEXTURE_QUALITY", "")]),
    ("max", &[("LEILA_MENU_CONSOLE", "series-x"), (X_RES, "4k"), (S_RES, "720"), (DLSS, "dlaa"), (RT, "software"),
        ("LEILA_AMBIENT", "0.8"), ("LEILA_AMBIENT_SPECULAR", "1"), ("LEILA_AMBIENT_AIR", "1"), ("LEILA_PAINTED_EVERY", "4"), ("LEILA_TEXTURE_QUALITY", "")]),
];

#[rustfmt::skip]
const ITEMS: &[Item] = &[
    Item { var: PRESET, label: "PRESETS", values: &[("custom", "CUSTOM"), ("ultra", "ULTRA PERF. (EXPERIMENTAL)"), ("low", "LOW"), ("medium", "MEDIUM"), ("high", "HIGH"), ("veryhigh", "VERY HIGH"), ("max", "MAX (HIGHEST QUALITY)")], live: false },
    Item { var: PAGE, label: "PAGE", values: &[("picture", "PICTURE"), ("lighting", "LIGHTING"), ("memory", "MEMORY"), ("framegen", "FRAME GENERATION"), ("display", "DISPLAY AND INFO"), ("stats", "STATS PANEL"), ("controls", "CONTROLS"), ("tools", "TOOLS (SHADERS, SAVES, RESET)"), ("advanced", "ADVANCED (FOR TESTS)")], live: false },
    Item { var: X_RES, label: "RESOLUTION", values: &[("1440", "2560X1440"), ("1080to1440", "1920X1080 TO 2560X1440"), ("4k", "3840X2160")], live: false },
    Item { var: S_RES, label: "RESOLUTION", values: &[("720", "1280X720 (THE GAME)"), ("626", "1113X626"), ("540", "960X540"), ("360", "640X360 (ARMS FLICKER)")], live: false },
    Item { var: "LEILA_MENU_CONSOLE", label: "CONSOLE", values: &[("series-x", "SERIES X"), ("series-s", "SERIES S (FASTER)")], live: false },
    Item { var: S_OUT, label: "PICTURE SIZE", values: &[("", "1920X1080 (THE GAME)"), ("1440", "2560X1440"), ("4k", "3840X2160")], live: false },
    Item { var: "LEILA_MENU_DLSS", label: "DLSS", values: &[("quality", "QUALITY"), ("balanced", "BALANCED"), ("performance", "PERFORMANCE"), ("ultraperformance", "ULTRA PERF. (EXPERIMENTAL)"), ("dlaa", "DLAA (NATIVE)"), ("off", "OFF")], live: false },
    Item { var: "LEILA_MENU_FRAMEGEN", label: "FRAME GENERATION", values: &[("0", "OFF"), ("2", "2X"), ("3", "3X"), ("4", "4X"), ("5", "5X"), ("6", "6X (MOST)")], live: false },
    Item { var: "LEILA_MENU_FG_TYPE", label: "FRAME GEN TYPE", values: &[("auto", "AUTO"), ("dlss", "DLSS"), ("fsr", "FSR 3 (OLDER CARDS)"), ("fsr4", "FSR 4 (EXPERIMENTAL)")], live: false },
    Item { var: "LEILA_MOVIE_GATE", label: "FRAME GEN PAUSED IN MOVIES", values: UNSET_ON, live: false },
    Item { var: MFG, label: "MFG UNLOCKER (MOD, RTX 20/30)", values: UNSET_ON, live: false },
    Item { var: FORCE_MFG, label: "FORCE 3X ON RTX 40 (MOD)", values: UNSET_ON, live: false },
    Item { var: "LEILA_MENU_FPS", label: "FRAME RATE CAP", values: &[("1000", "NONE"), ("120", "120"), ("60", "60"), ("30", "30 (THE GAME)")], live: false },
    Item { var: "LEILA_FPS_LINE", label: "FPS AT THE TOP", values: &[("1", "ON"), ("0", "OFF")], live: true },
    Item { var: HUD_SIDE, label: "FPS AND STATS POSITION", values: &[("left", "TOP LEFT"), ("right", "TOP RIGHT")], live: true },
    Item { var: "LEILA_PANEL", label: "STATS PANEL (F3)", values: &[("0", "OFF"), ("1", "ON")], live: true },
    Item { var: "LEILA_PANEL_SEE", label: "SEE-THROUGH", values: &[("", "OFF (SOLID)"), ("25", "25%"), ("50", "50%"), ("75", "75%")], live: true },
    Item { var: "LEILA_PANEL_FPS", label: "FPS AND FRAME TIME", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_GAME", label: "CONSOLE AND BUILD", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_PICTURE", label: "RESOLUTION, DLSS, RAYS", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_GPU", label: "GPU TIME AND DRAWS", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_MEMORY", label: "GAME RAM AND VRAM", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_CPU", label: "CPU USE AND FREE RAM", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_SPECS", label: "PC SPECS (CPU, RAM, GPU)", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_GRAPHS", label: "GRAPHS", values: SHOWN_HIDDEN, live: true },
    Item { var: "LEILA_PANEL_COST", label: "WHAT THE PANEL COSTS", values: UNSET_ON, live: true },
    Item { var: "LEILA_FULLSCREEN", label: "FULLSCREEN (NO BORDER)", values: UNSET_ON, live: false },
    Item { var: "LEILA_HDR", label: "HDR (TURN ON WINDOWS HDR)", values: UNSET_ON, live: false },
    Item { var: "LEILA_CONTROLS", label: "CONTROLS", values: &[("", "AUTO"), ("keyboard", "KEYBOARD"), ("gamepad", "GAMEPAD"), ("dualsense", "DUALSENSE (NATIVE)")], live: false },
    Item { var: "LEILA_MOUSE_CAPTURE", label: "MOUSE CAPTURE", values: UNSET_ON, live: false },
    Item { var: "LEILA_MNK", label: "MOUSE AND KEYBOARD", values: UNSET_ON, live: false },
    Item { var: BINDS, label: "KEY BINDINGS", values: &[("", "ENTER OPENS")], live: false },
    Item { var: "LEILA_VEHICLE_AUTO_CENTER", label: "VEHICLE AUTO-CENTER", values: UNSET_ON, live: true },
    Item { var: "LEILA_KEY_STICK_MENU", label: "MAP KEY SPEED", values: &[("0.25", "0.25"), ("0.4", "0.4"), ("", "0.5 (DEFAULT)"), ("0.75", "0.75"), ("1", "1 (FULL)")], live: true },
    Item { var: "LEILA_IME_ENGLISH", label: "ENGLISH KEYBOARD", values: UNSET_ON, live: false },
    Item { var: ADAPTER, label: "GPU", values: &[("", "AUTO")], live: false },
    Item { var: "LEILA_DLSS_PRESET", label: "DLSS MODEL", values: &[("", "DEFAULT"), ("auto", "AUTO (BY MODE)"), ("k", "K"), ("j", "J"), ("m", "M"), ("l", "L")], live: false },
    Item { var: SHARPEN, label: "SHARPEN AMOUNT", values: &[("0", "OFF"), ("0.05", "0.05"), ("0.1", "0.1"), ("0.15", "0.15"), ("0.2", "0.2"), ("0.25", "0.25"), ("0.3", "0.3"), ("0.35", "0.35"), ("0.4", "0.4"), ("0.45", "0.45"), ("0.5", "0.5"), ("0.55", "0.55"), ("0.6", "0.6"), ("0.65", "0.65"), ("0.7", "0.7"), ("0.75", "0.75"), ("0.8", "0.8"), ("0.85", "0.85"), ("0.9", "0.9"), ("0.95", "0.95"), ("1", "1.0"), ("1.1", "1.1"), ("1.2", "1.2"), ("1.3", "1.3"), ("1.4", "1.4"), ("1.5", "1.5"), ("1.6", "1.6"), ("1.7", "1.7"), ("1.8", "1.8"), ("1.9", "1.9"), ("2", "2.0 (MAX)")], live: true },
    Item { var: SHARPENER, label: "SHARPENER", values: &[("", "NIS"), ("cas", "CAS")], live: true },
    Item { var: "LEILA_AMBIENT", label: "LIGHT ESTIMATE", values: &[("0.8", "0.8"), ("1", "1"), ("0.5", "0.5"), ("", "OFF")], live: false },
    Item { var: "LEILA_SHADOW_LIFT", label: "GRAY SHADOW LIFT", values: &[("0", "0% (OFF)"), ("0.03", "10%"), ("0.06", "20%"), ("0.09", "30%"), ("0.12", "40%"), ("0.15", "50%"), ("0.18", "60%"), ("0.21", "70%"), ("0.24", "80%"), ("0.27", "90%"), ("0.3", "100% (MAX)")], live: true },
    Item { var: "LEILA_PROBE_NEUTRAL", label: "NEUTRAL PROBE LIGHT", values: &[("0.3", "ON"), ("0", "OFF")], live: false },
    Item { var: "LEILA_AMBIENT_SPECULAR", label: "REFLECTION ESTIMATE", values: ON_UNSET, live: false },
    Item { var: "LEILA_AMBIENT_AIR", label: "FOG CAP", values: &[("0.5", "0.5"), ("0.6", "0.6"), ("0.75", "0.75"), ("1", "1"), ("1.5", "1.5"), ("2", "2"), ("", "NONE")], live: false },
    Item { var: RT, label: "RAY TRACING", values: &[("off", "OFF"), ("software", "SOFTWARE"), ("hardware", "HARDWARE (EXPERIMENTAL)")], live: false },
    Item { var: "LEILA_WATER_LIGHT", label: "WATER LIGHT", values: UNSET_ON, live: false },
    Item { var: "LEILA_LEAVE_OUT", label: "FACE RELOCATION AND HEAT HAZE", values: &[("02384a60fda6f2d0,731a39171b568298", "LEFT OUT"), ("", "RUN (SLOWER, SMEARS)")], live: false },
    Item { var: "LEILA_EARLY_DEPTH", label: "EARLY DEPTH TEST", values: ON_UNSET, live: false },
    Item { var: "LEILA_WC_NO_BACK", label: "SKIP BIG COPY-BACKS", values: ON_UNSET, live: false },
    Item { var: "LEILA_INPLACE_VIEW", label: "CARD READS GAME MEMORY", values: &[("", "OFF (COPIES)"), ("1", "PART"), ("2", "PART AND BUFFERS")], live: false },
    Item { var: "LEILA_VRAM_BUDGET_MB", label: "VIDEO MEMORY LIMIT", values: &[("", "AUTO"), ("4096", "4 GB"), ("6144", "6 GB"), ("8192", "8 GB"), ("10240", "10 GB"), ("12288", "12 GB")], live: false },
    Item { var: "LEILA_SOFT_VIEWS", label: "SOFT VIEWS (NO CUT FREEZES)", values: &[("copies", "ON"), ("", "OFF")], live: false },
    Item { var: "LEILA_TEXTURE_NO_WAIT", label: "TEXTURE NO WAIT", values: ON_UNSET, live: false },
    Item { var: "LEILA_TEXTURE_QUALITY", label: "TEXTURE QUALITY", values: &[("", "FULL"), ("high", "HIGH (LESS VIDEO MEMORY)"), ("medium", "MEDIUM (LESS VIDEO MEMORY)"), ("half", "HALF (LESS STILL)"), ("low", "LOW (QUARTER SIZE, LEAST)")], live: false },
    Item { var: "LEILA_PAINTED_EVERY", label: "REPAINTED TEXTURES", values: &[("", "OFF"), ("1", "EVERY FRAME"), ("4", "EVERY 4 FRAMES")], live: false },
    Item { var: "LEILA_RELAY", label: "RELAY (SPEED, TRIANGLES)", values: STAGES, live: false },
    Item { var: "LEILA_CARD_STEPS", label: "CARD STEPS", values: STAGES, live: false },
    Item { var: "LEILA_PLACED_FILLS", label: "CONSTANTS AFTER PLACED COPIES", values: UNSET_ON, live: false },
    Item { var: "LEILA_NARROW_BARRIERS", label: "NARROW GPU BARRIERS", values: UNSET_ON, live: false },
    Item { var: "LEILA_INDIRECT_BATCH", label: "INDIRECT BATCH", values: STAGES, live: false },
    Item { var: "LEILA_CARD_BUFFERS_MIN_KB", label: "CARD COMPARES FROM (KB)", values: &[("64", "64"), ("1024", "1024")], live: false },
    Item { var: "LEILA_PORT_CONSTANTS", label: "CONSTANTS HEAP IN PLACE", values: UNSET_ON, live: false },
    Item { var: "LEILA_THIN", label: "THIN LISTS", values: ON_UNSET, live: false },
    Item { var: "LEILA_JOIN_PARTS", label: "JOIN PARTS", values: &[("8", "8"), ("", "1 (OFF)")], live: false },
    Item { var: "LEILA_ASYNC_SUBMIT", label: "ASYNC SUBMIT (FRAME GEN WITHOUT THIN)", values: UNSET_ON, live: false },
    Item { var: HOME_ROW, label: "LEILA FOLDER", values: &[("", "DEFAULT (APPDATA ON C:)")], live: false },
    Item { var: CACHE_ROW, label: "SHADER CACHE FOLDER", values: &[("", "DEFAULT CACHE FOLDER")], live: false },
];
fn about_hdr(display: super::hdr::DisplayHdr) -> Option<([&'static str; 3], Rgb)> {
    use super::hdr::DisplayHdr;
    Some(match display {
        DisplayHdr::On(nits) => {
            static LINES: std::sync::Mutex<Vec<(u32, &'static str)>> = std::sync::Mutex::new(Vec::new());
            let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
            let first = match lines.iter().find(|(n, _)| *n == nits) {
                Some((_, line)) => *line,
                None => {
                    let line: &'static str = Box::leak(format!("THIS DISPLAY: HDR IS ON IN WINDOWS, PEAK {nits} NITS.").into_boxed_str());
                    lines.push((nits, line));
                    line
                }
            };
            ([first, "ON: THE GAME RENDERS HDR FOR IT. OFF: SDR, AS BEFORE.", ""], theme::CYAN)
        }
        DisplayHdr::Off => (
            [
                "THIS DISPLAY CAN DO HDR, BUT HDR IS OFF IN WINDOWS.",
                "TURN IT ON (WIN+ALT+B, OR SETTINGS > DISPLAY > HDR),",
                "ELSE THE GAME RENDERS SDR, WHAT THIS ROW SAYS.",
            ],
            theme::AMBER,
        ),
        DisplayHdr::Unable => (
            ["THIS DISPLAY CANNOT DO HDR: THE GAME RENDERS SDR,", "WHAT THIS ROW SAYS.", ""],
            theme::AMBER,
        ),
        DisplayHdr::Unknown => return None,
    })
}

fn about_item(var: &str) -> [&'static str; 3] {
    match var {
        PAGE => [
            "WHICH ROWS ARE SHOWN: LEFT AND RIGHT TURN THE PAGE.",
            "PICTURE, LIGHTING, MEMORY, FRAME GENERATION, DISPLAY,",
            "STATS PANEL, CONTROLS, TOOLS, AND ADVANCED SWITCHES.",
        ],
        "LEILA_PANEL_FPS" => [
            "FRAMES A SECOND, HOW LONG A FRAME TAKES, AND THE",
            "LONGEST FRAME LATELY (A STUTTER SHOWS UP THERE).",
            "",
        ],
        "LEILA_PANEL_GAME" => [
            "WHICH CONSOLE THE GAME THINKS IT RUNS ON (SERIES X OR S)",
            "AND WHICH BUILD OF LEILA THIS IS.",
            "",
        ],
        "LEILA_PANEL_PICTURE" => [
            "THE SIZE THE GAME DRAWS AT AND THE SIZE SHOWN, DLSS AND",
            "ITS MODEL, FRAME GENERATION, AND WHICH RAY TRACING RUNS.",
            "",
        ],
        "LEILA_PANEL_GPU" => [
            "HOW LONG THE GPU WORKS ON A FRAME AND HOW LONG THE GAME",
            "WAITS FOR IT. DRAWS A FRAME, AND DRAWS SKIPPED.",
            "A BUSY GPU MEANS THE GPU LIMITS YOUR FPS.",
        ],
        "LEILA_PANEL_MEMORY" => [
            "THE RAM THE GAME USES, AND THE VIDEO MEMORY IT USES",
            "OUT OF WHAT WINDOWS GIVES IT, PLUS SHARED MEMORY.",
            "",
        ],
        "LEILA_PANEL_CPU" => [
            "HOW BUSY THE CPU IS: THE GAME AND THE WHOLE PC.",
            "FREE RAM ON THE PC AND HOW MUCH MORE CAN BE COMMITTED.",
            "",
        ],
        "LEILA_PANEL_GRAPHS" => [
            "THE LAST TWO MINUTES AS GRAPHS: FPS, THE GAME CPU USE,",
            "ITS RAM AND ITS VIDEO MEMORY. BARS: SUBMIT THREAD TIME",
            "(LINE AT 30 FPS) AND WHAT FILLS VRAM. POINT AT A PART.",
        ],
        "LEILA_PANEL_COST" => [
            "HOW MANY MICROSECONDS THE PANEL ITSELF TAKES A FRAME.",
            "FOR TESTING. OFF BY DEFAULT.",
            "",
        ],
        "LEILA_PANEL_SEE" => [
            "HOW MUCH OF THE GAME SHOWS THROUGH THE STATS PANEL.",
            "ITS TEXT STAYS SOLID. CHANGES AT ONCE.",
            "",
        ],
        "LEILA_PANEL_SPECS" => [
            "THE CPU AND ITS CLOCK NOW, THE RAM AND ITS SPEED,",
            "THE GPU AND ITS VIDEO MEMORY.",
            "",
        ],
        "LEILA_INPLACE_VIEW" => [
            "ON: THE CARD READS PARTS OF THE GAME MEMORY WHERE THEY",
            "ARE, NOT A COPY. LESS PC MEMORY. MAY BE SLOWER OR NOT",
            "WORK WITH EVERY CARD. OFF: COPIES, AS BEFORE.",
        ],
        "LEILA_VRAM_BUDGET_MB" => [
            "THE MOST VIDEO MEMORY THE GAME AIMS TO USE. LOWER LEAVES",
            "ROOM FOR OTHER APPS, BUT TEXTURES MAY LOAD LATER. AUTO:",
            "WHAT WINDOWS SAYS THE CARD HAS.",
        ],
        PRESET => [
            "SETS RESOLUTION, CONSOLE, DLSS, RAY TRACING AND LIGHT.",
            "ULTRA PERFORMANCE IS EXPERIMENTAL AND MAY BE BUGGY.",
            "LEFT/RIGHT PICKS ONE, ENTER APPLIES IT. RESTART NEEDED.",
        ],
        DLSS => [
            "NVIDIA DLSS: THE GAME DRAWS A SMALLER PICTURE AND DLSS",
            "UPSCALES IT. QUALITY LOOKS BEST, PERFORMANCE IS FASTER.",
            "NEEDS AN RTX CARD. OFF: THE PICTURE AS THE GAME DRAWS IT.",
        ],
        FRAMEGEN => [
            "ADDS FRAMES MADE BETWEEN THE GAME FRAMES: SMOOTHER",
            "MOTION, A LITTLE MORE DELAY ON YOUR INPUT. 2X SHOWS TWICE",
            "THE FRAMES. 3X AND MORE NEED AN RTX 50 CARD (OR A MOD).",
        ],
        "LEILA_MENU_FG_TYPE" => [
            "WHICH FRAME GENERATION: DLSS ON RTX 40 AND LATER, OR",
            "AMD FSR 3 ON OLDER CARDS (2X ONLY). AUTO PICKS THE ONE",
            "YOUR CARD RUNS.",
        ],
        "LEILA_MOVIE_GATE" => [
            "ON: FRAME GENERATION PAUSES WHILE THE GAME PLAYS A MOVIE.",
            "IN THE WORLD THE GAME WORKS ON A MOVIE NEARLY EVERY FRAME,",
            "SO ON MAY LEAVE FRAME GENERATION OFF THE WHOLE TIME.",
        ],
        "LEILA_MENU_FPS" => [
            "THE MOST FRAMES A SECOND SHOWN. 30 IS WHAT THE GAME RUNS",
            "AT ON THE CONSOLE. A CAP KEEPS FRAMES EVEN AND THE CARD",
            "COOLER. NONE: AS MANY AS THE PC MAKES.",
        ],
        "LEILA_FPS_LINE" => [
            "THE LINE AT THE TOP OF THE SCREEN WITH THE FRAME RATE",
            "AND THE TIME EACH FRAME TAKES.",
            "",
        ],
        HUD_SIDE => [
            "WHERE THE FRAME-RATE LINE AND THE STATS PANEL SIT: THE",
            "TOP LEFT CORNER, OR THE TOP RIGHT IF THE GAME SHOWS",
            "SOMETHING OF ITS OWN ON THE LEFT.",
        ],
        "LEILA_PANEL" => [
            "A PANEL OF NUMBERS: FRAME TIMES, CARD AND MEMORY USE,",
            "WHAT WAS SKIPPED OR IS WAITED FOR. F3 TURNS IT ON OR",
            "OFF WHILE YOU PLAY.",
        ],
        "LEILA_FULLSCREEN" => [
            "ON: THE GAME FILLS THE SCREEN IN A WINDOW WITH NO BORDER.",
            "OFF: A NORMAL WINDOW YOU CAN MOVE AND RESIZE.",
            "",
        ],
        "LEILA_HDR" => [
            "ON: THE GAME RENDERS HDR FOR YOUR SCREEN'S BRIGHTNESS.",
            "TURN ON HDR IN WINDOWS FIRST. OFF: SDR, AS BEFORE.",
            "",
        ],
        "LEILA_CONTROLS" => [
            "AUTO: CONTROLLER PROMPTS, KEYBOARD ONES WHEN MOUSE AND",
            "KEYBOARD IS ON. GAMEPAD, DUALSENSE: CONTROLLERS ONLY,",
            "DUALSENSE WITH PS PROMPTS. KEYBOARD: KEYS AND MOUSE ALWAYS.",
        ],
        "LEILA_MOUSE_CAPTURE" => [
            "ON: THE MOUSE STAYS IN THE GAME WINDOW AND ITS POINTER",
            "IS HIDDEN WHILE YOU PLAY. OFF: THE POINTER STAYS FREE.",
            "",
        ],
        "LEILA_MNK" => [
            "ON: PLAY WITH A KEYBOARD AND MOUSE (THE KEYS ARE IN KEY",
            "BINDINGS), AND THE GAME SHOWS KEYBOARD PROMPTS.",
            "OFF: CONTROLLERS ONLY, WITH CONTROLLER PROMPTS.",
        ],
        BINDS => [
            "ENTER OPENS THE LIST OF ACTIONS AND THEIR KEYS, TO PUT",
            "ANOTHER KEY OR MOUSE BUTTON ON ONE. NEEDS MOUSE AND",
            "KEYBOARD ON.",
        ],
        "LEILA_VEHICLE_AUTO_CENTER" => [
            "ON: THE GAME SWINGS THE CAMERA BACK BEHIND A VEHICLE",
            "YOU DRIVE. OFF: THE CAMERA STAYS WHERE YOU TURNED IT.",
            "",
        ],
        "LEILA_KEY_STICK_MENU" => [
            "HOW FAR THE KEYS PUSH THE STICK IN THE MAP AND MENUS, SO",
            "WASD MOVES THE SELECTION SLOWER. 1 IS FULL SPEED, AS THE",
            "GAME HAS IT. DEFAULT 0.5. ON FOOT KEYS ARE NOT CHANGED.",
        ],
        "LEILA_IME_ENGLISH" => [
            "ON: AN ENGLISH KEYBOARD LAYOUT IS USED IN THE GAME",
            "WINDOW, SO ANOTHER LANGUAGE INPUT DOES NOT TAKE THE KEYS.",
            "",
        ],
        HOME_ROW => [
            "WHERE SETTINGS, SAVES, LOGS AND DOWNLOADS ARE KEPT. THE",
            "NEXT START COPIES THEM OVER AND MOVES THE SHADER CACHE.",
            "A LEILA_HOME SET IN WINDOWS WINS OVER THIS.",
        ],
        CACHE_ROW => [
            "WHERE TRANSLATED SHADERS AND PIPELINES ARE KEPT (SEVERAL",
            "GB). THE NEXT START MOVES THE CACHE THERE. A",
            "LEILA_CACHE_DIR SET IN WINDOWS WINS OVER THIS.",
        ],
        ADAPTER => [
            "WHICH GRAPHICS CARD RUNS THE GAME, ON A PC WITH MORE",
            "THAN ONE. AUTO LETS WINDOWS AND THE GAME PICK.",
            "",
        ],
        "LEILA_MENU_CONSOLE" => [
            "WHICH CONSOLE THE GAME RUNS AS. SERIES X: MORE DETAIL AT",
            "A BIGGER SIZE. SERIES S: LESS DETAIL, SMALLER, FASTER ON",
            "SMALLER CARDS.",
        ],
        X_RES => [
            "THE SIZE THE GAME DRAWS AT (SERIES X SIZES, SERIES S HAS",
            "ITS OWN). SMALLER IS FASTER. 1080 TO 1440: DRAWN AT",
            "1920X1080, SHOWN AT 2560X1440.",
        ],
        S_RES => ABOUT_S_RES,
        S_OUT => [
            "THE PICTURE'S SIZE. LARGER NEEDS DLSS, NEXT START.",
            "3840X2160 (ULTRA PERF) MAY STRUGGLE OR CRASH ON CARDS",
            "UNDER 10 GB: IT USED 5.6 GB IN A SHORT TEST.",
        ],
        "LEILA_DLSS_PRESET" => [
            "THE DLSS MODEL THAT UPSCALES. DEFAULT: THE ONE THE GAME",
            "SHIPS WITH. AUTO: WHAT NVIDIA ADVISES FOR THE DLSS MODE.",
            "OR PICK ONE YOURSELF.",
        ],
        "LEILA_AMBIENT" => [
            "LIGHT FOR PLACES THE GAME LIGHTS WITH ITS RAY TRACING,",
            "MADE WITHOUT IT. HIGHER IS BRIGHTER IN SHADE.",
            "OFF: NONE, SO ROOMS AND SHADOWS ARE DARKER.",
        ],
        "LEILA_PROBE_NEUTRAL" => [
            "ON: PLAIN GRAY LIGHT WHERE THE LIGHT ESTIMATE HAS NONE,",
            "IN PLACE OF A COLOURED CAST. NO EFFECT WITH RAY TRACING",
            "ON OR LIGHT ESTIMATE OFF.",
        ],
        "LEILA_AMBIENT_SPECULAR" => [
            "ON: REFLECTIONS GET A STAND-IN FOR WHAT THEY WOULD SHOW,",
            "IN PLACE OF THE SKY. IT CAN TAKE ODD COLOURS: OFF IF",
            "REFLECTIONS LOOK WRONG.",
        ],
        "LEILA_AMBIENT_AIR" => [
            "THE MOST LIGHT THE FOG AND HAZE MAY HAVE. LOWER KEEPS",
            "FOG FROM GLOWING TOO BRIGHT. NONE: AS THE GAME MAKES IT.",
            "",
        ],
        RT => [
            "THE GAME LIGHT, SHADOWS AND REFLECTIONS. SOFTWARE: IN",
            "SHADERS, SLOWER BUT STEADY. HARDWARE: THE CARD'S RT CORES,",
            "EXPERIMENTAL AND MAY CRASH. OFF: LIGHT ESTIMATE STANDS IN.",
        ],
        "LEILA_WATER_LIGHT" => [
            "ON: THE WATER GETS THE LIGHT OF ITS OWN DEPTH. OFF: THE",
            "WATER IS DARKER AND BLUER, A LITTLE FASTER.",
            "",
        ],
        "LEILA_LEAVE_OUT" => [
            "LEFT OUT: TWO STEPS OF THE GAME ARE SKIPPED, THE FACE",
            "RELOCATION AND THE HEAT HAZE. FASTER, AND THEY BROKE THE",
            "PICTURE ON SOME CARDS. RUN: THE GAME DOES BOTH.",
        ],
        "LEILA_EARLY_DEPTH" => [
            "ON: PIXELS HIDDEN BEHIND OTHERS ARE DROPPED BEFORE THEY",
            "ARE COLOURED, AS ON THE CONSOLE. FASTER. OFF IS FOR",
            "TESTS.",
        ],
        "LEILA_WC_NO_BACK" => [
            "ON: WHAT SHADERS WRITE INTO BIG BUFFERS STAYS ON THE",
            "CARD, NOT COPIED BACK TO THE PC EACH FRAME. FASTER.",
            "OFF ONLY TO TEST A MISSING PART OF THE PICTURE.",
        ],
        "LEILA_SOFT_VIEWS" => [
            "ON: MEMORY THE GAME MAPS TWICE IS KEPT AS COPIES, NOT",
            "AS WINDOWS VIEWS, WHICH FROZE THE GAME AT CUTS.",
            "",
        ],
        "LEILA_TEXTURE_NO_WAIT" => [
            "ON: A TEXTURE STILL LOADING IS SHOWN WITH WHAT IS THERE,",
            "NOT WAITED FOR. FEWER STALLS, A BLURRY TEXTURE FOR A",
            "MOMENT.",
        ],
        "LEILA_TEXTURE_QUALITY" => [
            "LESS VIDEO MEMORY, BLURRIER UP CLOSE. HIGH: TEXTURES OF",
            "2048+ AT HALF SIZE. MEDIUM: 1024+ (4096+ AT A QUARTER).",
            "HALF: ALL OF 256+. LOW: 64+, 512+ AT A QUARTER. RESTART.",
        ],
        "LEILA_PAINTED_EVERY" => [
            "TEXTURES THE GAME PAINTS AGAIN WITHOUT SAYING SO ARE",
            "LOOKED AT THIS OFTEN. OFTENER SHOWS CHANGES SOONER,",
            "BUT COSTS TIME. OFF: THE USUAL CHECKS.",
        ],
        "LEILA_RELAY" => [
            "SENDS THE DRAWING OF THE GAME TO THE CARD FROM A THREAD",
            "OF OURS. HIGHER STAGES ARE FASTER, AND MAY SHOW BROKEN",
            "TRIANGLES ON SOME PCS: LOWER IT IF THEY DO.",
        ],
        "LEILA_CARD_STEPS" => [
            "STEPS THAT WAITED FOR THE CARD ON THE CPU ARE DONE ON THE",
            "CARD IN ORDER. HIGHER STAGES ARE FASTER: LOWER IT IF",
            "THE PICTURE BREAKS.",
        ],
        "LEILA_PLACED_FILLS" => [
            "ON: A FILL THAT READS WHAT A COPY JUST WROTE TAKES IT",
            "FROM THE CARD, NOT AFTER A WAIT. FASTER ON SOME PCS.",
            "",
        ],
        "LEILA_NARROW_BARRIERS" => [
            "ON: THE WAITS BETWEEN GPU WORK COVER ONLY WHAT IS USED,",
            "NOT EVERYTHING. CAN BE FASTER. A TEST: OFF IF THE",
            "PICTURE BREAKS.",
        ],
        "LEILA_INDIRECT_BATCH" => [
            "DRAWS THE GAME HAS THE CARD WORK OUT ARE SENT IN BATCHES.",
            "HIGHER STAGES BATCH MORE: FASTER. LOWER IT IF PARTS OF",
            "THE PICTURE GO MISSING.",
        ],
        "LEILA_CARD_BUFFERS_MIN_KB" => [
            "THE SMALLEST GAME BUFFER CHECKED FOR CHANGES ON THE CARD",
            "IN PLACE OF THE CPU. 64 CHECKS MORE OF THEM THERE: LESS",
            "CPU TIME, MORE CARD MEMORY.",
        ],
        "LEILA_PORT_CONSTANTS" => [
            "THE SMALL GRAPHICS HEAP OF THE GAME USED IN PLACE WHERE",
            "IT CAN BE. ON BY DEFAULT, NOT ON RTX 30 CARDS. A TEST:",
            "OFF IF THE PICTURE BREAKS.",
        ],
        "LEILA_THIN" => [
            "ON: THE DRAWING CALLS OF THE GAME ARE RECORDED ON OUR",
            "THREADS. USUALLY FASTER. FRAME GENERATION NEEDS IT, OR",
            "ASYNC SUBMIT.",
        ],
        "LEILA_JOIN_PARTS" => [
            "HOW MANY PARTS OF THE GAME WORK ARE SENT TO THE CARD AS",
            "ONE. 8 SENDS FEWER, BIGGER PIECES: LESS CPU TIME.",
            "",
        ],
        "LEILA_ASYNC_SUBMIT" => [
            "ON: WORK FOR THE CARD IS SENT FROM A THREAD OF OURS, IN",
            "ORDER. LETS FRAME GENERATION RUN WITH THIN LISTS OFF.",
            "",
        ],
        MFG => ABOUT_MFG,
        FORCE_MFG => ABOUT_FORCE_MFG,
        "LEILA_SHADOW_LIFT" => ABOUT_SHADOW_LIFT,
        SHARPEN => [
            "SHARPENS THE PICTURE DLSS MAKES, BEFORE THE INTERFACE IS",
            "DRAWN. HIGHER IS SHARPER. ONLY WITH DLSS ON. APPLIES LIVE",
            "AND SAVES. ABOVE 1.0 GOES PAST THE FILTER'S OWN MOST.",
        ],
        SHARPENER => [
            "NIS FOLLOWS EDGES. CAS SHARPENS FINE TEXTURE TOO. AMOUNT",
            "IS SHARPEN AMOUNT. CAS ONLY WORKS ON A PICTURE OF 8-BIT",
            "COLOUR (THE PRESENTED SCENE); ELSE NIS. LIVE, SAVED.",
        ],
        _ => [""; 3],
    }
}

const ABOUT_SAVE_RESTART: [&str; 3] = [
    "SAVES THESE SETTINGS AND STARTS THE GAME AGAIN WITH THEM.",
    "PROGRESS SINCE YOUR LAST GAME SAVE IS LOST.",
    "",
];
const ABOUT_SAVE_NEXT: [&str; 3] = [
    "SAVES THESE SETTINGS FOR THE NEXT START. EACH CHANGE IS",
    "SAVED AS YOU MAKE IT TOO: THIS ONLY MAKES SURE.",
    "",
];
const ABOUT_RESET: [&str; 3] = [
    "DELETES YOUR SAVED SETTINGS: THE LAUNCHER DEFAULTS COME",
    "BACK AT THE NEXT START. YOUR GAME SAVES ARE KEPT.",
    "",
];
const ABOUT_CLOSE: [&str; 3] = [
    "CLOSES THIS MENU. CHANGES ARE SAVED AS YOU MAKE THEM.",
    "",
    "",
];
const ABOUT_SAVE_QUIT: [&str; 3] = [
    "SAVES THESE SETTINGS AND CLOSES THE GAME.",
    "PROGRESS SINCE YOUR LAST GAME SAVE IS LOST.",
    "",
];
const ACTIONS: [&str; 9] = [
    "PRELOAD SHADERS (RESTARTS THE GAME)",
    "CLEAR SHADER CACHE (RESTARTS THE GAME)",
    "RESET ALL TO PLAY DEFAULTS",
    "EXPORT SAVE (TO SAVES IN THE GAME FOLDER)",
    "IMPORT SAVE (PICK FROM SAVES)",
    "CLOSE",
    "SAVE AND CLOSE GAME",
    "SAVE AND RESTART NOW",
    "SAVE FOR NEXT START",
];
const CLOSE: usize = 5;
const SAVE_QUIT: usize = 6;
const SAVE_RESTART: usize = 7;
const SAVE_NEXT: usize = 8;
const BINDS: &str = "LEILA_MENU_KEY_BINDINGS";
const BINDS_TITLE: &str = "KEY BINDINGS";
const BINDS_HINT: &str = "ESC GOES BACK";
const BINDS_HELP: &str = "UP/DOWN PICK  ENTER, THEN A KEY OR MOUSE BUTTON";
const BINDS_BACK: &str = "BACK TO THE SETTINGS";
const BINDS_OFF: &str = "TURN ON MOUSE AND KEYBOARD AND RESTART FIRST";
const BINDS_LOST: &str = "NOT CHANGED: THE GAME WINDOW WAS NOT IN FRONT";
const ABOUT_BINDS: [&str; 3] = [
    "THE KEY OR MOUSE BUTTON PRESSED REPLACES THE LINE KEYS.",
    "ESC CANCELS. LEFT/RIGHT CHANGES THE SENSITIVITY.",
    "SAVED TO BINDINGS.INI AND USED AT ONCE.",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    Play,
    Preload,
    ClearShaders,
}

impl Then {
    fn switch(self) -> &'static str {
        match self {
            Then::Play => "",
            Then::Preload => "$env:LEILA_PRELOAD='1'; ",
            Then::ClearShaders => "$env:LEILA_CLEAR_SHADERS='1'; ",
        }
    }
}

fn get(var: &str) -> String {
    std::env::var(var).unwrap_or_default()
}

fn settings_file() -> Option<std::path::PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    set("LEILA_MENU_FILE")
        .or_else(|| set("LEILA_HOME").map(|home| home.join("leila-settings.txt")))
        .or_else(|| set("LOCALAPPDATA").map(|base| base.join("leila").join("leila-settings.txt")))
}

const SCENE_DRAWS: u64 = 100;

pub(crate) fn warmup_seconds() -> Option<u64> {
    get("LEILA_WARMUP_RESTART").parse().ok().filter(|s| *s > 0)
}

fn mark_written(mark: &std::path::Path) -> bool {
    if let Some(dir) = mark.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(mark, "this leila.exe was warmed up (its first start, then a restart)\r\n").is_ok()
}

pub(crate) fn warmup_notice(seconds: u64) -> Vec<String> {
    vec![
        "FIRST START OF THIS VERSION: A ONE-TIME WARM-UP".to_owned(),
        format!("THE GAME RESTARTS BY ITSELF {seconds} SECONDS AFTER IT"),
        "LOADS INTO THE GAME (PRESS A AT THE TITLE SCREEN)".to_owned(),
        "THIS HAPPENS ONCE PER NEW VERSION, AND IS NEEDED:".to_owned(),
        "WITHOUT IT THE FIRST RUN STAYS AT ABOUT 14 FPS".to_owned(),
        String::new(),
    ]
}

fn new_console(command_line: &str, cwd: Option<&std::ffi::OsStr>) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
    let mut line: Vec<u16> = command_line.encode_utf16().chain(Some(0)).collect();
    let cwd = cwd.map(|p| p.encode_wide().chain(Some(0)).collect::<Vec<_>>());
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let made = unsafe {
        CreateProcessW(
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            cwd.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            &startup,
            &mut process,
        )
    };
    if made == 0 {
        return Err(std::io::Error::last_os_error());
    }
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

fn live(item: &Item) -> bool {
    item.live || (item.var == "LEILA_MENU_FRAMEGEN" && crate::streamline::framegen_live())
}

pub(super) fn hud_right() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(std::env::var_os(HUD_SIDE).is_some_and(|v| v == "right")))
}

pub(super) fn hud_x(right: bool, w: u32, width: u32, margin: u32) -> u32 {
    let room = width.saturating_sub(w);
    if right { room.saturating_sub(margin) } else { margin.min(room) }
}

pub(super) fn fps_line_on() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(std::env::var_os("LEILA_FPS_LINE").is_none_or(|v| v != "0")))
}

fn fps_line() -> Option<String> {
    if !fps_line_on().load(Ordering::Relaxed) {
        return None;
    }
    if super::panel::shown().load(Ordering::Relaxed) {
        return None;
    }
    let fps = f64::from(super::METER_FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
    if fps <= 0.0 {
        return None;
    }
    Some(match crate::streamline::shown_per_frame() {
        1 => format!("FPS: {fps:.1}"),
        per => format!("FPS: {fps:.1}  FG: {:.1}", fps * f64::from(per)),
    })
}

fn index_of(item: &Item, value: &str) -> Option<usize> {
    if matches!(item.var, "LEILA_SHADOW_LIFT" | SHARPEN) && value.is_empty() {
        return Some(0);
    }
    item.values().iter().position(|(v, _)| *v == value)
}

fn shown_value(item: &Item, value: &str) -> String {
    match index_of(item, value) {
        Some(i) => item.values()[i].1.to_owned(),
        None if value.is_empty() => "NOT SET".to_owned(),
        None => value.to_ascii_uppercase(),
    }
}

#[derive(Clone, Copy)]
enum MenuKey {
    Keyboard(u16),
    Pad(u16),
}

static MENU_KEYS: Mutex<Vec<MenuKey>> = Mutex::new(Vec::new());

static PAD_TOGGLES: AtomicUsize = AtomicUsize::new(0);
static PAD_GENERATION: AtomicUsize = AtomicUsize::new(0);

pub fn settings_pad_capture() -> (bool, bool) {
    let pending = PAD_TOGGLES.load(Ordering::Acquire) != 0;
    (crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed), pending)
}

pub fn settings_pad_key(key: Option<u16>) {
    let mut keys = MENU_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    match key {
        Some(vk) => {
            if vk == VK_F1 {
                PAD_TOGGLES.fetch_add(1, Ordering::Relaxed);
            }
            keys.push(MenuKey::Pad(vk));
        }
        None => {
            PAD_GENERATION.fetch_add(1, Ordering::Release);
            keys.retain(|key| {
                if matches!(key, MenuKey::Pad(VK_F1)) {
                    PAD_TOGGLES.fetch_sub(1, Ordering::Release);
                }
                matches!(key, MenuKey::Keyboard(_))
            });
        }
    }
}

fn focused() -> bool {
    let mut process = 0;
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        GetWindowThreadProcessId(hwnd, Some(&mut process));
    }
    process == std::process::id()
}

const REPEAT_DELAY: Duration = Duration::from_millis(300);
const REPEAT_EVERY: Duration = Duration::from_millis(60);

fn presses_due(held: Duration, repeats: bool) -> u32 {
    if !repeats || held < REPEAT_DELAY {
        return 1;
    }
    2 + ((held - REPEAT_DELAY).as_millis() / REPEAT_EVERY.as_millis()) as u32
}

fn key_press(held: &mut Option<(Instant, u32)>, down: bool, now: Instant, repeats: bool) -> bool {
    if !down {
        *held = None;
        return false;
    }
    match held {
        None => {
            *held = Some((now, if repeats { 1 } else { u32::MAX }));
            true
        }
        Some((_, made)) if !repeats => {
            *made = u32::MAX;
            false
        }
        Some((since, made)) => {
            let due = presses_due(now.saturating_duration_since(*since), true);
            let press = due > *made;
            *made = (*made).max(due);
            press
        }
    }
}

fn watch_keys() {
    static WATCH: std::sync::Once = std::sync::Once::new();
    WATCH.call_once(|| {
        let _ = std::thread::Builder::new().name("settings menu keys".into()).spawn(|| {
            const WATCHED: [u16; 9] = [VK_F1, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON];
            let ours = focused();
            let now = Instant::now();
            let mut held: [Option<(Instant, u32)>; WATCHED.len()] = [None; WATCHED.len()];
            for (i, &vk) in WATCHED.iter().enumerate() {
                if ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0 {
                    held[i] = Some((now, u32::MAX));
                }
            }
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let ours = focused();
                let open = Menu::open();
                let now = Instant::now();
                for (i, &vk) in WATCHED.iter().enumerate() {
                    let down = ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                    let is_mouse = vk == VK_LBUTTON || vk == VK_RBUTTON;
                    let repeats = open && matches!(vk, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT);
                    if key_press(&mut held[i], down, now, repeats) && (!is_mouse || open) {
                        MENU_KEYS.lock().unwrap_or_else(|e| e.into_inner()).push(MenuKey::Keyboard(vk));
                    }
                }
            }
        });
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    pct: u32,
    width: u32,
    height: u32,
    bar: u32,
    pad: u32,
    title_y: u32,
    title_px: u32,
    hint_y: u32,
    hint_px: u32,
    help_y: u32,
    help_px: u32,
    divider_y: u32,
    rows_y: u32,
    row_h: u32,
    row_x0: u32,
    row_x1: u32,
    row_text: u32,
    row_px: u32,
    label_x: u32,
    value_x: u32,
    step_x: u32,
    mark_px: u32,
    footer_y: u32,
    about_y: u32,
    foot_step: u32,
    note_y: u32,
    repo_y: u32,
    foot_px: u32,
}

impl Layout {
    fn new(pct: u32) -> Layout {
        let lp = layout_scale(pct);
        let u = |base: u32| s(base, lp);
        let bar = u(3);
        let title_y = bar + u(10);
        let divider_y = bar + u(51);
        let rows_y = divider_y + u(6);
        let row_h = u(21);
        let footer_y = rows_y + ROWS as u32 * row_h + u(18);
        let about_y = footer_y + u(7);
        let foot_step = u(14);
        let note_y = about_y + 3 * foot_step;
        let repo_y = note_y + u(20);
        let row_px = text_px(13, pct);
        let value_x = u(366);
        Layout {
            pct,
            width: u(676),
            height: repo_y + u(29),
            bar,
            pad: u(16),
            title_y,
            title_px: text_px(17, pct),
            hint_y: title_y + u(3),
            hint_px: text_px(12, pct),
            help_y: title_y + u(23),
            help_px: text_px(11, pct),
            divider_y,
            rows_y,
            row_h,
            row_x0: u(10),
            row_x1: u(676) - u(10),
            row_text: u(2),
            row_px,
            label_x: u(22),
            value_x,
            step_x: value_x + row_px * 11 / 10,
            mark_px: text_px(11, pct),
            footer_y,
            about_y,
            foot_step,
            note_y,
            repo_y,
            foot_px: text_px(11, pct),
        }
    }

    fn band(&self, slot: usize) -> (u32, u32) {
        let top = self.rows_y + slot as u32 * self.row_h;
        (top, top + self.row_h)
    }

    fn slot_at(&self, (x, y): (u32, u32)) -> Option<usize> {
        if x < self.row_x0 || x >= self.row_x1 {
            return None;
        }
        let slot = (y.checked_sub(self.rows_y)? / self.row_h) as usize;
        (slot < ROWS).then_some(slot)
    }

    fn placed(&self, (width, height): (u32, u32)) -> (u32, u32, u32, u32) {
        let (w, h) = (self.width.min(width), self.height.min(height));
        ((width - w) / 2, (height - h) / 2, w, h)
    }

    fn pill(&self) -> (u32, u32, u32) {
        let lp = layout_scale(self.pct);
        (s(340, lp).min(self.width), s(30, lp), s(10, lp))
    }
}

fn client_to_backbuffer(cx: i32, cy: i32, client_w: i32, client_h: i32, width: u32, height: u32) -> Option<(u32, u32)> {
    if client_w <= 0 || client_h <= 0 || width == 0 || height == 0 {
        return None;
    }
    if cx < 0 || cy < 0 || cx >= client_w || cy >= client_h {
        return None;
    }
    let bx = ((cx as u64 * u64::from(width)) / client_w as u64) as u32;
    let by = ((cy as u64 * u64::from(height)) / client_h as u64) as u32;
    Some((bx.min(width - 1), by.min(height - 1)))
}

pub(super) fn cursor_on((width, height): (u32, u32)) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut process));
        if process != std::process::id() {
            return None;
        }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_err() {
            return None;
        }
        client_to_backbuffer(pt.x, pt.y, rect.right - rect.left, rect.bottom - rect.top, width, height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BoxHit {
    row: usize,
    x: u32,
}

fn hit_test_menu_box(
    (bx, by): (u32, u32),
    (width, height): (u32, u32),
    layout: &Layout,
    first_slot: usize,
    visible_rows: &[usize],
) -> Option<BoxHit> {
    if width == 0 || height == 0 {
        return None;
    }
    let (box_x, box_y, w, h) = layout.placed((width, height));
    if bx < box_x || bx >= box_x + w || by < box_y || by >= box_y + h {
        return None;
    }
    let at = (bx - box_x, by - box_y);
    let slot = layout.slot_at(at)?;
    let &row = visible_rows.get(slot.checked_sub(first_slot)?)?;
    Some(BoxHit { row, x: at.0 })
}

fn setting_step(layout: &Layout, x: u32) -> isize {
    if x < layout.step_x { -1 } else { 1 }
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Setting { label: &'static str, value: String, colour: Rgb, mark: &'static str },
    Bind { label: &'static str, value: String },
    Line { text: String, colour: Rgb, strong: bool },
}

#[derive(Clone, Debug, PartialEq)]
struct View {
    title: &'static str,
    hint: &'static str,
    help: &'static str,
    lead: Option<&'static str>,
    rows: Vec<Row>,
    picked: Option<usize>,
    about: [&'static str; 3],
    about_colour: Rgb,
    note: String,
}

impl View {
    fn first_slot(&self) -> usize {
        usize::from(self.lead.is_some())
    }

    #[cfg(test)]
    fn lines(&self) -> Vec<String> {
        let mut out = vec![format!("{}  {}", self.title, self.hint), self.help.to_owned(), String::new()];
        out.extend(self.lead.map(|lead| format!("  {lead}")));
        for (i, row) in self.rows.iter().enumerate() {
            let cursor = if self.picked == Some(i) { '>' } else { ' ' };
            let line = match row {
                Row::Setting { label, value, mark, .. } => {
                    format!("{cursor} {label:<27} < {value} >{}{mark}", if mark.is_empty() { "" } else { " " })
                }
                Row::Bind { label, value } => format!("{cursor} {label:<27} {value}"),
                Row::Line { text, .. } => format!("{cursor} {text}"),
            };
            out.push(line.chars().take(COLUMNS as usize).collect());
        }
        while out.len() < 3 + ROWS {
            out.push(String::new());
        }
        out.push(String::new());
        out.extend(self.about.iter().map(|l| (*l).to_owned()));
        out.push(self.note.clone());
        out.push(REPO.to_owned());
        out
    }
}

fn value_colour(var: &str, shown: &str) -> Rgb {
    if var == PAGE {
        return theme::PINK;
    }
    match shown {
        "ON" | "SHOWN" | "2X" | "3X" | "4X" | "5X" | "6X (MOST)" => theme::MINT,
        "OFF" | "HIDDEN" | "NONE" | "0% (OFF)" | "OFF (SOLID)" | "0 OFF" | "1 (OFF)" | "NOT SET" => theme::MUTED,
        _ if matches!(var, PRESET | DLSS | X_RES | S_RES | CONSOLE | BINDS) => theme::CYAN,
        _ => theme::TEXT,
    }
}

fn action_colour(action: usize, picked: bool) -> Rgb {
    match action {
        SAVE_RESTART | SAVE_QUIT => theme::PINK,
        SAVE_NEXT | EXPORT | IMPORT => theme::CYAN,
        CLEAR | RESET => theme::AMBER,
        _ if picked => theme::TEXT,
        _ => theme::LABEL,
    }
}

fn render(view: &View, layout: &Layout) -> Option<Canvas> {
    let l = layout;
    let mut c = Canvas::new(l.width, l.height)?;
    let (line, shade) = (border(l.pct), shadow(l.pct));
    let (left, right) = (l.pad as i32, (l.width - l.pad) as i32);
    let lp = layout_scale(l.pct);

    c.leila_frame(l.width, l.height, l.pct);
    let u = |base: u32| s(base, lp);
    let mark = u(38);
    c.round_gradient(l.pad, l.bar + u(6), l.pad + mark, l.bar + u(6) + mark, u(9), theme::PINK, theme::CYAN, 0.22);
    c.logo(l.pad + u(3), l.bar + u(9), mark - u(6));
    let text_x = (l.pad + mark + u(12)) as i32;
    c.text(text_x, l.title_y as i32 - u(2) as i32, view.title, Face::head(l.title_px + u(2)), theme::TEXT, shade);
    let hint_face = Face::mono(l.hint_px, true);
    let hint_w = c.text_width(view.hint, hint_face).max(0) as u32;
    let (cap_x1, cap_y0) = (right as u32, l.title_y.saturating_sub(u(2)));
    let cap_x0 = cap_x1.saturating_sub(hint_w + u(16));
    c.round_outline(cap_x0, cap_y0, cap_x1, cap_y0 + l.hint_px + u(10), u(6), line, theme::CHIP_EDGE, theme::CHIP);
    c.text((cap_x0 + u(8)) as i32, (cap_y0 + u(5)) as i32 - u(1) as i32, view.hint, hint_face, theme::LABEL, shade);
    c.text(text_x, l.help_y as i32, view.help, Face::mono(l.help_px, false), theme::MUTED, shade);
    for x in l.pad..l.width - l.pad {
        let t = (x - l.pad) as f32 / (l.width - 2 * l.pad).max(1) as f32;
        c.blend(x, l.divider_y, super::font::mix(theme::PINK, theme::CYAN, t), 0.55 * (1.0 - t * 0.7));
    }

    if let Some(lead) = view.lead {
        c.text(l.label_x as i32, (l.band(0).0 + l.row_text) as i32, lead, Face::mono(l.row_px, false), theme::AMBER, shade);
    }
    for (i, row) in view.rows.iter().enumerate().take(ROWS - view.first_slot()) {
        let picked = view.picked == Some(i);
        let (top, bottom) = l.band(view.first_slot() + i);
        if picked {
            let bottom = bottom - s(1, lp);
            c.round_gradient(l.row_x0, top, l.row_x1, bottom, s(7, lp), theme::PINK, theme::ROW_HI, 0.34);
        }
        let y = (top + l.row_text) as i32;
        let face = Face::mono(l.row_px, picked);
        let name = if picked { theme::TEXT } else { theme::LABEL };
        match row {
            Row::Setting { label, value, colour, mark } => {
                c.text(l.label_x as i32, y, label, face, name, shade);
                let mark_face = Face::mono(l.mark_px, true);
                let mark_room = if mark.is_empty() { 0 } else { c.text_width(mark, mark_face) + c.text_width(" ", mark_face) };
                let room = right - mark_room - l.step_x as i32 - c.text_width(" >", face);
                let value = c.fitted(value, face, room);
                let end = l.step_x as i32 + c.text_width(value, face);
                let arrow = (l.row_px * 6 / 10).max(5);
                let gap = c.text_width(" ", face).max(2) as u32;
                let (chip_y0, chip_y1) = (top + s(2, lp), bottom - s(3, lp));
                let chip_x1 = end as u32 + gap + arrow + s(6, lp);
                if picked {
                    c.round_outline(l.value_x - s(6, lp), chip_y0, chip_x1, chip_y1, s(6, lp), border(l.pct), *colour, theme::CHIP);
                } else {
                    c.round_outline(l.value_x - s(6, lp), chip_y0, chip_x1, chip_y1, s(6, lp), border(l.pct), theme::CHIP_EDGE, theme::CHIP);
                }
                let arrow_y = (chip_y0 + chip_y1) / 2 - arrow / 2;
                c.arrow(l.value_x, arrow_y, arrow, false, *colour);
                c.text(l.step_x as i32, y, value, face, *colour, shade);
                c.arrow(end as u32 + gap, arrow_y, arrow, true, *colour);
                if !mark.is_empty() {
                    let colour = if mark.starts_with('*') { theme::AMBER } else { theme::MINT };
                    c.text_right(right, y + s(2, lp) as i32, mark, mark_face, colour, shade);
                }
            }
            Row::Bind { label, value } => {
                c.text(l.label_x as i32, y, label, face, name, shade);
                let colour = if value == "NONE" { theme::MUTED } else { theme::CYAN };
                let value = c.fitted(value, face, right - l.value_x as i32);
                c.text(l.value_x as i32, y, value, face, colour, shade);
            }
            Row::Line { text, colour, strong } => {
                let face = Face::mono(l.row_px, *strong);
                let text = c.fitted(text, face, right - l.label_x as i32);
                c.text(l.label_x as i32, y, text, face, *colour, shade);
            }
        }
    }

    let foot = Face::mono(l.foot_px, false);
    c.round_outline(l.pad, l.footer_y, l.width - l.pad, l.note_y + l.foot_px + s(8, lp), s(8, lp), line, theme::DIVIDER, theme::CARD);
    c.fill_rect(l.pad + s(1, lp), l.footer_y + s(8, lp), l.pad + s(4, lp), l.note_y.saturating_sub(s(4, lp)), view.about_colour);
    let inset = left + s(12, lp) as i32;
    for (i, about) in view.about.iter().enumerate() {
        c.text(inset, (l.about_y + i as u32 * l.foot_step) as i32, about, foot, view.about_colour, shade);
    }
    let note = c.fitted(&view.note, foot, right - inset);
    c.text(inset, l.note_y as i32, note, foot, theme::AMBER, shade);
    let repo_w = c.text_width(REPO, foot).max(0) as u32;
    let small = l.foot_px + s(4, lp);
    c.logo((right as u32).saturating_sub(repo_w + small + s(6, lp)), l.repo_y + s(6, lp) - s(2, lp), small);
    c.text_right(right, (l.repo_y + s(6, lp)) as i32, REPO, foot, theme::MUTED, shade);
    Some(c)
}

fn render_pill(text: &str, layout: &Layout) -> Option<(Canvas, (u32, u32))> {
    let (room, height, _) = layout.pill();
    let lp = layout_scale(layout.pct);
    let mut c = Canvas::new(layout.width, height)?;
    let face = Face::mono(text_px(14, layout.pct), true);
    let pad = s(10, lp);
    let bar = s(2, lp).max(2);
    let rail = s(4, lp).max(3);
    let mark = height.saturating_sub(s(10, lp)).max(4);
    let lead = rail + pad + mark + s(6, lp);
    let width = (c.text_width(text, face).max(0) as u32 + lead + pad).min(room);
    c.clear(theme::BG);
    c.fill_rect(0, 0, width, height, theme::BORDER);
    let line = border(layout.pct);
    c.fill_rect(line, line, width - line, height - line, theme::BG);
    let span = height.saturating_sub(1).max(1) as f32;
    for y in 0..height {
        c.fill_rect(0, y, rail, y + 1, super::font::mix(theme::PINK, theme::CYAN, y as f32 / span));
    }
    c.logo(rail + pad, (height - mark) / 2, mark);
    let text = c.fitted(text, face, width.saturating_sub(lead + pad) as i32);
    c.text(lead as i32, (bar + s(5, lp)) as i32, text, face, theme::TEXT, shadow(layout.pct));
    Some((c, (width, height)))
}

struct Buffers {
    format: DXGI_FORMAT,
    pct: u32,
    width: u32,
    height: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    used: bool,
    drawn: Option<(u32, u32)>,
}

unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, pct: u32) -> Option<Buffers> {
        let layout = Layout::new(pct);
        let (width, height) = (layout.width, layout.height);
        let pitch = (width * bpp(format)?).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        let card = card?;
        crate::cardledger::made(&host.device, &card, crate::cardledger::Kind::OtherLocal);
        Some(Buffers { format, pct, width, height, pitch, uploads, card, turn: 0, fresh: false, used: false, drawn: None })
    }

    fn write(&mut self, canvas: &Canvas, drawn: (u32, u32)) {
        if canvas.width != self.width || canvas.height > self.height {
            return;
        }
        let Some(picture) = canvas.pack(self.format, self.pitch as usize) else { return };
        self.drawn = Some((drawn.0.min(canvas.width), drawn.1.min(canvas.height)));
        self.turn = (self.turn + 1) % UPLOADS;
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }
}

pub(super) struct Menu {
    values: Vec<String>,
    started: Vec<String>,
    launched: Vec<String>,
    at: usize,
    note: String,
    changed: bool,
    painted: Option<String>,
    buffers: Option<Buffers>,
    failed: bool,
    failed_at: Option<(DXGI_FORMAT, u32)>,
    imports: Vec<String>,
    import_at: usize,
    picking: bool,
    binds: Option<binds::Binds>,
    backbuffer: (u32, u32),
    last_cursor: Option<(u32, u32)>,
    preset_pick: Option<String>,
}

impl Menu {
    pub(super) fn new() -> Menu {
        watch_keys();
        if std::env::var_os("LEILA_MENU_OPEN").is_some_and(|v| v == "1") {
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        }
        let values: Vec<String> = ITEMS
            .iter()
            .map(|i| {
                let v = get(i.var);
                if i.var == "LEILA_VEHICLE_AUTO_CENTER" && v != "1" {
                    String::new()
                } else if i.var == HOME_ROW || i.var == CACHE_ROW {
                    picked_folder(i.var)
                } else if i.var == PAGE && v.is_empty() {
                    "picture".to_owned()
                } else {
                    v
                }
            })
            .collect();
        Menu { started: values.clone(), launched: values.clone(), values, at: 0, note: String::new(), changed: true, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None }
    }

    fn open() -> bool {
        crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
    }

    fn value(&self, var: &str) -> &str {
        ITEMS.iter().position(|i| i.var == var).map_or("", |i| self.values[i].as_str())
    }

    fn hidden(&self, row: usize) -> bool {
        let series_s = self.value(CONSOLE) == "series-s";
        let page = match self.value(PAGE) {
            "" => "picture",
            page => page,
        };
        if let Some(action) = row.checked_sub(ITEMS.len()) {
            return action < CLOSE && page != "tools";
        }
        ITEMS.get(row).is_some_and(|i| {
            (if series_s { i.var == X_RES } else { i.var == S_RES || i.var == S_OUT }) || (i.var != PRESET && i.var != PAGE && page_of(i.var) != page)
        })
    }

    fn rows(&self) -> Vec<usize> {
        (0..ITEMS.len() + ACTIONS.len()).filter(|r| !self.hidden(*r)).collect()
    }

    fn main_visible_rows(&self) -> Vec<usize> {
        let rows = self.rows();
        let total = rows.len();
        let at = rows.iter().position(|r| *r == self.at).unwrap_or(0);
        let first = at.saturating_sub(ROWS / 2).min(total.saturating_sub(ROWS));
        rows[first..(first + ROWS).min(total)].to_vec()
    }

    fn pick_visible_layout(&self) -> (usize, Vec<usize>) {
        let first_slot = usize::from(self.imports.is_empty());
        let rows = ROWS - first_slot;
        let total = self.imports.len() + 1;
        let first = self.import_at.saturating_sub(rows / 2).min(total.saturating_sub(rows));
        (first_slot, (first..(first + rows).min(total)).collect())
    }

    fn bind_visible_rows(b: &binds::Binds) -> Vec<usize> {
        let total = binds::ROWS.len() + 1;
        let first = b.at.saturating_sub(ROWS / 2).min(total.saturating_sub(ROWS));
        (first..(first + ROWS).min(total)).collect()
    }

    fn visible_layout(&self) -> (usize, Vec<usize>) {
        if self.picking {
            self.pick_visible_layout()
        } else if let Some(b) = &self.binds {
            (0, Self::bind_visible_rows(b))
        } else {
            (0, self.main_visible_rows())
        }
    }

    fn step(&self, step: isize) -> usize {
        let rows = self.rows();
        let n = rows.len() as isize;
        match rows.iter().position(|r| *r == self.at) {
            Some(p) => rows[(p as isize + step).rem_euclid(n) as usize],
            None => rows.iter().copied().find(|r| *r > self.at).unwrap_or(rows[0]),
        }
    }

    fn view(&self) -> View {
        self.view_with_streamline(std::env::var_os("LEILA_STREAMLINE_DIR").is_some())
    }

    #[cfg(test)]
    fn lines(&self) -> Vec<String> {
        self.view().lines()
    }

    #[cfg(test)]
    fn lines_with_streamline(&self, streamline_configured: bool) -> Vec<String> {
        self.view_with_streamline(streamline_configured).lines()
    }

    fn view_with_streamline(&self, streamline_configured: bool) -> View {
        if self.picking {
            return self.pick_view();
        }
        if let Some(b) = &self.binds {
            return self.bind_view(b);
        }
        let visible = self.main_visible_rows();
        let pad_help = "D-PAD/ARROWS PICK OR CHANGE   A/CROSS OR ENTER SELECTS";
        let (hint, help) = match crate::settings_pad_mode() {
            crate::SettingsPadMode::StickShortcut => ("F1/ESC OR L3+R3 OR B/CIRCLE CLOSES", pad_help),
            crate::SettingsPadMode::MenuOnly => ("F1/ESC OR B/CIRCLE CLOSES", pad_help),
            crate::SettingsPadMode::Off => ("F1 OR ESC CLOSES", "UP/DOWN PICK  LEFT/RIGHT CHANGE  ENTER DOES IT"),
        };
        let picked = visible.iter().position(|row| *row == self.at);
        let rows = visible
            .iter()
            .map(|&row| {
                if let Some(item) = ITEMS.get(row) {
                    let value = &self.values[row];
                    let pick = self.preset_pick.as_ref().filter(|_| item.var == PRESET);
                    let shown = match pick {
                        Some(pick) => format!("{} (ENTER)", shown_value(item, pick)),
                        None => shown_value(item, value),
                    };
                    let mark = if item.var == PAGE {
                        ""
                    } else if *value != self.started[row] { if live(item) { "*LIVE" } else { "*" } } else if live(item) { "LIVE" } else { "" };
                    Row::Setting { label: item.label, colour: value_colour(item.var, &shown), value: shown, mark }
                } else {
                    let action = row - ITEMS.len();
                    Row::Line { text: ACTIONS[action].to_owned(), colour: action_colour(action, row == self.at), strong: true }
                }
            })
            .collect();
        let (about, about_colour) = self.about(streamline_configured);
        let note = if self.note.is_empty() { "* = CHANGED: APPLIES AT THE NEXT START UNLESS LIVE".to_owned() } else { self.note.clone() };
        View { title: TITLE, hint, help, lead: None, rows, picked, about, about_colour, note }
    }

    fn about(&self, streamline_configured: bool) -> ([&'static str; 3], Rgb) {
        if self.at == ITEMS.len() + PRELOAD {
            (ABOUT_PRELOAD, theme::CYAN)
        } else if self.at == ITEMS.len() + CLEAR {
            (ABOUT_CLEAR, theme::AMBER)
        } else if self.at == ITEMS.len() + EXPORT {
            (ABOUT_EXPORT, theme::CYAN)
        } else if self.at == ITEMS.len() + IMPORT {
            (ABOUT_IMPORT, theme::CYAN)
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == MFG) {
            (ABOUT_MFG, theme::AMBER)
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == S_RES) {
            (ABOUT_S_RES, theme::CYAN)
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == FORCE_MFG) {
            (ABOUT_FORCE_MFG, theme::AMBER)
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == "LEILA_SHADOW_LIFT") {
            (ABOUT_SHADOW_LIFT, theme::CYAN)
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == "LEILA_HDR")
            && let Some(about) = about_hdr(super::hdr::display_hdr())
        {
            about
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == DLSS)
            && !matches!(self.values[self.at].as_str(), "" | "off")
            && !streamline_configured
        {
            (ABOUT_NO_DLSS, theme::AMBER)
        } else if ITEMS.get(self.at).is_some_and(|i| i.var == FRAMEGEN && !live(i))
            && !matches!(self.values[self.at].as_str(), "" | "0")
        {
            (ABOUT_FRAMEGEN_RESTART, theme::AMBER)
        } else if self.at == ITEMS.len() + SAVE_RESTART {
            (ABOUT_SAVE_RESTART, theme::PINK)
        } else if self.at == ITEMS.len() + SAVE_NEXT {
            (ABOUT_SAVE_NEXT, theme::CYAN)
        } else if self.at == ITEMS.len() + SAVE_QUIT {
            (ABOUT_SAVE_QUIT, theme::PINK)
        } else if self.at == ITEMS.len() + RESET {
            (ABOUT_RESET, theme::AMBER)
        } else if self.at == ITEMS.len() + CLOSE {
            (ABOUT_CLOSE, theme::MUTED)
        } else {
            (ITEMS.get(self.at).map_or([""; 3], |i| about_item(i.var)), theme::CYAN)
        }
    }

    fn bind_view(&self, b: &binds::Binds) -> View {
        let visible = Self::bind_visible_rows(b);
        let picked = visible.iter().position(|row| *row == b.at);
        let rows = visible
            .iter()
            .map(|&row| match binds::ROWS.get(row) {
                Some((name, label)) => {
                    let value = b.value(name);
                    Row::Bind { label, value: if value.is_empty() { "NONE".to_owned() } else { value } }
                }
                None => Row::Line { text: BINDS_BACK.to_owned(), colour: theme::PINK, strong: true },
            })
            .collect();
        let note = if self.note.is_empty() { "* = CHANGED: APPLIES AT THE NEXT START UNLESS LIVE".to_owned() } else { self.note.clone() };
        View { title: BINDS_TITLE, hint: BINDS_HINT, help: BINDS_HELP, lead: None, rows, picked, about: ABOUT_BINDS, about_colour: theme::CYAN, note }
    }

    fn hear_binding(&mut self) {
        let Some(b) = self.binds.as_mut() else { return };
        let vk = match b.heard() {
            binds::Heard::Key(vk) => vk,
            binds::Heard::Lost => {
                self.note = BINDS_LOST.to_owned();
                self.changed = true;
                return;
            }
            binds::Heard::Nothing => return,
        };
        let (name, label) = binds::ROWS[b.at];
        let key = binds::name(vk);
        self.note = if b.set(name, &key) { format!("{label}: {}", key.to_ascii_uppercase()) } else { "COULD NOT SAVE BINDINGS.INI".to_owned() };
        self.note = self.note.chars().take(COLUMNS as usize).collect();
        self.changed = true;
    }

    fn pick_view(&self) -> View {
        let (hint, help) = if crate::settings_pad_mode() != crate::SettingsPadMode::Off {
            ("ESC OR B/CIRCLE GOES BACK", "UP/DOWN PICK   ENTER OR A/CROSS TWICE TO IMPORT")
        } else {
            (PICK_HINT, PICK_HELP)
        };
        let (_, visible) = self.pick_visible_layout();
        let picked = visible.iter().position(|row| *row == self.import_at);
        let rows = visible
            .iter()
            .map(|&row| match self.imports.get(row) {
                Some(name) => {
                    let picked = row == self.import_at;
                    Row::Line { text: shown_name(name), colour: if picked { theme::CYAN } else { theme::TEXT }, strong: picked }
                }
                None => Row::Line { text: PICK_BACK.to_owned(), colour: theme::PINK, strong: true },
            })
            .collect();
        let note = if self.note.is_empty() { format!("{} IN SAVES", self.imports.len()) } else { self.note.clone() };
        View {
            title: PICK_TITLE,
            hint,
            help,
            lead: self.imports.is_empty().then_some(PICK_NONE),
            rows,
            picked,
            about: ABOUT_PICK,
            about_colour: theme::CYAN,
            note,
        }
    }

    fn change(&mut self, i: usize, step: isize) {
        let item = &ITEMS[i];
        if item.var == PRESET {
            self.pick_preset(i, step);
            return;
        }
        let listed = item.values();
        let own = self.launched.get(i).filter(|v| index_of(item, v).is_none());
        let n = (listed.len() + usize::from(own.is_some())) as isize;
        let now = index_of(item, &self.values[i])
            .or_else(|| (own == Some(&self.values[i])).then_some(listed.len()))
            .map_or(-1, |x| x as isize);
        let mut next = if now < 0 { if step > 0 { 0 } else { n - 1 } } else { (now + step).rem_euclid(n) };
        if item.var == DLSS && listed.get(next as usize).is_some_and(|(v, _)| *v == "dlaa") && self.value(CONSOLE) == "series-s" {
            next = (next + step.signum()).rem_euclid(n);
        }
        self.values[i] = listed.get(next as usize).map_or_else(|| own.cloned().unwrap_or_default(), |(v, _)| (*v).to_owned());
        if live(item) {
            self.apply_live(i);
        }
        self.note.clear();
        if item.var == FRAMEGEN && !live(item) && !matches!(self.values[i].as_str(), "" | "0") {
            "RESTART REQUIRED TO ENABLE FRAME GENERATION".clone_into(&mut self.note);
        }
        if item.var == S_OUT && self.values[i] == "4k" {
            S_OUT_4K_NOTE.clone_into(&mut self.note);
        }
        self.match_series_s(item.var);
        if PRESET_ROWS.contains(&item.var)
            && let Some(p) = ITEMS.iter().position(|i| i.var == PRESET)
        {
            "custom".clone_into(&mut self.values[p]);
            self.preset_pick = None;
        }
    }

    fn pick_preset(&mut self, i: usize, step: isize) {
        let listed = ITEMS[i].values();
        let shown = self.preset_pick.as_deref().unwrap_or(&self.values[i]);
        let now = listed.iter().position(|(v, _)| *v == shown).unwrap_or(0) as isize;
        let Some((next, _)) = usize::try_from(now + step).ok().and_then(|n| listed.get(n)) else {
            return;
        };
        self.preset_pick = (*next != self.values[i]).then(|| (*next).to_owned());
        self.note.clear();
        if self.preset_pick.is_some() {
            PRESET_ASK.clone_into(&mut self.note);
        }
    }

    fn apply_picked_preset(&mut self) -> bool {
        let (Some(pick), Some(p)) = (self.preset_pick.take(), ITEMS.iter().position(|i| i.var == PRESET)) else {
            return false;
        };
        self.values[p] = pick;
        self.apply_preset();
        true
    }

    fn apply_preset(&mut self) {
        let Some(rows) = PRESETS.iter().find(|(name, _)| *name == self.value(PRESET)).map(|(_, rows)| *rows) else {
            return;
        };
        for (var, value) in rows {
            if let Some(i) = ITEMS.iter().position(|i| i.var == *var) {
                (*value).clone_into(&mut self.values[i]);
            }
        }
    }

    fn match_series_s(&mut self, changed: &str) {
        let (Some(dlss), Some(res)) = (ITEMS.iter().position(|i| i.var == DLSS), ITEMS.iter().position(|i| i.var == S_RES)) else {
            return;
        };
        if self.value(CONSOLE) != "series-s" {
            return;
        }
        if self.values[dlss] == "dlaa" {
            "quality".clone_into(&mut self.values[dlss]);
            "720".clone_into(&mut self.values[res]);
            return;
        }
        let off = matches!(self.values[dlss].as_str(), "" | "off");
        if changed == DLSS {
            let size = S_MODES.iter().find(|(_, m)| *m == self.values[dlss]).map_or("720", |(s, _)| *s);
            size.clone_into(&mut self.values[res]);
        } else if changed == S_RES
            && !(off && self.values[res] == "720")
            && let Some((_, mode)) = S_MODES.iter().find(|(s, _)| *s == self.values[res])
        {
            (*mode).clone_into(&mut self.values[dlss]);
        }
    }

    fn apply_live(&self, i: usize) {
        let (var, value) = (ITEMS[i].var, &self.values[i]);
        unsafe {
            if value.is_empty() {
                std::env::remove_var(var);
            } else {
                std::env::set_var(var, value);
            }
        }
        match var {
            "LEILA_MENU_FRAMEGEN" => crate::streamline::set_framegen(value.parse().unwrap_or(0)),
            "LEILA_FPS_LINE" => fps_line_on().store(value != "0", Ordering::Relaxed),
            HUD_SIDE => hud_right().store(value == "right", Ordering::Relaxed),
            "LEILA_PANEL" => super::panel::shown().store(value == "1", Ordering::Relaxed),
            "LEILA_KEY_STICK_MENU" => crate::set_key_stick_menu(value),
            SHARPEN => crate::sharpen::set(value),
            SHARPENER => crate::sharpen::set_sharpener(value),
            _ => {}
        }
    }

    fn save(&mut self) -> bool {
        let Some(path) = settings_file() else {
            self.note = "NO FOLDER FOR THE SETTINGS FILE".to_owned();
            return false;
        };
        self.save_to(&path)
    }

    fn write_settings(&self, path: &Path) -> io::Result<()> {
        let target = followed(path)?;
        let path = target.as_path();
        let previous = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        let mut kept: Vec<(String, String)> = previous
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())))
            .map(|(k, v)| match k.strip_prefix("VICTORY_") {
                Some(rest) => (format!("LEILA_{rest}"), v),
                None => (k, v),
            })
            .filter(|(k, _)| k.starts_with("LEILA_"))
            .collect();
        for (i, item) in ITEMS.iter().enumerate() {
            if self.values[i] == self.started[i] || item.var == PAGE || item.var == HOME_ROW || item.var == CACHE_ROW {
                continue;
            }
            kept.retain(|(k, _)| k != item.var);
            let value = &self.values[i];
            if value.is_empty() && item.var.starts_with("LEILA_MENU_") && index_of(item, value).is_none() {
                continue;
            }
            kept.push((item.var.to_owned(), value.clone()));
        }
        let mut text = String::from("# Saved by the F1 menu; applied over the play settings at every start (an empty value: unset).\r\n");
        for (k, v) in &kept {
            text.push_str(&format!("{k}={v}\r\n"));
        }
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        write_whole(path, text.as_bytes())
    }

    fn save_to(&mut self, path: &Path) -> bool {
        let folders: Vec<(&str, String)> = ITEMS
            .iter()
            .enumerate()
            .filter(|(i, item)| (item.var == HOME_ROW || item.var == CACHE_ROW) && self.values[*i] != self.started[*i])
            .map(|(i, item)| (item.var, self.values[i].clone()))
            .collect();
        if !folders.is_empty() {
            if let Err(e) = save_folders(&folders) {
                tracing::warn!(error = %e, "settings menu: folders not saved");
                self.note = "COULD NOT SAVE THE FOLDERS".to_owned();
                return false;
            }
            tracing::info!(?folders, "settings menu: folders picked; the next start moves them");
        }
        match self.write_settings(path) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "settings menu: saved");
                self.started = self.values.clone();
                self.note = if std::env::var_os("LEILA_MENU_FILE").is_some() {
                    "SAVED. APPLIES AT THE NEXT START"
                } else {
                    "SAVED. APPLIES WHEN LEILA.EXE STARTS THE GAME"
                }
                .to_owned();
                true
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "settings menu: not saved");
                self.note = "COULD NOT SAVE THE SETTINGS FILE".to_owned();
                false
            }
        }
    }

    fn restart(&mut self, then: Then) {
        self.restart_as(then, false);
    }

    fn restart_as(&mut self, then: Then, own_command: bool) {
        let quoted = |s: &std::ffi::OsStr| format!("'{}'", s.to_string_lossy().replace('\'', "''"));
        let (play, args) = match std::env::var_os("LEILA_MENU_PLAY") {
            Some(_) => ("$env:LEILA_MENU_PLAY".to_owned(), get("LEILA_MENU_ARGS")),
            None => {
                let Some(exe) = std::env::current_exe().ok().filter(|_| own_command) else {
                    self.note = "SAVED. START THE LAUNCHER AGAIN YOURSELF".to_owned();
                    return;
                };
                let args: Vec<String> = std::env::args_os().skip(1).map(|a| quoted(&a)).collect();
                (quoted(exe.as_os_str()), args.join(" "))
            }
        };
        let cwd = std::env::var_os("LEILA_MENU_CWD").filter(|p| !p.is_empty());
        let command = format!(
            "Start-Sleep 3; {}& {play} {args}; if ($LASTEXITCODE) {{ Read-Host 'The start failed (see above). Press Enter to close this window' }}",
            then.switch()
        );
        let shell = format!(
            "powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \"{}\"",
            command.replace('"', "\\\"")
        );
        match new_console(&shell, cwd.as_deref()) {
            Ok(()) => {
                tracing::info!(command, ?then, "settings menu: restarting");
                unsafe {
                    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
                    TerminateProcess(GetCurrentProcess(), 0);
                }
                std::process::exit(0);
            }
            Err(e) => {
                tracing::warn!(error = %e, "settings menu: restart failed");
                self.note = "SAVED, BUT THE RESTART FAILED".to_owned();
            }
        }
    }

    fn warmup(&mut self) {
        static BEGAN: OnceLock<std::time::Instant> = OnceLock::new();
        static DONE: AtomicBool = AtomicBool::new(false);
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let Some(seconds) = warmup_seconds() else { return };
        if DONE.load(Ordering::Relaxed) {
            return;
        }
        let ever = crate::list::draws_ever();
        let this_frame = ever.saturating_sub(LAST.swap(ever, Ordering::Relaxed));
        if BEGAN.get().is_none() && this_frame < SCENE_DRAWS {
            return;
        }
        if BEGAN.get_or_init(std::time::Instant::now).elapsed() < Duration::from_secs(seconds) {
            return;
        }
        DONE.store(true, Ordering::Relaxed);
        let mark = std::path::PathBuf::from(get("LEILA_WARMUP_MARK"));
        let marked = mark.as_os_str().is_empty() || mark_written(&mark);
        if marked {
            tracing::info!(seconds, mark = %mark.display(), "first start of this leila.exe: warmed up; the game starts again");
            self.restart(Then::Play);
        } else {
            tracing::warn!(mark = %mark.display(), "first start: the warmed mark could not be written; the game goes on, no restart");
            self.note = "WARMED UP, BUT THE MARK WOULD NOT WRITE: THIS RUN GOES ON".to_owned();
        }
    }

    fn read_imports(&mut self) {
        let picked = self.imports.get(self.import_at).cloned();
        self.imports = crate::save_share::share().map(|s| crate::save_share::exports(&s)).unwrap_or_default();
        self.import_at = picked.and_then(|p| self.imports.iter().position(|n| *n == p)).unwrap_or(0);
    }

    fn export_save(&mut self) {
        let (Some(data), Some(share)) = (crate::save_share::data(), crate::save_share::share()) else {
            self.note = "SAVE FOLDERS NOT KNOWN IN THIS START".to_owned();
            return;
        };
        let name = format!("save {}", crate::save_share::stamp());
        match crate::save_share::export(&data, &share, &name) {
            Ok(to) => {
                tracing::info!(to = %to.display(), "settings menu: save exported");
                self.note = format!("EXPORTED TO SAVES: {}.ZIP", shown_name(&name));
                self.read_imports();
            }
            Err(e) => {
                tracing::warn!(error = %e, share = %share.display(), "settings menu: save not exported");
                self.note = if e.kind() == std::io::ErrorKind::NotFound {
                    "NOTHING TO EXPORT: THE GAME HAS NOT SAVED YET"
                } else {
                    "EXPORT FAILED: THE GAME FOLDER CANNOT BE WRITTEN"
                }
                .to_owned();
            }
        }
    }

    fn import_save(&mut self) {
        let (Some(data), Some(share)) = (crate::save_share::data(), crate::save_share::share()) else {
            self.note = "SAVE FOLDERS NOT KNOWN IN THIS START".to_owned();
            return;
        };
        let Some(name) = self.imports.get(self.import_at).cloned() else {
            self.note = "NO SAVE TO IMPORT: PUT ONE IN SAVES FIRST".to_owned();
            return;
        };
        if let Err(e) = crate::save_share::stage(&data, &share, &name) {
            tracing::warn!(error = %e, name, "settings menu: save import not staged");
            self.note = if e.kind() == std::io::ErrorKind::NotFound {
                "IMPORT FAILED: NO SAVE IN THAT ZIP"
            } else {
                "IMPORT FAILED: THAT ZIP IS DAMAGED OR NOT A SAVE"
            }
            .to_owned();
            return;
        }
        tracing::info!(name, "settings menu: save import staged; put in place at the next start");
        self.note.clear();
        self.restart_as(Then::Play, true);
        if !self.note.is_empty() {
            self.note = "IMPORTED, BUT THE RESTART FAILED: CLOSE THE GAME NOW".to_owned();
        }
    }

    fn reset(&mut self) {
        if let Some(path) = settings_file() {
            self.reset_at(&path);
        } else {
            self.note = "NO FOLDER FOR THE SETTINGS FILE".to_owned();
        }
    }

    fn reset_at(&mut self, path: &Path) {
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %path.display(), %error, "settings menu: reset failed");
            self.note = "COULD NOT RESET THE SETTINGS FILE".to_owned();
            return;
        }
        self.note = "RESET. PLAY DEFAULTS AT THE NEXT START".to_owned();
    }

    fn change_and_save(&mut self, i: usize, step: isize) {
        self.change(i, step);
        if ITEMS[i].var == PRESET {
            return;
        }
        if self.save() && live(&ITEMS[i]) {
            self.note = "SAVED. ON NOW".to_owned();
        }
    }

    fn close_menu(&mut self) {
        crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
        crate::SETTINGS_MENU_WHEEL.store(0, Ordering::Relaxed);
        self.note.clear();
        self.picking = false;
        self.binds = None;
        self.last_cursor = None;
        self.preset_pick = None;
        self.changed = true;
    }

    fn cursor(&self) -> Option<(u32, u32)> {
        cursor_on(self.backbuffer)
    }

    fn layout(&self) -> Layout {
        Layout::new(ui_scale(self.backbuffer.1))
    }

    fn hit_test(&self, pos: (u32, u32)) -> Option<BoxHit> {
        let (first_slot, visible) = self.visible_layout();
        hit_test_menu_box(pos, self.backbuffer, &self.layout(), first_slot, &visible)
    }

    fn handle_hover(&mut self, cursor: Option<(u32, u32)>) -> Option<BoxHit> {
        if self.binds.as_ref().is_some_and(|b| b.waiting.is_some()) {
            return None;
        }
        let Some(pos) = cursor else {
            self.last_cursor = None;
            return None;
        };
        let hit = self.hit_test(pos);
        if self.last_cursor != Some(pos) {
            self.last_cursor = Some(pos);
            if let Some(hit) = hit {
                let row_changed = if self.picking {
                    let changed = self.import_at != hit.row;
                    self.import_at = hit.row;
                    changed
                } else if let Some(b) = self.binds.as_mut() {
                    let changed = b.at != hit.row;
                    b.at = hit.row;
                    changed
                } else {
                    let changed = self.at != hit.row;
                    self.at = hit.row;
                    changed
                };
                if row_changed {
                    if [CONFIRM_PRELOAD, CONFIRM_CLEAR, CONFIRM_IMPORT].contains(&self.note.as_str()) {
                        self.note.clear();
                    }
                    self.changed = true;
                }
            }
        }
        hit
    }

    fn activate_pick(&mut self, confirmed: bool) {
        if self.import_at >= self.imports.len() {
            self.picking = false;
            self.note.clear();
        } else if !confirmed {
            self.note = CONFIRM_IMPORT.to_owned();
        } else {
            self.import_save();
        }
    }

    fn activate_action(&mut self, action: usize, confirmed: bool) {
        match action {
            SAVE_RESTART => {
                if self.save() {
                    self.restart(Then::Play);
                }
            }
            SAVE_NEXT => {
                self.save();
            }
            SAVE_QUIT => {
                if self.save() {
                    tracing::info!("settings menu: saved, closing the game");
                    #[cfg(windows)]
                    unsafe {
                        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
                        TerminateProcess(GetCurrentProcess(), 0);
                    }
                    std::process::exit(0);
                }
            }
            PRELOAD if !confirmed => self.note = CONFIRM_PRELOAD.to_owned(),
            PRELOAD => {
                if self.save() {
                    self.restart(Then::Preload);
                }
            }
            CLEAR if !confirmed => self.note = CONFIRM_CLEAR.to_owned(),
            CLEAR => {
                if self.save() {
                    self.restart(Then::ClearShaders);
                }
            }
            RESET => self.reset(),
            EXPORT => self.export_save(),
            IMPORT => {
                self.read_imports();
                self.import_at = 0;
                self.picking = true;
            }
            _ => self.close_menu(),
        }
    }

    fn handle_left_click(&mut self, hit: Option<BoxHit>) {
        if self.binds.as_ref().is_some_and(|b| b.waiting.is_some()) {
            return;
        }
        let confirmed = [CONFIRM_PRELOAD, CONFIRM_CLEAR, CONFIRM_IMPORT].contains(&self.note.as_str());
        if confirmed {
            self.note.clear();
        }
        let Some(hit) = hit else {
            if confirmed {
                self.changed = true;
            }
            return;
        };
        let layout = self.layout();
        if self.picking {
            self.import_at = hit.row;
            self.activate_pick(confirmed);
        } else if let Some(b) = self.binds.as_mut() {
            b.at = hit.row;
            if hit.row == binds::ROWS.len() {
                self.binds = None;
                self.note.clear();
            } else if binds::ROWS.get(hit.row).is_some_and(|(name, _)| *name == binds::SENSITIVITY) {
                let step = if hit.x < layout.value_x { -1 } else { 1 };
                self.note = match b.sensitivity(step) {
                    Some(v) => format!("MOUSE SENSITIVITY: {v}"),
                    None => "COULD NOT SAVE BINDINGS.INI".to_owned(),
                };
            } else if let Some((_, label)) = binds::ROWS.get(hit.row) {
                b.listen();
                self.note = format!("PRESS A KEY OR MOUSE BUTTON: {label}").chars().take(COLUMNS as usize).collect();
            }
        } else if hit.row < ITEMS.len() {
            self.at = hit.row;
            if ITEMS[hit.row].var == BINDS {
                match binds::Binds::open() {
                    Some(b) => {
                        self.binds = Some(b);
                        self.note.clear();
                    }
                    None => BINDS_OFF.clone_into(&mut self.note),
                }
            } else {
                self.change_and_save(hit.row, setting_step(&layout, hit.x));
            }
        } else {
            self.at = hit.row;
            self.activate_action(hit.row - ITEMS.len(), confirmed);
        }
        self.changed = true;
    }

    fn handle_right_click(&mut self) {
        if self.binds.as_ref().is_some_and(|b| b.waiting.is_some()) {
            return;
        }
        if self.binds.take().is_some() {
            self.note.clear();
            self.changed = true;
        } else if self.picking {
            self.picking = false;
            self.note.clear();
            self.changed = true;
        } else {
            self.close_menu();
        }
    }

    fn scroll(&mut self, notches: i32) {
        if notches == 0 || self.binds.as_ref().is_some_and(|b| b.waiting.is_some()) {
            return;
        }
        let dir = if notches > 0 { -1 } else { 1 };
        let count = notches.unsigned_abs().min(64);
        for _ in 0..count {
            if self.picking {
                let n = self.imports.len() + 1;
                self.import_at = (self.import_at as isize + dir).rem_euclid(n as isize) as usize;
            } else if let Some(b) = self.binds.as_mut() {
                let n = binds::ROWS.len() + 1;
                b.at = (b.at as isize + dir).rem_euclid(n as isize) as usize;
            } else {
                self.at = self.step(dir);
            }
        }
        if [CONFIRM_PRELOAD, CONFIRM_CLEAR, CONFIRM_IMPORT].contains(&self.note.as_str()) {
            self.note.clear();
        }
        self.changed = true;
    }

    pub(super) fn frame(&mut self) {
        self.warmup();
        let (pressed, generation) = {
            let mut keys = MENU_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut *keys), PAD_GENERATION.load(Ordering::Relaxed))
        };
        let was_open = Self::open();
        if !was_open && pressed.is_empty() {
            return;
        }
        let toggles = pressed.iter().filter(|key| matches!(key, MenuKey::Pad(VK_F1))).count();
        let cursor = if was_open { self.cursor() } else { None };
        let mut pending_hit = if was_open { self.handle_hover(cursor) } else { None };
        for event in pressed {
            let vk = match event {
                MenuKey::Keyboard(vk) => vk,
                MenuKey::Pad(vk) if focused() && generation == PAD_GENERATION.load(Ordering::Acquire) => vk,
                MenuKey::Pad(_) => continue,
            };
            let open = Self::open();
            if open && vk == VK_ESCAPE && let Some(b) = self.binds.as_mut() {
                if b.waiting.take().is_none() {
                    self.binds = None;
                }
                self.note.clear();
                self.changed = true;
                pending_hit = cursor.and_then(|pos| self.hit_test(pos));
                continue;
            }
            if open && self.picking && vk == VK_ESCAPE {
                self.picking = false;
                self.note.clear();
                self.changed = true;
                pending_hit = cursor.and_then(|pos| self.hit_test(pos));
                continue;
            }
            if vk == VK_F1 || (open && vk == VK_ESCAPE) {
                if !open && vk == VK_F1 {
                    crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
                    crate::SETTINGS_MENU_WHEEL.store(0, Ordering::Relaxed);
                    self.note.clear();
                    self.picking = false;
                    self.binds = None;
                    self.read_imports();
                    if let Some(i) = ITEMS.iter().position(|item| item.var == "LEILA_VEHICLE_AUTO_CENTER") {
                        self.values[i] = if get(ITEMS[i].var) == "1" { "1" } else { "" }.to_owned();
                    }
                    self.last_cursor = self.cursor();
                    self.changed = true;
                } else {
                    self.close_menu();
                }
                pending_hit = None;
                continue;
            }
            if !open {
                continue;
            }
            if vk == VK_LBUTTON {
                self.handle_left_click(pending_hit);
                pending_hit = cursor.and_then(|pos| self.hit_test(pos));
                continue;
            }
            if vk == VK_RBUTTON {
                self.handle_right_click();
                pending_hit = cursor.and_then(|pos| self.hit_test(pos));
                continue;
            }
            let confirmed = [CONFIRM_PRELOAD, CONFIRM_CLEAR, CONFIRM_IMPORT].contains(&self.note.as_str());
            if confirmed {
                self.note.clear();
            }
            if self.picking {
                let n = self.imports.len() + 1;
                match vk {
                    VK_UP => self.import_at = (self.import_at + n - 1) % n,
                    VK_DOWN => self.import_at = (self.import_at + 1) % n,
                    VK_RETURN => self.activate_pick(confirmed),
                    _ => {}
                }
                self.changed = true;
                pending_hit = cursor.and_then(|pos| self.hit_test(pos));
                continue;
            }
            if let Some(b) = self.binds.as_mut() {
                let n = binds::ROWS.len() + 1;
                let sensitivity = binds::ROWS.get(b.at).is_some_and(|(name, _)| *name == binds::SENSITIVITY);
                if b.waiting.is_none() {
                    match vk {
                        VK_UP => b.at = (b.at + n - 1) % n,
                        VK_DOWN => b.at = (b.at + 1) % n,
                        VK_RETURN if b.at == binds::ROWS.len() => self.binds = None,
                        VK_LEFT | VK_RIGHT if sensitivity => {
                            self.note = match b.sensitivity(if vk == VK_LEFT { -1 } else { 1 }) {
                                Some(v) => format!("MOUSE SENSITIVITY: {v}"),
                                None => "COULD NOT SAVE BINDINGS.INI".to_owned(),
                            };
                        }
                        VK_RETURN if !sensitivity => {
                            let label = binds::ROWS[b.at].1;
                            b.listen();
                            self.note = format!("PRESS A KEY OR MOUSE BUTTON: {label}").chars().take(COLUMNS as usize).collect();
                        }
                        _ => {}
                    }
                }
                self.changed = true;
                pending_hit = cursor.and_then(|pos| self.hit_test(pos));
                continue;
            }
            match vk {
                VK_UP | VK_DOWN => {
                    if self.preset_pick.take().is_some() {
                        self.note.clear();
                    }
                    self.at = self.step(if vk == VK_UP { -1 } else { 1 });
                }
                VK_LEFT if self.at < ITEMS.len() => self.change_and_save(self.at, -1),
                VK_RIGHT if self.at < ITEMS.len() => self.change_and_save(self.at, 1),
                VK_RETURN if ITEMS.get(self.at).is_some_and(|i| i.var == BINDS) => match binds::Binds::open() {
                    Some(b) => {
                        self.binds = Some(b);
                        self.note.clear();
                    }
                    None => BINDS_OFF.clone_into(&mut self.note),
                },
                VK_RETURN if ITEMS.get(self.at).is_some_and(|i| i.var == PRESET) => {
                    if self.apply_picked_preset() {
                        self.save();
                        if self.value(PRESET) != "custom" {
                            PRESET_DONE.clone_into(&mut self.note);
                        }
                    }
                }
                VK_RETURN if self.at < ITEMS.len() => self.change_and_save(self.at, 1),
                VK_RETURN => self.activate_action(self.at - ITEMS.len(), confirmed),
                _ => {}
            }
            self.changed = true;
            pending_hit = cursor.and_then(|pos| self.hit_test(pos));
        }
        if Self::open() {
            let notches = crate::take_settings_menu_wheel_notches();
            if notches != 0 {
                self.scroll(notches);
            }
        }
        if toggles != 0 {
            PAD_TOGGLES.fetch_sub(toggles, Ordering::Release);
        }
        self.hear_binding();
    }

    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        let pct = ui_scale(height);
        self.backbuffer = (width, height);
        if self.failed && self.failed_at == Some((format, pct)) {
            return;
        }
        let open = Self::open();
        let line = if open { None } else { fps_line() };
        if !open && line.is_none() {
            return;
        }
        #[cfg(any(feature = "diagnostics", feature = "record"))]
        let _ours = crate::replay::record::unrecorded();
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.pct) != (format, pct)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, pct);
            self.failed = self.buffers.is_none();
            self.failed_at = self.failed.then_some((format, pct));
            self.changed = true;
        }
        if self.painted != line {
            self.painted = line.clone();
            self.changed = true;
        }
        let layout = Layout::new(pct);
        let picture = if std::mem::take(&mut self.changed) {
            match &line {
                Some(line) => render_pill(line, &layout),
                None => render(&self.view(), &layout).map(|canvas| (canvas, (layout.width, layout.height))),
            }
        } else {
            None
        };
        let Some(buffers) = &mut self.buffers else { return };
        if let Some((canvas, drawn)) = picture {
            buffers.write(&canvas, drawn);
        }
        let Some(drawn) = buffers.drawn else { return };
        let (x, y, w, h) = if line.is_some() {
            let (w, h) = (drawn.0.min(width), drawn.1.min(height));
            let margin = layout.pill().2;
            (hud_x(hud_right().load(Ordering::Relaxed), w, width, margin), margin.min(height - h), w, h)
        } else {
            layout.placed((width, height))
        };
        let list = &list.list;
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                if std::mem::replace(&mut buffers.used, true) {
                    crate::barstat::rb(list, &[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                crate::barstat::rb(list, &[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: buffers.width, Height: buffers.height, Depth: 1, RowPitch: buffers.pitch },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
            list.CopyTextureRegion(&to, x, y, 0, &from, Some(&part));
        }
    }
}

fn followed(path: &Path) -> io::Result<std::path::PathBuf> {
    if std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink()) {
        std::fs::canonicalize(path)
    } else {
        Ok(path.to_owned())
    }
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut pending = tempfile::NamedTempFile::new_in(dir)?;
    pending.write_all(bytes)?;
    pending.as_file().sync_all()?;
    pending.persist(path).map(|_| ()).map_err(|error| error.error)
}

mod binds {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

    pub(super) const SENSITIVITY: &str = "Sensitivity";
    pub(super) const ROWS: [(&str, &str); 21] = [
        ("MoveUp", "MOVE FORWARD"),
        ("MoveDown", "MOVE BACK"),
        ("MoveLeft", "MOVE LEFT"),
        ("MoveRight", "MOVE RIGHT"),
        ("RT", "RT (SHOOT, ACCELERATE)"),
        ("LT", "LT (AIM, BRAKE)"),
        ("A", "A (CONFIRM)"),
        ("B", "B (BACK)"),
        ("X", "X"),
        ("Y", "Y (CAR IN OR OUT)"),
        ("LB", "LB"),
        ("RB", "RB"),
        ("LS", "LEFT STICK CLICK"),
        ("RS", "RIGHT STICK CLICK"),
        ("Menu", "MENU"),
        ("View", "VIEW"),
        ("DpadUp", "D-PAD UP"),
        ("DpadDown", "D-PAD DOWN"),
        ("DpadLeft", "D-PAD LEFT"),
        ("DpadRight", "D-PAD RIGHT"),
        (SENSITIVITY, "MOUSE SENSITIVITY"),
    ];

    pub(super) struct Binds {
        file: PathBuf,
        text: String,
        pub(super) at: usize,
        pub(super) waiting: Option<[bool; 256]>,
    }

    impl Binds {
        pub(super) fn open() -> Option<Binds> {
            Self::read(PathBuf::from(std::env::var_os("LEILA_MNK_BINDINGS")?))
        }

        pub(super) fn read(file: PathBuf) -> Option<Binds> {
            let text = std::fs::read_to_string(&file).ok()?;
            Some(Binds { file, text, at: 0, waiting: None })
        }

        #[cfg(test)]
        pub(super) fn of(text: &str) -> Binds {
            Binds { file: PathBuf::new(), text: text.to_owned(), at: 0, waiting: None }
        }

        pub(super) fn value(&self, name: &str) -> String {
            self.text.lines().find_map(|l| setting(l, name)).map(|v| v.trim().to_ascii_uppercase()).unwrap_or_default()
        }

        pub(super) fn set(&mut self, name: &str, value: &str) -> bool {
            let text = with(&self.text, name, value);
            let written = super::followed(&self.file).and_then(|file| super::write_whole(&file, text.as_bytes())).is_ok();
            if written {
                self.text = text;
                crate::MNK_BINDINGS_CHANGED.fetch_add(1, Relaxed);
            }
            written
        }

        pub(super) fn sensitivity(&mut self, step: isize) -> Option<String> {
            let now = self.value(SENSITIVITY).parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.135);
            let next = format!("{:.3}", (now + 0.015 * step as f32).clamp(0.015, 1.5));
            self.set(SENSITIVITY, &next).then_some(next)
        }

        pub(super) fn listen(&mut self) {
            self.waiting = Some(held());
        }

        pub(super) fn heard(&mut self) -> Heard {
            self.heard_from(super::focused(), held)
        }

        pub(super) fn heard_from(&mut self, ours: bool, held: impl FnOnce() -> [bool; 256]) -> Heard {
            let Some(was) = self.waiting.as_mut() else { return Heard::Nothing };
            if !ours {
                self.waiting = None;
                return Heard::Lost;
            }
            let now = held();
            let key = (1..255).find(|&vk| now[vk] && !was[vk] && !matches!(vk, 0x1B | 0x70)).map(|vk| vk as u8);
            *was = now;
            match key {
                Some(vk) => {
                    self.waiting = None;
                    Heard::Key(vk)
                }
                None => Heard::Nothing,
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Heard {
        Nothing,
        Key(u8),
        Lost,
    }

    fn held() -> [bool; 256] {
        let mut down = [false; 256];
        for (vk, d) in down.iter_mut().enumerate().skip(1).take(254) {
            *d = unsafe { GetAsyncKeyState(vk as i32) } < 0;
        }
        down
    }

    fn setting<'a>(line: &'a str, name: &str) -> Option<&'a str> {
        let (k, v) = line.split('#').next()?.split_once('=')?;
        k.trim().eq_ignore_ascii_case(name).then_some(v)
    }

    fn with(text: &str, name: &str, value: &str) -> String {
        let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let mut out: Vec<String> = Vec::new();
        let mut done = false;
        for line in text.lines() {
            if setting(line, name).is_some() {
                if !done {
                    out.push(format!("{name} = {value}"));
                    done = true;
                }
                continue;
            }
            out.push(line.to_owned());
        }
        if !done {
            out.push(format!("{name} = {value}"));
        }
        out.join(end) + end
    }

    pub(super) fn name(vk: u8) -> String {
        match vk {
            b'A'..=b'Z' | b'0'..=b'9' => (vk as char).to_string(),
            1 => "Mouse1".into(),
            2 => "Mouse2".into(),
            4 => "Mouse3".into(),
            5 => "Mouse4".into(),
            6 => "Mouse5".into(),
            8 => "Backspace".into(),
            9 => "Tab".into(),
            13 => "Enter".into(),
            16 => "Shift".into(),
            17 => "Ctrl".into(),
            18 => "Alt".into(),
            32 => "Space".into(),
            37 => "Left".into(),
            38 => "Up".into(),
            39 => "Right".into(),
            40 => "Down".into(),
            _ => format!("0x{vk:02X}"),
        }
    }

    #[cfg(test)]
    pub(super) fn edited(text: &str, name: &str, value: &str) -> String {
        with(text, name, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_pick_records_the_cache_used_by_the_renderer() {
        const CHILD: &str = "LEILA_TEST_CACHE_FOLDER_PICK";
        if std::env::var_os(CHILD).is_some() {
            let picked = std::env::current_dir().unwrap().join("new-cache");
            crate::pipeline::use_pipeline_cache("configured-cache/pipelines".into());
            std::env::set_current_dir("game").unwrap();
            save_folders(&[(CACHE_ROW, picked.display().to_string())]).unwrap();
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("AppData");
        std::fs::create_dir(tmp.path().join("game")).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .current_dir(tmp.path())
            .env(CHILD, "1")
            .env("LOCALAPPDATA", &local)
            .env_remove("LEILA_HOME")
            .env_remove("LEILA_CACHE_DIR")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let record = std::fs::read_to_string(local.join("leila/folders.txt")).unwrap();
        let from = format!("MOVE_CACHE_FROM={}", tmp.path().join("configured-cache").display());
        assert!(record.lines().any(|line| line == from), "{record}");
    }

    static SETTINGS_FILE_ENV: Mutex<()> = Mutex::new(());

    fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
        SETTINGS_FILE_ENV.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn every_line_says_what_it_does() {
        use super::{ABOUT_CLOSE, ABOUT_RESET, ABOUT_SAVE_NEXT, ABOUT_SAVE_RESTART, COLUMNS, ITEMS, about_item};
        let fits = |line: &str| {
            assert!(line.chars().count() <= COLUMNS as usize, "too long: {line}");
            assert!(drawable(line), "{line}");
        };
        for item in ITEMS {
            let about = about_item(item.var);
            assert!(!about[0].is_empty(), "{} ({}) says nothing", item.label, item.var);
            about.iter().for_each(|l| fits(l));
        }
        for about in [ABOUT_SAVE_RESTART, ABOUT_SAVE_NEXT, ABOUT_RESET, ABOUT_CLOSE] {
            about.iter().for_each(|l| fits(l));
        }
    }

    #[test]
    fn the_hdr_row_says_what_the_display_can_do() {
        use super::super::hdr::DisplayHdr;
        use super::{COLUMNS, about_hdr};
        for display in [DisplayHdr::On(400), DisplayHdr::On(10000), DisplayHdr::Off, DisplayHdr::Unable] {
            let (lines, _) = about_hdr(display).expect("a line for a display Windows told about");
            for line in lines {
                assert!(line.chars().count() <= COLUMNS as usize && drawable(line), "{line}");
            }
        }
        assert_eq!(about_hdr(DisplayHdr::On(400)).unwrap().0[0], "THIS DISPLAY: HDR IS ON IN WINDOWS, PEAK 400 NITS.");
        assert!(about_hdr(DisplayHdr::Unknown).is_none());
    }

    fn settings_test_menu() -> Menu {
        let started = vec![String::new(); ITEMS.len()];
        let mut values = started.clone();
        values[0] = "1".to_owned();
        Menu {
            launched: started.clone(), started, values, at: 0, note: String::new(), changed: true, painted: None,
            buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false,
            binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None,
        }
    }

    #[test]
    fn failed_settings_replace_keeps_the_previous_file() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        let original = b"LEILA_EXTRA_SWITCH=keep\r\n";
        std::fs::write(&file, original).unwrap();
        let shared = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&file)
            .unwrap();

        let mut menu = settings_test_menu();
        assert!(!menu.save_to(&file));
        assert_eq!(menu.note, "COULD NOT SAVE THE SETTINGS FILE");
        assert_ne!(menu.started[0], menu.values[0]);
        assert_eq!(std::fs::read(&file).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

        drop(shared);
        assert!(menu.save_to(&file));
        assert_eq!(menu.started, menu.values);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("LEILA_EXTRA_SWITCH=keep\r\n"));
        assert!(saved.contains(&format!("{}=1\r\n", ITEMS[0].var)));
    }

    #[test]
    fn failed_settings_read_keeps_the_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        let original = [0xff];
        std::fs::write(&file, original).unwrap();

        let mut menu = settings_test_menu();
        assert!(!menu.save_to(&file));
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }

    #[test]
    fn reset_settings_reports_errors_and_accepts_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        let mut menu = settings_test_menu();

        menu.reset_at(&file);
        assert_eq!(menu.note, "RESET. PLAY DEFAULTS AT THE NEXT START");

        std::fs::write(&file, b"LEILA_TEST=1\r\n").unwrap();
        menu.reset_at(&file);
        assert_eq!(menu.note, "RESET. PLAY DEFAULTS AT THE NEXT START");
        assert!(!file.exists());

        std::fs::create_dir(&file).unwrap();
        menu.reset_at(&file);
        assert_eq!(menu.note, "COULD NOT RESET THE SETTINGS FILE");
        assert!(file.is_dir());
    }

    #[test]
    fn gray_shadow_lift_is_live_and_saved_as_a_percentage() {
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    unsafe {
                        match value {
                            Some(value) => std::env::set_var(key, value),
                            None => std::env::remove_var(key),
                        }
                    }
                }
            }
        }
        let _env = SETTINGS_FILE_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restore(["LEILA_MENU_FILE", "LEILA_SHADOW_LIFT"].map(|key| (key, std::env::var_os(key))).into());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        unsafe {
            std::env::set_var("LEILA_MENU_FILE", &file);
            std::env::remove_var("LEILA_SHADOW_LIFT");
        }
        let row = ITEMS.iter().position(|i| i.var == "LEILA_SHADOW_LIFT").unwrap();
        let values: Vec<String> = ITEMS.iter().map(|i| get(i.var)).collect();
        let mut menu = Menu { started: values.clone(), launched: values.clone(), values, at: row, note: String::new(), changed: true, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        assert_eq!(shown_value(&ITEMS[row], ""), "0% (OFF)");
        assert!(live(&ITEMS[row]));
        for percent in 1..=10 {
            menu.change_and_save(row, 1);
            assert!((crate::compose::shadow_lift() - percent as f32 * 0.03).abs() < 0.000001);
            assert_eq!(menu.note, "SAVED. ON NOW");
            let saved = std::fs::read_to_string(&file).unwrap();
            assert!(saved.lines().any(|line| line == format!("LEILA_SHADOW_LIFT={}", menu.values[row])));
        }
        turn_to(&mut menu, "lighting");
        assert!(menu.lines().iter().any(|line| line.contains("100% (MAX)") && line.contains("LIVE")));
        menu.change_and_save(row, 1);
        assert_eq!(crate::compose::shadow_lift(), 0.0);
        assert!(std::fs::read_to_string(&file).unwrap().contains("LEILA_SHADOW_LIFT=0\r\n"));
        menu.change_and_save(row, -1);
        assert_eq!(crate::compose::shadow_lift(), 0.3);
    }

    #[test]
    fn sharpen_is_live_saved_and_off_by_default() {
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in &self.0 {
                    unsafe {
                        match value {
                            Some(value) => std::env::set_var(key, value),
                            None => std::env::remove_var(key),
                        }
                    }
                }
                crate::sharpen::set("0");
            }
        }
        let _env = test_env_lock();
        let _restore = Restore(["LEILA_MENU_FILE", SHARPEN].map(|key| (key, std::env::var_os(key))).into());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        unsafe {
            std::env::set_var("LEILA_MENU_FILE", &file);
            std::env::remove_var(SHARPEN);
        }
        let row = ITEMS.iter().position(|i| i.var == SHARPEN).unwrap();
        assert_eq!(page_of(SHARPEN), "picture");
        assert_eq!(ITEMS[row].values()[0].0, "0", "the launcher starts with it off");
        assert_eq!(shown_value(&ITEMS[row], ""), "OFF");
        assert!(live(&ITEMS[row]));
        let values: Vec<String> = ITEMS.iter().map(|i| get(i.var)).collect();
        let mut menu = Menu { started: values.clone(), launched: values.clone(), values, at: row, note: String::new(), changed: true, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        turn_to(&mut menu, "picture");
        assert!(menu.rows().contains(&row));
        for (value, expected) in [("0.05", 0.05), ("0.1", 0.1), ("0.15", 0.15), ("0.2", 0.2), ("0.25", 0.25), ("0.3", 0.3), ("0.35", 0.35), ("0.4", 0.4), ("0.45", 0.45), ("0.5", 0.5), ("0.55", 0.55), ("0.6", 0.6), ("0.65", 0.65), ("0.7", 0.7), ("0.75", 0.75), ("0.8", 0.8), ("0.85", 0.85), ("0.9", 0.9), ("0.95", 0.95), ("1", 1.0), ("1.1", 1.1), ("1.2", 1.2), ("1.3", 1.3), ("1.4", 1.4), ("1.5", 1.5), ("1.6", 1.6), ("1.7", 1.7), ("1.8", 1.8), ("1.9", 1.9), ("2", 2.0), ("0", 0.0)] {
            menu.change_and_save(row, 1);
            assert_eq!(menu.values[row], value);
            assert_eq!(crate::sharpen::strength(), expected);
            assert_eq!(std::env::var(SHARPEN).as_deref(), Ok(value));
            assert_eq!(menu.note, "SAVED. ON NOW");
            let saved = std::fs::read_to_string(&file).unwrap();
            assert!(saved.lines().any(|line| line == format!("{SHARPEN}={value}")), "{saved}");
        }
    }

    #[test]
    fn a_mark_that_cannot_be_written_does_not_end_the_warm_up() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("a file");
        std::fs::write(&blocked, b"not a folder").unwrap();
        assert!(mark_written(&dir.path().join("warmed").join("mark")));
        assert!(!mark_written(&blocked.join("mark")));
    }

    #[test]
    fn preload_restart_preserves_paths_and_working_directory() {
        const RESULT: &str = "LEILA_TEST_PRELOAD_RESTART_RESULT";
        if std::env::var_os(RESULT).is_some() {
            let mut menu = Menu::new();
            menu.restart(Then::Preload);
            panic!("restart returned: {}", menu.note);
        }

        let tmp = tempfile::tempdir().unwrap();
        let original = tmp.path().join("Launcher 雪");
        let game_dir = tmp.path().join("Game directory");
        std::fs::create_dir(&original).unwrap();
        std::fs::create_dir(&game_dir).unwrap();
        let play = original.join("Player’s launcher.ps1");
        let title = game_dir.join("Player’s game.exe");
        let result = tmp.path().join("result.txt");
        std::fs::write(original.join("launcher.txt"), "").unwrap();
        std::fs::write(
            &play,
            r#"param([string]$Exe)
[IO.File]::WriteAllLines($env:LEILA_TEST_PRELOAD_RESTART_RESULT, [string[]]@(
    $Exe, $env:LEILA_PRELOAD, (Test-Path -LiteralPath '.\launcher.txt')
))
"#,
        )
        .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .current_dir(game_dir)
            .env(RESULT, &result)
            .env("LEILA_MENU_PLAY", play)
            .env("LEILA_MENU_EXE", &title)
            .env("LEILA_MENU_ARGS", "-Exe $env:LEILA_MENU_EXE")
            .env("LEILA_MENU_CWD", original)
            .env_remove("LEILA_PRELOAD")
            .status()
            .unwrap();
        assert!(status.success(), "menu process exited with {status}");
        let began = std::time::Instant::now();
        loop {
            if let Ok(text) = std::fs::read_to_string(&result)
                && text.ends_with('\n')
            {
                assert_eq!(
                    text.lines().collect::<Vec<_>>(),
                    [title.to_str().unwrap(), "1", "True"]
                );
                break;
            }
            assert!(
                began.elapsed() < std::time::Duration::from_secs(30),
                "the restarted launcher did not report"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn a_change_is_saved_at_once_however_the_game_was_started() {
        let _guard = test_env_lock();
        let home = std::env::temp_dir().join(format!("leila-menu-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        unsafe {
            std::env::remove_var("LEILA_MENU_FILE");
            std::env::set_var("LEILA_HOME", &home);
        }
        let mut menu = Menu { values: ITEMS.iter().map(|_| String::new()).collect(), started: Vec::new(), launched: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        menu.started = menu.values.clone();
        let dlss = ITEMS.iter().position(|i| i.var == "LEILA_MENU_DLSS").expect("in the menu");
        menu.change_and_save(dlss, 1);
        let text = std::fs::read_to_string(home.join("leila-settings.txt")).expect("saved without a save line");
        assert!(text.contains("LEILA_MENU_DLSS=quality"), "{text}");
        assert_eq!(menu.note, "SAVED. APPLIES WHEN LEILA.EXE STARTS THE GAME");
        menu.values[dlss] = "off".to_owned();
        let fps = ITEMS.iter().position(|i| i.var == "LEILA_MENU_FPS").expect("in the menu");
        menu.values[fps] = "120".to_owned();
        menu.started = menu.values.clone();
        menu.change_and_save(fps, 1);
        let text = std::fs::read_to_string(home.join("leila-settings.txt")).unwrap();
        assert!(text.lines().any(|line| line == "LEILA_MENU_DLSS=quality"));
        assert!(text.lines().any(|line| line == "LEILA_MENU_FPS=60"));

        let ambient = ITEMS.iter().position(|i| i.var == "LEILA_AMBIENT").expect("in the menu");
        menu.values[ambient] = "constant:0.25".to_owned();
        menu.launched = menu.values.clone();
        menu.started = menu.values.clone();
        menu.change_and_save(ambient, 1);
        menu.change_and_save(ambient, -1);
        let text = std::fs::read_to_string(home.join("leila-settings.txt")).unwrap();
        assert!(text.lines().any(|line| line == "LEILA_AMBIENT=constant:0.25"), "{text}");
        let console = ITEMS.iter().position(|i| i.var == CONSOLE).expect("in the menu");
        menu.values[console].clear();
        menu.launched = menu.values.clone();
        menu.started = menu.values.clone();
        menu.change_and_save(console, 1);
        menu.change_and_save(console, -1);
        let text = std::fs::read_to_string(home.join("leila-settings.txt")).unwrap();
        assert!(!text.contains(CONSOLE), "{text}");

        for note in [menu.note.as_str(), "SAVED. ON NOW", "SAVED. APPLIES AT THE NEXT START", "NO FOLDER FOR THE SETTINGS FILE"] {
            assert!(note.len() <= COLUMNS as usize, "{note}");
            assert!(drawable(note), "{note}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_link_is_always_right_under_the_note() {
        let mut menu = Menu { values: ITEMS.iter().map(|_| String::new()).collect(), started: Vec::new(), launched: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        menu.started = menu.values.clone();
        for note in ["", "SAVED"] {
            menu.note = note.to_owned();
            for at in 0..ITEMS.len() + ACTIONS.len() {
                menu.at = at;
                let lines = menu.lines();
                assert_eq!(lines.len(), LINES as usize);
                let n = lines.len();
                assert!(lines[n - 2].starts_with("* = CHANGED") || lines[n - 2] == note, "{}", lines[n - 2]);
                assert_eq!(lines[n - 1], REPO);
                let about = &lines[n - 5..n - 2];
                if at == ITEMS.len() + PRELOAD {
                    assert_eq!(about, ABOUT_PRELOAD);
                } else if at == ITEMS.len() + CLEAR {
                    assert_eq!(about, ABOUT_CLEAR);
                } else if at == ITEMS.len() + EXPORT {
                    assert_eq!(about, ABOUT_EXPORT);
                } else if at == ITEMS.len() + IMPORT {
                    assert_eq!(about, ABOUT_IMPORT);
                } else if at < ITEMS.len() && ITEMS[at].var == MFG {
                    assert_eq!(about, ABOUT_MFG);
                } else if at < ITEMS.len() && ITEMS[at].var == S_RES {
                    assert_eq!(about, ABOUT_S_RES);
                } else if at < ITEMS.len() && ITEMS[at].var == FORCE_MFG {
                    assert_eq!(about, ABOUT_FORCE_MFG);
                } else if at < ITEMS.len() && ITEMS[at].var == "LEILA_SHADOW_LIFT" {
                    assert_eq!(about, ABOUT_SHADOW_LIFT);
                } else if at < ITEMS.len() {
                    if !matches!(ITEMS[at].var, DLSS | FRAMEGEN | "LEILA_HDR") {
                        assert_eq!(about, about_item(ITEMS[at].var));
                    }
                } else if at == ITEMS.len() + SAVE_RESTART {
                    assert_eq!(about, ABOUT_SAVE_RESTART);
                } else if at == ITEMS.len() + SAVE_NEXT {
                    assert_eq!(about, ABOUT_SAVE_NEXT);
                } else if at == ITEMS.len() + SAVE_QUIT {
                    assert_eq!(about, ABOUT_SAVE_QUIT);
                } else if at == ITEMS.len() + RESET {
                    assert_eq!(about, ABOUT_RESET);
                } else {
                    assert_eq!(about, ABOUT_CLOSE);
                }
            }
        }
        assert_eq!(ACTIONS[PRELOAD], "PRELOAD SHADERS (RESTARTS THE GAME)");
        assert!(CONFIRM_PRELOAD.len() <= COLUMNS as usize);
        assert_eq!(ACTIONS[CLEAR], "CLEAR SHADER CACHE (RESTARTS THE GAME)");
        assert_eq!(ACTIONS[RESET], "RESET ALL TO PLAY DEFAULTS");
        assert_eq!(ACTIONS[EXPORT], "EXPORT SAVE (TO SAVES IN THE GAME FOLDER)");
        assert_eq!(ACTIONS[IMPORT], "IMPORT SAVE (PICK FROM SAVES)");
        let pick = [PICK_TITLE, PICK_HINT, PICK_HELP, PICK_NONE, PICK_BACK, CONFIRM_IMPORT, "IMPORT FAILED: THAT ZIP IS DAMAGED OR NOT A SAVE"];
        for line in ABOUT_EXPORT.iter().chain(&ABOUT_IMPORT).chain(&ABOUT_PICK).chain(&ABOUT_CLEAR).chain(&pick).chain(&[CONFIRM_CLEAR]) {
            assert!(line.len() <= COLUMNS as usize, "{line}");
            assert!(drawable(line), "{line}");
        }
        assert!(ABOUT_MFG.iter().all(|l| l.len() <= COLUMNS as usize));
        assert!(ABOUT_FORCE_MFG.iter().all(|l| l.len() <= COLUMNS as usize && drawable(l)));
        for line in ABOUT_NO_DLSS {
            assert!(line.len() <= COLUMNS as usize && drawable(line), "{line}");
        }
        let dlss = ITEMS.iter().position(|i| i.var == DLSS).expect("in the menu");
        menu.at = dlss;
        menu.values[dlss] = "quality".to_owned();

        let lines = menu.lines_with_streamline(false);
        assert_eq!(&lines[lines.len() - 5..lines.len() - 2], ABOUT_NO_DLSS);

        let lines = menu.lines_with_streamline(true);
        assert_eq!(&lines[lines.len() - 5..lines.len() - 2], about_item(DLSS));

        menu.values[dlss] = "off".to_owned();
        for configured in [false, true] {
            let lines = menu.lines_with_streamline(configured);
            assert_eq!(&lines[lines.len() - 5..lines.len() - 2], about_item(DLSS));
        }
        assert_eq!(ITEMS.iter().filter(|i| i.var == MFG).count(), 1);
        for line in ABOUT_FRAMEGEN_RESTART {
            assert!(line.len() <= COLUMNS as usize && drawable(line), "{line}");
        }
        let fg = ITEMS.iter().position(|i| i.var == FRAMEGEN).expect("in the menu");
        menu.at = fg;
        menu.values[fg] = "0".to_owned();
        menu.change(fg, 1);
        assert_eq!(menu.values[fg], "2");
        assert_eq!(menu.note, "RESTART REQUIRED TO ENABLE FRAME GENERATION");
        let lines = menu.lines();
        assert_eq!(&lines[lines.len() - 5..lines.len() - 2], ABOUT_FRAMEGEN_RESTART);
        menu.change(fg, -1);
        assert!(menu.note.is_empty());
        let lines = menu.lines();
        assert_eq!(&lines[lines.len() - 5..lines.len() - 2], about_item(FRAMEGEN));
    }

    #[test]
    fn the_picture_line_is_the_consoles() {
        let mut menu = Menu { values: ITEMS.iter().map(|_| String::new()).collect(), started: Vec::new(), launched: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        menu.started = menu.values.clone();
        let at = |var: &str| ITEMS.iter().position(|i| i.var == var).expect("in the menu");
        let (console, x, s, dlss) = (at(CONSOLE), at(X_RES), at(S_RES), at(DLSS));
        "series-x".clone_into(&mut menu.values[console]);
        menu.at = console;
        assert!(menu.rows().contains(&x) && !menu.rows().contains(&s));
        assert_eq!(menu.step(-1), x);
        assert!(!menu.rows().contains(&s));
        "series-s".clone_into(&mut menu.values[console]);
        assert!(menu.rows().contains(&s) && !menu.rows().contains(&x));
        let out = at(S_OUT);
        assert!(menu.rows().contains(&out));
        "1440".clone_into(&mut menu.values[out]);
        menu.change(out, 1);
        assert_eq!((menu.values[out].as_str(), menu.note.as_str()), ("4k", S_OUT_4K_NOTE));
        menu.change(out, 1);
        assert!(menu.note.is_empty());
        "series-x".clone_into(&mut menu.values[console]);
        assert!(!menu.rows().contains(&out));
        "series-s".clone_into(&mut menu.values[console]);
        assert_eq!(menu.step(-1), s);
        let shown = menu.rows();
        assert_eq!(menu.step(1), shown[shown.iter().position(|&r| r == console).unwrap() + 1]);
        "quality".clone_into(&mut menu.values[dlss]);
        "720".clone_into(&mut menu.values[s]);
        menu.change(s, 1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("626", "balanced"));
        menu.change(s, 1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("540", "performance"));
        menu.change(dlss, -2);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("720", "quality"));
        menu.change(dlss, -1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("720", "off"));
        menu.change(s, -1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("360", "ultraperformance"));
        assert!(ITEMS[s].values.iter().all(|(v, _)| *v != "1080"));
        menu.change(dlss, 1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("720", "off"));
        menu.change(dlss, -1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("360", "ultraperformance"));
        "series-x".clone_into(&mut menu.values[console]);
        menu.change(dlss, 1);
        assert_eq!(menu.values[dlss], "dlaa");
        menu.change(console, 1);
        assert_eq!(menu.values[console], "series-s");
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("720", "quality"));
        "off".clone_into(&mut menu.values[dlss]);
        "626".clone_into(&mut menu.values[s]);
        menu.change(s, -1);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("720", "off"));
        menu.change(s, 2);
        assert_eq!((menu.values[s].as_str(), menu.values[dlss].as_str()), ("540", "performance"));
        menu.at = s;
        assert_eq!(&menu.lines()[menu.lines().len() - 5..menu.lines().len() - 2], ABOUT_S_RES);
        for line in ABOUT_S_RES {
            assert!(line.len() <= COLUMNS as usize && drawable(line), "{line}");
        }
    }

    #[test]
    fn key_bindings_are_shown_and_written() {
        let text = "# keys\r\nSensitivity = 0.135\r\nRT = Mouse1\r\nY = F # car\r\nY = G\r\n";
        let edited = binds::edited(text, "Y", "E");
        assert_eq!(edited, "# keys\r\nSensitivity = 0.135\r\nRT = Mouse1\r\nY = E\r\n");
        assert!(binds::edited("A = Shift\n", "LB", "Tab").ends_with("LB = Tab\n"));
        let b = binds::Binds::of(&edited);
        assert_eq!((b.value("rt").as_str(), b.value("Y").as_str(), b.value("LB").as_str()), ("MOUSE1", "E", ""));
        assert_eq!((binds::name(b'W'), binds::name(1), binds::name(0xA2)), ("W".to_owned(), "Mouse1".to_owned(), "0xA2".to_owned()));
        let mut menu = Menu { values: ITEMS.iter().map(|_| String::new()).collect(), started: Vec::new(), launched: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: Some(b), backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        menu.started = menu.values.clone();
        let mut fixed = [BINDS_TITLE, BINDS_HINT, BINDS_HELP, BINDS_BACK, BINDS_OFF, BINDS_LOST, "COULD NOT SAVE BINDINGS.INI", "MOUSE SENSITIVITY: 0.150"].map(str::to_owned).to_vec();
        fixed.extend(binds::ROWS.iter().map(|(_, l)| format!("PRESS A KEY OR MOUSE BUTTON: {l}")));
        let mut measure = Measure::new();
        for at in 0..=binds::ROWS.len() {
            menu.binds.as_mut().expect("shown").at = at;
            let lines = menu.lines();
            assert_eq!(lines.len(), 3 + ROWS + 1 + 3 + 2);
            assert_eq!(&lines[lines.len() - 5..lines.len() - 2], ABOUT_BINDS);
            assert!(lines.iter().any(|l| l.starts_with('>')));
            fixed.extend(lines);
            let view = menu.view();
            assert_eq!(view.picked.map(|i| menu.visible_layout().1[i]), Some(at));
            for pct in SCALES {
                assert_fits(&view, &Layout::new(pct), &mut measure);
            }
        }
        for line in fixed.iter().map(String::as_str).chain(ABOUT_BINDS) {
            assert!(line.len() <= COLUMNS as usize, "{line}");
            assert!(drawable(line), "{line}");
        }
    }

    #[test]
    fn a_wait_for_a_key_ends_when_the_window_is_not_in_front() {
        let pressed = |vk: usize| {
            let mut down = [false; 256];
            down[vk] = true;
            down
        };
        let mut b = binds::Binds::of("Y = F\n");
        assert_eq!(b.heard_from(false, || panic!("keys asked for with no wait")), binds::Heard::Nothing);
        b.waiting = Some([false; 256]);
        assert_eq!(b.heard_from(true, || [false; 256]), binds::Heard::Nothing);
        assert_eq!(b.heard_from(true, || pressed(0x1B)), binds::Heard::Nothing);
        assert!(b.waiting.is_some());
        assert_eq!(b.heard_from(true, || pressed(usize::from(b'E'))), binds::Heard::Key(b'E'));
        assert!(b.waiting.is_none());
        b.waiting = Some([false; 256]);
        assert_eq!(b.heard_from(false, || panic!("keys asked for while not in front")), binds::Heard::Lost);
        assert!(b.waiting.is_none(), "the wait went on");
        assert_eq!(b.heard_from(true, || panic!("keys asked for after the wait ended")), binds::Heard::Nothing);
        assert_eq!(b.value("Y"), "F");
    }

    #[test]
    fn a_preset_sets_its_rows_and_a_row_changed_after_makes_it_custom() {
        let mut menu = blank_menu();
        let at = |var: &str| ITEMS.iter().position(|i| i.var == var).expect("in the menu");
        let (preset, console, x, s, dlss, rt) = (at(PRESET), at(CONSOLE), at(X_RES), at(S_RES), at(DLSS), at(RT));
        assert_eq!((preset, x, s, console), (0, 2, 3, 4));
        "custom".clone_into(&mut menu.values[preset]);
        let before = menu.values.clone();
        menu.change(preset, 1);
        assert_eq!((menu.preset_pick.as_deref(), menu.note.as_str()), (Some("ultra"), PRESET_ASK));
        assert_eq!(menu.values, before);
        assert!(menu.apply_picked_preset() && !menu.apply_picked_preset());
        assert_eq!(menu.values[preset], "ultra");
        assert_eq!((menu.values[console].as_str(), menu.values[s].as_str(), menu.values[dlss].as_str(), menu.values[rt].as_str()), ("series-s", "540", "performance", "off"));
        menu.change(preset, -2);
        assert_eq!(menu.preset_pick, None);
        menu.change(preset, -1);
        assert_eq!(menu.preset_pick.as_deref(), Some("custom"));
        menu.change(preset, -1);
        assert_eq!(menu.preset_pick.as_deref(), Some("custom"));
        menu.change(preset, 1);
        assert_eq!((menu.preset_pick.as_deref(), menu.values[preset].as_str()), (None, "ultra"));
        menu.change(preset, 5);
        assert_eq!(menu.preset_pick.as_deref(), Some("max"));
        menu.change(preset, 1);
        assert_eq!((menu.preset_pick.as_deref(), menu.values[x].as_str() == "4k"), (Some("max"), false));
        assert!(menu.apply_picked_preset());
        assert_eq!(menu.values[preset], "max");
        assert_eq!((menu.values[console].as_str(), menu.values[x].as_str(), menu.values[dlss].as_str(), menu.values[rt].as_str()), ("series-x", "4k", "dlaa", "software"));
        for (name, rows) in PRESETS {
            assert!(ITEMS[preset].values.iter().any(|(v, _)| v == name), "{name}");
            for (var, value) in *rows {
                assert!(PRESET_ROWS.contains(var), "{name} {var}");
                assert!(ITEMS[at(var)].values.iter().any(|(v, _)| v == value), "{name} {var}={value}");
            }
        }
        menu.change(rt, -1);
        assert_eq!((menu.values[rt].as_str(), menu.values[preset].as_str()), ("off", "custom"));
    }

    #[test]
    #[ignore = "writes pictures; run with LEILA_MENU_SHOT"]
    fn menu_pictures() {
        let Some(dir) = std::env::var_os("LEILA_MENU_SHOT") else { return };
        let dir = std::path::Path::new(&dir);
        let height = std::env::var("LEILA_MENU_SHOT_HEIGHT").ok().and_then(|v| v.parse().ok()).unwrap_or(1080);
        let layout = Layout::new(ui_scale(height));
        let shot = |name: &str, canvas: &Canvas, (w, h): (u32, u32)| {
            let pitch = canvas.width as usize * 4;
            let picture = canvas.pack(DXGI_FORMAT_R8G8B8A8_UNORM, pitch).expect("packed");
            let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
            for y in 0..h as usize {
                for x in 0..w as usize {
                    ppm.extend_from_slice(&picture[y * pitch + x * 4..y * pitch + x * 4 + 3]);
                }
            }
            std::fs::write(dir.join(format!("{name}.ppm")), ppm).unwrap();
        };
        let mut menu = blank_menu();
        let page = ITEMS.iter().position(|i| i.var == PAGE).unwrap();
        for (n, (value, _)) in ITEMS[page].values.iter().enumerate() {
            (*value).clone_into(&mut menu.values[page]);
            menu.at = if n == 0 { 0 } else { page };
            shot(&format!("menu-{n}-{value}"), &render(&menu.view(), &layout).expect("a picture"), (layout.width, layout.height));
        }
        turn_to(&mut menu, "lighting");
        menu.at = ITEMS.iter().position(|i| i.var == "LEILA_SHADOW_LIFT").unwrap();
        "0.3".clone_into(&mut menu.values[menu.at]);
        menu.note = "SAVED. ON NOW".to_owned();
        shot("menu-changed", &render(&menu.view(), &layout).expect("a picture"), (layout.width, layout.height));
        menu.note.clear();
        menu.binds = Some(binds::Binds::of("MoveUp = W\nRT = Mouse1\nSensitivity = 0.135\n"));
        shot("menu-bindings", &render(&menu.view(), &layout).expect("a picture"), (layout.width, layout.height));
        menu.binds = None;
        menu.picking = true;
        shot("menu-saves-none", &render(&menu.view(), &layout).expect("a picture"), (layout.width, layout.height));
        menu.imports = vec!["save 2026-11-27 23-45-10.zip".to_owned(), "my save.zip".to_owned()];
        shot("menu-saves", &render(&menu.view(), &layout).expect("a picture"), (layout.width, layout.height));
        let (pill, size) = render_pill("FPS: 27.5  FG: 55.0", &layout).expect("a picture");
        shot("fps-line", &pill, size);
    }

    #[test]
    fn values_cycle_both_ways() {
        let mut menu = Menu { values: ITEMS.iter().map(|i| i.values[0].0.to_owned()).collect(), started: Vec::new(), launched: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        menu.started = menu.values.clone();
        let row = ITEMS.iter().position(|i| i.var == "LEILA_PANEL_SEE").expect("in the menu");
        let n = ITEMS[row].values.len();
        for _ in 0..n {
            menu.change(row, 1);
        }
        assert_eq!(menu.values[row], ITEMS[row].values[0].0);
        menu.change(row, -1);
        assert_eq!(menu.values[row], ITEMS[row].values[n - 1].0);
    }

    #[test]
    fn a_value_set_by_hand_stays_in_the_cycle_both_ways() {
        let mut menu = Menu { values: ITEMS.iter().map(|_| String::new()).collect(), started: Vec::new(), launched: Vec::new(), at: 0, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: Vec::new(), import_at: 0, picking: false, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        let ambient = ITEMS.iter().position(|i| i.var == "LEILA_AMBIENT").expect("in the menu");
        let listed = ITEMS[ambient].values;
        for own in ["1.5", "constant:0.25"] {
            own.clone_into(&mut menu.values[ambient]);
            menu.launched = menu.values.clone();
            for step in [1, -1] {
                let mut seen = Vec::new();
                for _ in 0..=listed.len() {
                    menu.change(ambient, step);
                    seen.push(menu.values[ambient].clone());
                }
                let mut round: Vec<&str> = listed.iter().map(|(v, _)| *v).collect();
                if step < 0 {
                    round.reverse();
                }
                round.push(own);
                assert_eq!(seen, round, "step {step}");
            }
        }
    }

    #[test]
    fn vehicle_auto_center_zero_is_normalized_to_off() {
        let item = ITEMS.iter().find(|i| i.var == "LEILA_VEHICLE_AUTO_CENTER").expect("in the menu");
        assert_eq!(shown_value(item, ""), "OFF");
        assert_eq!(shown_value(item, "1"), "ON");
        let prev = std::env::var_os("LEILA_VEHICLE_AUTO_CENTER");
        unsafe { std::env::set_var("LEILA_VEHICLE_AUTO_CENTER", "0") };
        let menu = Menu::new();
        let idx = ITEMS.iter().position(|i| i.var == "LEILA_VEHICLE_AUTO_CENTER").unwrap();
        assert_eq!(menu.values[idx], "");
        assert_eq!(menu.started[idx], "");
        assert_eq!(shown_value(item, &menu.values[idx]), "OFF");
        unsafe {
            match prev {
                Some(v) => std::env::set_var("LEILA_VEHICLE_AUTO_CENTER", v),
                None => std::env::remove_var("LEILA_VEHICLE_AUTO_CENTER"),
            }
        }
    }

    #[test]
    fn a_shared_save_name_is_shown_in_letters_the_menu_has() {
        let names = vec!["save 2026-11-27 23-45-10.zip".to_owned(), "my save ~ 100% [\u{e9}] and a very long name that goes on and on.zip".to_owned()];
        let mut menu = Menu { values: ITEMS.iter().map(|_| String::new()).collect(), started: Vec::new(), launched: Vec::new(), at: ITEMS.len() + IMPORT, note: String::new(), changed: false, painted: None, buffers: None, failed: false, failed_at: None, imports: names, import_at: 0, picking: true, binds: None, backbuffer: (0, 0), last_cursor: None, preset_pick: None };
        menu.started = menu.values.clone();
        let check = |menu: &Menu| {
            let lines = menu.lines();
            assert_eq!(lines.len(), LINES as usize);
            assert_eq!(lines[lines.len() - 1], REPO);
            assert_eq!(&lines[lines.len() - 5..lines.len() - 2], ABOUT_PICK);
            for line in &lines {
                assert!(line.len() <= COLUMNS as usize, "{line}");
                assert!(drawable(line), "{line}");
            }
            let mut measure = Measure::new();
            let view = menu.view();
            assert_eq!(view.first_slot() + view.rows.len(), (menu.imports.len() + 1 + view.first_slot()).min(ROWS));
            for pct in SCALES {
                assert_fits(&view, &Layout::new(pct), &mut measure);
            }
            lines
        };
        let lines = check(&menu);
        assert!(lines.iter().any(|l| l == "> SAVE 2026-11-27 23-45-10.ZIP"), "{lines:?}");
        assert!(lines.iter().any(|l| l == &format!("  {PICK_BACK}")), "{lines:?}");
        menu.import_at = 1;
        check(&menu);
        menu.import_at = 2;
        assert!(check(&menu).iter().any(|l| l == &format!("> {PICK_BACK}")));
        menu.imports = (0..50).map(|i| format!("save {i}.zip")).collect();
        for at in [0, 25, 49, 50] {
            menu.import_at = at;
            let lines = check(&menu);
            let picked = if at == 50 { format!("> {PICK_BACK}") } else { format!("> SAVE {at}.ZIP") };
            assert!(lines.contains(&picked), "{at}: {lines:?}");
        }
        menu.imports.clear();
        menu.import_at = 0;
        let lines = check(&menu);
        assert!(lines.iter().any(|l| l == &format!("  {PICK_NONE}")));
        assert!(lines.iter().any(|l| l == &format!("> {PICK_BACK}")));
    }

    #[test]
    fn a_restart_asks_its_start_for_what_it_was_picked_for() {
        assert_eq!(Then::Play.switch(), "");
        assert_eq!(Then::Preload.switch(), "$env:LEILA_PRELOAD='1'; ");
        assert_eq!(Then::ClearShaders.switch(), "$env:LEILA_CLEAR_SHADERS='1'; ");
    }

    fn blank_menu() -> Menu {
        let values: Vec<String> = ITEMS.iter().map(|i| i.values[0].0.to_owned()).collect();
        Menu {
            started: values.clone(),
            launched: values.clone(),
            values,
            at: 0,
            note: String::new(),
            changed: false,
            painted: None,
            buffers: None,
            failed: false,
            failed_at: None,
            imports: Vec::new(),
            import_at: 0,
            picking: false,
            binds: None,
            backbuffer: (1920, 1080),
            last_cursor: None, preset_pick: None,
        }
    }

    fn cell_center(width: u32, height: u32, line: usize, col: u32) -> (u32, u32) {
        let l = Layout::new(ui_scale(height));
        let (box_x, box_y, ..) = l.placed((width, height));
        let y = match line {
            0 => l.title_y + 2,
            1 | 2 => l.help_y + 2,
            line if line < 3 + ROWS => {
                let (top, bottom) = l.band(line - 3);
                (top + bottom) / 2
            }
            _ => l.about_y + 2,
        };
        (box_x + cell_x(&l, col), box_y + y)
    }

    fn cell_x(l: &Layout, col: u32) -> u32 {
        match col {
            0..=29 => l.label_x + col,
            30 | 40 => l.value_x + 1,
            _ => l.step_x + col,
        }
    }

    fn hit(row: usize, col: u32) -> Option<BoxHit> {
        Some(BoxHit { row, x: cell_x(&Layout::new(ui_scale(1080)), col) })
    }

    fn with_temp_settings_file<F: FnOnce(&std::path::Path)>(f: F) {
        let _guard = test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        let prev_file = std::env::var_os("LEILA_MENU_FILE");
        let prev_home = std::env::var_os("LEILA_HOME");
        unsafe {
            std::env::set_var("LEILA_MENU_FILE", &file);
            std::env::remove_var("LEILA_HOME");
        }
        f(&file);
        unsafe {
            match prev_file {
                Some(v) => std::env::set_var("LEILA_MENU_FILE", v),
                None => std::env::remove_var("LEILA_MENU_FILE"),
            }
            match prev_home {
                Some(v) => std::env::set_var("LEILA_HOME", v),
                None => std::env::remove_var("LEILA_HOME"),
            }
        }
    }

    #[test]
    fn client_to_backbuffer_maps_and_rejects_out_of_bounds() {
        assert_eq!(client_to_backbuffer(0, 0, 1280, 720, 1920, 1080), Some((0, 0)));
        assert_eq!(client_to_backbuffer(640, 360, 1280, 720, 1920, 1080), Some((960, 540)));
        assert_eq!(client_to_backbuffer(1279, 719, 1280, 720, 1920, 1080), Some((1918, 1078)));
        assert_eq!(client_to_backbuffer(-1, 10, 1280, 720, 1920, 1080), None);
        assert_eq!(client_to_backbuffer(1280, 10, 1280, 720, 1920, 1080), None);
        assert_eq!(client_to_backbuffer(10, 720, 1280, 720, 1920, 1080), None);
        assert_eq!(client_to_backbuffer(0, 0, 0, 720, 1920, 1080), None);
        assert_eq!(client_to_backbuffer(0, 0, 1280, 720, 0, 1080), None);
    }

    #[test]
    fn hit_test_menu_box_handles_headers_edges_scrolled_rows_and_hidden_console_row() {
        let mut menu = blank_menu();
        let (w, h) = (1920, 1080);
        let layout = menu.layout();
        let (box_x, box_y, box_w, box_h) = layout.placed((w, h));
        assert_eq!((box_w, box_h), (layout.width, layout.height));
        assert_eq!(menu.hit_test((box_x - 1, box_y + 10)), None);
        assert_eq!(menu.hit_test((box_x + 2, box_y + 2)), None);
        let beside = cell_center(w, h, 3, 5).1;
        assert_eq!(menu.hit_test((box_x + layout.row_x0 - 1, beside)), None);
        assert_eq!(menu.hit_test((box_x + layout.row_x1, beside)), None);
        assert_eq!(menu.hit_test(cell_center(w, h, 0, 5)), None);
        assert_eq!(menu.hit_test(cell_center(w, h, 2, 5)), None);
        assert_eq!(menu.hit_test(cell_center(w, h, 3 + ROWS, 5)), None);

        let console_idx = ITEMS.iter().position(|i| i.var == CONSOLE).unwrap();
        let x_idx = ITEMS.iter().position(|i| i.var == X_RES).unwrap();
        let s_idx = ITEMS.iter().position(|i| i.var == S_RES).unwrap();
        "series-x".clone_into(&mut menu.values[console_idx]);
        menu.at = x_idx;
        let (_, visible_x) = menu.visible_layout();
        let x_slot = visible_x.iter().position(|&r| r == x_idx).unwrap();
        assert!(!visible_x.contains(&s_idx));
        assert_eq!(
            menu.hit_test(cell_center(w, h, 3 + x_slot, 30)),
            hit(x_idx, 30)
        );
        assert_eq!(
            menu.hit_test(cell_center(w, h, 3 + x_slot + 1, 10)),
            hit(visible_x[x_slot + 1], 10)
        );

        "series-s".clone_into(&mut menu.values[console_idx]);
        menu.at = s_idx;
        let (_, visible_s) = menu.visible_layout();
        let s_slot = visible_s.iter().position(|&r| r == s_idx).unwrap();
        assert!(!visible_s.contains(&x_idx));
        assert_eq!(
            menu.hit_test(cell_center(w, h, 3 + s_slot, 32)),
            hit(s_idx, 32)
        );

        let page = ITEMS.iter().position(|i| i.var == PAGE).unwrap();
        let long = ITEMS[page].values.iter().map(|(v, _)| *v).find(|v| {
            turn_to(&mut menu, v);
            menu.rows().len() > ROWS
        });
        let Some(long) = long else { return };
        turn_to(&mut menu, long);
        menu.at = ITEMS.len() + CLOSE;
        let (first_slot, visible_scrolled) = menu.visible_layout();
        assert_eq!(first_slot, 0);
        assert!(visible_scrolled[0] > 0);
        assert_eq!(
            hit_test_menu_box(cell_center(w, h, 3, 12), (w, h), &layout, first_slot, &visible_scrolled),
            hit(visible_scrolled[0], 12)
        );
        assert_eq!(
            hit_test_menu_box(cell_center(w, h, 3 + ROWS - 1, 4), (w, h), &layout, first_slot, &visible_scrolled),
            hit(visible_scrolled[ROWS - 1], 4)
        );
    }

    fn turn_to(menu: &mut Menu, name: &str) {
        let page = ITEMS.iter().position(|i| i.var == PAGE).unwrap();
        name.clone_into(&mut menu.values[page]);
    }

    #[test]
    fn hover_updates_selection_only_when_cursor_moves() {
        let mut menu = blank_menu();
        let pos_row3 = cell_center(1920, 1080, 3 + 3, 10);
        let shown = menu.rows();
        menu.handle_hover(Some(pos_row3));
        assert_eq!(menu.at, shown[3]);
        assert!(menu.changed);

        menu.changed = false;
        menu.at = menu.step(1);
        assert_eq!(menu.at, shown[4]);
        menu.handle_hover(Some(pos_row3));
        assert_eq!(menu.at, shown[4]);
        assert!(!menu.changed);

        turn_to(&mut menu, "tools");
        menu.at = ITEMS.len() + PRELOAD;
        let (_, visible) = menu.visible_layout();
        let preload_slot = visible.iter().position(|&r| r == ITEMS.len() + PRELOAD).unwrap();
        let pos_a = cell_center(1920, 1080, 3 + preload_slot, 5);
        let pos_b = cell_center(1920, 1080, 3 + preload_slot, 15);
        menu.last_cursor = Some(pos_a);
        menu.note = CONFIRM_PRELOAD.to_owned();
        menu.handle_hover(Some(pos_b));
        assert_eq!(menu.at, ITEMS.len() + PRELOAD);
        assert_eq!(menu.note, CONFIRM_PRELOAD);

        let other_pos = cell_center(1920, 1080, 3 + preload_slot + 1, 5);
        menu.handle_hover(Some(other_pos));
        assert_ne!(menu.at, ITEMS.len() + PRELOAD);
        assert!(menu.note.is_empty());
    }

    #[test]
    fn left_click_cycles_setting_left_and_right_around_arrows() {
        with_temp_settings_file(|file| {
            let mut menu = blank_menu();
            let dlss_idx = ITEMS.iter().position(|i| i.var == DLSS).unwrap();
            let dlss_line = menu.rows().iter().position(|&r| r == dlss_idx).unwrap();
            let pos_lt = cell_center(1920, 1080, 3 + dlss_line, 30);
            let hit_lt = menu.hit_test(pos_lt);
            menu.handle_left_click(hit_lt);
            assert_eq!(menu.at, dlss_idx);
            assert_eq!(menu.values[dlss_idx], "off");

            let pos_gt = cell_center(1920, 1080, 3 + dlss_line, 35);
            let hit_gt = menu.hit_test(pos_gt);
            menu.handle_left_click(hit_gt);
            assert_eq!(menu.values[dlss_idx], "quality");

            let async_idx = ITEMS.iter().position(|i| i.var == "LEILA_ASYNC_SUBMIT").unwrap();
            turn_to(&mut menu, "advanced");
            menu.at = async_idx;
            let (_, visible) = menu.visible_layout();
            let slot = visible.iter().position(|&r| r == async_idx).unwrap();
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + slot, 40)));
            assert_eq!(menu.values[async_idx], "1");
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + slot, 45)));
            assert_eq!(menu.values[async_idx], "");
            assert!(file.exists());
        });
    }

    #[test]
    fn left_click_executes_actions_and_two_click_confirmation() {
        with_temp_settings_file(|file| {
            let mut menu = blank_menu();
            let dlss_idx = ITEMS.iter().position(|i| i.var == DLSS).unwrap();
            menu.values[dlss_idx] = "off".to_owned();
            turn_to(&mut menu, "tools");
            menu.at = ITEMS.len() + SAVE_NEXT;
            let (_, visible) = menu.visible_layout();
            let save_slot = visible.iter().position(|&r| r == ITEMS.len() + SAVE_NEXT).unwrap();
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + save_slot, 8)));
            let saved = std::fs::read_to_string(file).unwrap();
            assert!(saved.contains("LEILA_MENU_DLSS=off"), "{saved}");

            let reset_row = ITEMS.len() + RESET;
            let reset_slot = visible.iter().position(|&r| r == reset_row).unwrap();
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + reset_slot, 8)));
            assert!(!file.exists());
            assert_eq!(menu.note, "RESET. PLAY DEFAULTS AT THE NEXT START");

            let export_row = ITEMS.len() + EXPORT;
            let export_slot = visible.iter().position(|&r| r == export_row).unwrap();
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + export_slot, 8)));
            assert_eq!(menu.note, "SAVE FOLDERS NOT KNOWN IN THIS START");

            let preload_row = ITEMS.len() + PRELOAD;
            let preload_slot = visible.iter().position(|&r| r == preload_row).unwrap();
            let preload_hit = menu.hit_test(cell_center(1920, 1080, 3 + preload_slot, 8));
            menu.handle_left_click(preload_hit);
            assert_eq!(menu.note, CONFIRM_PRELOAD);
            assert!(!file.exists());
            menu.handle_left_click(preload_hit);
            assert_eq!(menu.note, "SAVED. START THE LAUNCHER AGAIN YOURSELF");

            let import_row = ITEMS.len() + IMPORT;
            let import_slot = visible.iter().position(|&r| r == import_row).unwrap();
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + import_slot, 8)));
            assert!(menu.picking);

            menu.picking = false;
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
            let close_row = ITEMS.len() + CLOSE;
            menu.at = close_row;
            let (_, visible_end) = menu.visible_layout();
            let close_slot = visible_end.iter().position(|&r| r == close_row).unwrap();
            menu.handle_left_click(menu.hit_test(cell_center(1920, 1080, 3 + close_slot, 4)));
            assert!(!Menu::open());
        });
    }

    #[test]
    fn picking_mode_click_confirm_back_and_empty_layout() {
        let mut menu = blank_menu();
        menu.picking = true;
        menu.imports = vec!["save-a.zip".to_owned(), "save-b.zip".to_owned()];

        let hit_b = menu.hit_test(cell_center(1920, 1080, 4, 8));
        assert_eq!(hit_b, hit(1, 8));
        menu.handle_left_click(hit_b);
        assert_eq!(menu.import_at, 1);
        assert_eq!(menu.note, CONFIRM_IMPORT);

        menu.handle_left_click(hit_b);
        assert_ne!(menu.note, CONFIRM_IMPORT);

        let hit_back = menu.hit_test(cell_center(1920, 1080, 5, 8));
        assert_eq!(hit_back, hit(2, 8));
        menu.handle_left_click(hit_back);
        assert!(!menu.picking);
        assert!(menu.note.is_empty());

        menu.picking = true;
        menu.imports.clear();
        menu.import_at = 0;
        assert_eq!(menu.hit_test(cell_center(1920, 1080, 3, 8)), None);
        let hit_empty_back = menu.hit_test(cell_center(1920, 1080, 4, 8));
        assert_eq!(hit_empty_back, hit(0, 8));
        menu.handle_left_click(hit_empty_back);
        assert!(!menu.picking);
    }

    #[test]
    fn right_click_exits_picking_or_closes_menu() {
        let _guard = test_env_lock();
        let mut menu = blank_menu();
        crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        menu.picking = true;
        menu.note = CONFIRM_IMPORT.to_owned();
        menu.changed = false;

        menu.handle_right_click();
        assert!(!menu.picking);
        assert!(menu.note.is_empty());
        assert!(menu.changed);
        assert!(Menu::open());

        menu.note = "SAVED".to_owned();
        menu.changed = false;
        menu.handle_right_click();
        assert!(!Menu::open());
        assert!(menu.note.is_empty());
        assert!(menu.changed);
    }

    #[test]
    fn wheel_scroll_steps_selection_and_drains_notches() {
        let _guard = test_env_lock();
        crate::SETTINGS_MENU_WHEEL.store(0, Ordering::Relaxed);
        crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
        crate::push_settings_menu_wheel(120);
        assert_eq!(crate::take_settings_menu_wheel_notches(), 0);

        crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        crate::push_settings_menu_wheel(60);
        assert_eq!(crate::take_settings_menu_wheel_notches(), 0);
        crate::push_settings_menu_wheel(120);
        assert_eq!(crate::take_settings_menu_wheel_notches(), 1);
        crate::push_settings_menu_wheel(60);
        assert_eq!(crate::take_settings_menu_wheel_notches(), 1);
        crate::push_settings_menu_wheel(-240);
        assert_eq!(crate::take_settings_menu_wheel_notches(), -2);
        crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);

        let mut menu = blank_menu();
        menu.note = CONFIRM_PRELOAD.to_owned();
        menu.scroll(-2);
        assert_eq!(menu.at, menu.rows()[2]);
        assert!(menu.note.is_empty());
        assert!(menu.changed);
        menu.scroll(1);
        assert_eq!(menu.at, 1);

        menu.picking = true;
        menu.imports = vec!["a.zip".to_owned(), "b.zip".to_owned()];
        menu.import_at = 0;
        menu.scroll(1);
        assert_eq!(menu.import_at, 2);
        menu.scroll(-1);
        assert_eq!(menu.import_at, 0);
    }

    #[test]
    fn a_binding_is_shown_only_once_its_file_took_it() {
        use std::sync::atomic::Ordering::Relaxed;
        let dir = std::env::temp_dir().join(format!("leila-menu-binds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("bindings.ini");
        std::fs::write(&file, "Y = F\nSensitivity = 0.135\n").unwrap();
        let mut b = binds::Binds::read(file.clone()).expect("reads");
        let count = crate::MNK_BINDINGS_CHANGED.load(Relaxed);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!b.set("Y", "E"));
        assert_eq!(b.value("Y"), "F", "a key that was not saved is shown");
        assert_eq!(b.sensitivity(1), None);
        assert_eq!(b.value(binds::SENSITIVITY), "0.135");
        assert_eq!(crate::MNK_BINDINGS_CHANGED.load(Relaxed), count, "the game was told to read the file again");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(b.set("LB", "Tab"));
        assert_eq!((b.value("LB").as_str(), b.value("Y").as_str()), ("TAB", "F"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "Y = F\nSensitivity = 0.135\nLB = Tab\n");
        assert_eq!(crate::MNK_BINDINGS_CHANGED.load(Relaxed), count + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const SCALES: [u32; 7] = [50, 73, 95, 100, 117, 156, 275];

    fn drawable(line: &str) -> bool {
        line.chars().all(|c| c == ' ' || c.is_ascii_graphic())
    }

    struct Measure {
        canvas: Canvas,
        known: std::collections::HashMap<(String, Face), i32>,
    }

    impl Measure {
        fn new() -> Measure {
            Measure { canvas: Canvas::new(8, 8).expect("a canvas"), known: std::collections::HashMap::new() }
        }

        fn width(&mut self, text: &str, face: Face) -> i32 {
            if let Some(&known) = self.known.get(&(text.to_owned(), face)) {
                return known;
            }
            let wide = self.canvas.text_width(text, face);
            self.known.insert((text.to_owned(), face), wide);
            wide
        }
    }

    fn assert_fits(view: &View, layout: &Layout, m: &mut Measure) {
        let l = layout;
        let (pct, right) = (l.pct, (l.width - l.pad) as i32);
        let inner = right - l.pad as i32;
        let row = Face::mono(l.row_px, true);
        let foot = Face::mono(l.foot_px, false);
        let title = m.width(view.title, Face::head(l.title_px));
        let hint = m.width(view.hint, Face::mono(l.hint_px, false));
        assert!(title + l.pad as i32 + hint <= inner, "{} beside {}: at {pct}%", view.title, view.hint);
        assert!(m.width(view.help, Face::mono(l.help_px, false)) <= inner, "{} at {pct}%", view.help);
        assert!(view.first_slot() + view.rows.len() <= ROWS, "{} rows", view.rows.len());
        if let Some(lead) = view.lead {
            assert!(l.label_x as i32 + m.width(lead, row) <= right, "{lead} at {pct}%");
        }
        let space = m.width(" ", row);
        for shown in &view.rows {
            match shown {
                Row::Setting { label, value, mark, .. } => {
                    assert!(l.label_x as i32 + m.width(label, row) + space <= l.value_x as i32, "{label} runs into its value at {pct}%");
                    let mark_face = Face::mono(l.mark_px, true);
                    let mark_room = if mark.is_empty() { 0 } else { m.width(mark, mark_face) + m.width(" ", mark_face) };
                    let end = l.step_x as i32 + m.width(value, row) + m.width(" >", row);
                    assert!(end + mark_room <= right, "{label}: < {value} > {mark} ends at {end} of {right} at {pct}%");
                }
                Row::Bind { label, .. } => {
                    assert!(l.label_x as i32 + m.width(label, row) + space <= l.value_x as i32, "{label} runs into its keys at {pct}%");
                }
                Row::Line { text, .. } => {
                    assert!(l.label_x as i32 + m.width(text, row) <= right, "{text} at {pct}%");
                }
            }
        }
        for line in view.about.iter().copied().chain([view.note.as_str(), REPO]) {
            assert!(drawable(line), "{line}");
            assert!(m.width(line, foot) <= inner, "{line} at {pct}%");
        }
        assert!(l.value_x + m.width("<", row) as u32 <= l.step_x && l.step_x <= l.value_x + m.width("< ", row) as u32 + 1, "the arrow at {pct}%");
    }

    #[test]
    fn a_line_of_the_most_columns_fits_the_box_at_every_scale() {
        let mut m = Measure::new();
        let longest = "W".repeat(COLUMNS as usize);
        for pct in SCALES {
            let l = Layout::new(pct);
            let inner = (l.width - 2 * l.pad) as i32;
            assert!(m.width(&longest, Face::mono(l.foot_px, false)) <= inner, "under the list at {pct}%");
            assert!(m.width(&longest, Face::mono(l.help_px, false)) <= inner, "the help line at {pct}%");
            assert_eq!(m.width(&longest, Face::mono(l.foot_px, false)), m.width(&"i".repeat(COLUMNS as usize), Face::mono(l.foot_px, false)));
            assert!(l.title_y < l.help_y && l.help_y + l.help_px <= l.divider_y && l.divider_y < l.rows_y);
            assert!(l.band(ROWS - 1).1 <= l.footer_y && l.footer_y < l.about_y);
            assert!(l.about_y + 3 * l.foot_step <= l.note_y && l.note_y + l.foot_px <= l.repo_y && l.repo_y + l.foot_px < l.height);
            assert!(l.row_px < l.row_h && l.foot_px <= l.foot_step, "lines run into each other at {pct}%");
            assert!(l.row_x0 < l.label_x && l.label_x < l.value_x && l.value_x < l.step_x && l.step_x < l.row_x1 && l.row_x1 < l.width);
        }
        assert_eq!((Layout::new(100).width, Layout::new(100).height), (676, 596));
        assert_eq!((Layout::new(50).width, Layout::new(50).height), (Layout::new(73).width, Layout::new(73).height));
        assert!(Layout::new(50).row_px < Layout::new(73).row_px);
    }

    #[test]
    fn every_name_and_value_fits_its_row_at_every_scale() {
        let mut m = Measure::new();
        for pct in SCALES {
            let l = Layout::new(pct);
            for item in ITEMS {
                let rows: Vec<Row> = item
                    .values
                    .iter()
                    .map(|(_, shown)| Row::Setting { label: item.label, value: (*shown).to_owned(), colour: theme::TEXT, mark: if item.var == PAGE { "" } else { "*LIVE" } })
                    .collect();
                for rows in rows.chunks(ROWS) {
                    let view = View { title: TITLE, hint: "", help: "", lead: None, rows: rows.to_vec(), picked: None, about: [""; 3], about_colour: theme::CYAN, note: String::new() };
                    assert_fits(&view, &l, &mut m);
                }
            }
            let actions: Vec<Row> = ACTIONS.iter().map(|a| Row::Line { text: (*a).to_owned(), colour: theme::TEXT, strong: true }).collect();
            let view = View { title: TITLE, hint: "", help: "", lead: Some(PICK_NONE), rows: actions, picked: None, about: [""; 3], about_colour: theme::CYAN, note: String::new() };
            assert_fits(&view, &l, &mut m);
        }
    }

    #[test]
    fn the_row_picked_has_a_bar_and_the_arrows_stay_where_they_are() {
        let mut menu = blank_menu();
        for pct in SCALES {
            let l = Layout::new(pct);
            menu.at = menu.rows()[1];
            let picked = render(&menu.view(), &l).expect("a picture");
            menu.at = menu.rows()[2];
            let other = render(&menu.view(), &l).expect("a picture");
            assert_eq!((picked.width, picked.height), (l.width, l.height));
            let (top, bottom) = l.band(1);
            let mid = (top + bottom) / 2;
            assert_ne!(picked.pixel(l.row_x0 + s(8, layout_scale(pct)), mid), theme::BG, "{pct}%");
            assert_ne!(picked.pixel(l.row_x1 - s(8, layout_scale(pct)), mid), theme::BG, "{pct}%");
            assert_eq!(picked.pixel(l.row_x0 - 1, mid), theme::BG, "{pct}%");
            assert_eq!(picked.pixel(l.row_x1, mid), theme::BG, "{pct}%");
            assert_eq!(picked.pixel(l.row_x1 - 1, top - 1), theme::BG, "{pct}%");
            assert_eq!(other.pixel(l.row_x0, mid), theme::BG, "{pct}%");
            assert_eq!(other.pixel(l.row_x1 - 1, mid), theme::BG, "{pct}%");
            let drawn = |c: &Canvas, x0: u32, x1: u32, ground: Rgb| (x0..x1).any(|x| (top..bottom - s(1, layout_scale(pct))).any(|y| c.pixel(x, y) != ground));
            for c in [&picked, &other] {
                assert!(drawn(c, l.value_x, l.step_x, theme::CHIP), "no arrow at {pct}%");
                assert!(drawn(c, l.step_x, l.step_x + l.row_px, theme::CHIP), "no value at {pct}%");
            }
            assert!(!drawn(&other, l.value_x - l.row_px, l.value_x - s(7, layout_scale(pct)), theme::BG), "something before the value's chip at {pct}%");
            assert_eq!((setting_step(&l, l.value_x), setting_step(&l, l.step_x - 1), setting_step(&l, l.step_x)), (-1, -1, 1));
            assert_eq!(picked.pixel(0, 0), theme::PINK);
            assert_eq!(picked.pixel(0, l.height - 1), theme::CYAN);
            assert_eq!(picked.pixel(l.width - 1, 0), theme::BORDER);
            assert_eq!(picked.pixel(l.width - 1, l.height / 2), theme::BORDER);
        }
    }

    #[test]
    fn every_view_fits_its_box_at_every_scale() {
        let mut menu = blank_menu();
        let mut m = Measure::new();
        let page = ITEMS.iter().position(|i| i.var == PAGE).unwrap();
        let console = ITEMS.iter().position(|i| i.var == CONSOLE).unwrap();
        for series in ["series-x", "series-s"] {
            series.clone_into(&mut menu.values[console]);
            for (value, _) in ITEMS[page].values {
                turn_to(&mut menu, value);
                for at in menu.rows() {
                    menu.at = at;
                    let view = menu.view();
                    for pct in SCALES {
                        assert_fits(&view, &Layout::new(pct), &mut m);
                    }
                    let lines = view.lines();
                    assert_eq!(lines.len(), LINES as usize);
                    for line in &lines[1..] {
                        assert!(line.chars().count() <= COLUMNS as usize, "{line}");
                        assert!(drawable(line), "{line}");
                    }
                }
            }
        }
        let lift = ITEMS.iter().position(|i| i.var == "LEILA_SHADOW_LIFT").unwrap();
        turn_to(&mut menu, "lighting");
        "0.3".clone_into(&mut menu.values[lift]);
        menu.at = lift;
        let view = menu.view();
        assert!(view.rows.iter().any(|r| matches!(r, Row::Setting { mark: "*LIVE", .. })));
        for pct in SCALES {
            assert_fits(&view, &Layout::new(pct), &mut m);
        }
    }

    #[test]
    fn turning_the_page_shows_that_pages_rows() {
        let mut menu = blank_menu();
        let at = |var: &str| ITEMS.iter().position(|i| i.var == var).expect("in the menu");
        let (preset, page) = (at(PRESET), at(PAGE));
        let mut on_a_page = vec![0u32; ITEMS.len() + ACTIONS.len()];
        for (name, shown) in ITEMS[page].values {
            assert_eq!(menu.values[page], *name);
            menu.at = page;
            let rows = menu.rows();
            assert_eq!(&rows[..2], &[preset, page]);
            let settings = (0..ITEMS.len()).filter(|&i| i == preset || i == page || (page_of(ITEMS[i].var) == *name && ITEMS[i].var != S_RES && ITEMS[i].var != S_OUT));
            let actions = (0..ACTIONS.len()).filter(|&a| *name == "tools" || a >= CLOSE).map(|a| ITEMS.len() + a);
            assert_eq!(rows, settings.chain(actions).collect::<Vec<_>>(), "{name}");
            rows.iter().for_each(|&r| on_a_page[r] += 1);
            let view = menu.view();
            assert_eq!(view.rows.len(), rows.len().min(ROWS));
            assert_eq!(view.picked, Some(1));
            assert!(matches!(&view.rows[1], Row::Setting { label: "PAGE", value, mark: "", .. } if value.as_str() == *shown), "{:?}", view.rows[1]);
            for (drawn, &row) in view.rows.iter().zip(&menu.main_visible_rows()) {
                match (drawn, ITEMS.get(row)) {
                    (Row::Setting { label, .. }, Some(item)) => assert_eq!(*label, item.label),
                    (Row::Line { text, .. }, None) => assert_eq!(text, ACTIONS[row - ITEMS.len()]),
                    (drawn, _) => panic!("row {row} is drawn as {drawn:?}"),
                }
            }
            for step in [1, -1] {
                for _ in 0..rows.len() {
                    menu.at = menu.step(step);
                    assert!(rows.contains(&menu.at));
                }
                assert_eq!(menu.at, page);
            }
            menu.change(page, 1);
        }
        assert_eq!(menu.values[page], ITEMS[page].values[0].0, "a full turn comes back to the first page");
        let pages = ITEMS[page].values.len() as u32;
        for (row, &count) in on_a_page.iter().enumerate() {
            let everywhere = row == preset || row == page || row >= ITEMS.len() + CLOSE;
            let want = if ITEMS.get(row).is_some_and(|i| i.var == S_RES || i.var == S_OUT) { 0 } else if everywhere { pages } else { 1 };
            assert_eq!(count, want, "row {row}");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("leila-settings.txt");
        turn_to(&mut menu, "tools");
        menu.write_settings(&file).unwrap();
        assert!(!std::fs::read_to_string(&file).unwrap().contains(PAGE));
    }

    #[test]
    fn a_click_lands_on_the_row_drawn_there_at_every_scale() {
        let mut menu = blank_menu();
        let page = ITEMS.iter().position(|i| i.var == PAGE).unwrap();
        for pct in SCALES {
            let l = Layout::new(pct);
            let sizes = [(l.width + 300, l.height + 200), (l.width, l.height), (l.width - l.width / 4, l.height - l.height / 4)];
            for (value, _) in ITEMS[page].values {
                turn_to(&mut menu, value);
                menu.at = *menu.rows().last().unwrap();
                let (first_slot, visible) = menu.visible_layout();
                let view = menu.view();
                assert_eq!((view.first_slot(), view.rows.len()), (first_slot, visible.len()));
                let canvas = render(&view, &l).expect("a picture");
                for (i, &row) in visible.iter().enumerate() {
                    let (top, bottom) = l.band(first_slot + i);
                    assert!(top > l.divider_y && bottom <= l.footer_y, "row {row} at {pct}%");
                    assert!((l.label_x..l.value_x).any(|x| (top..bottom).any(|y| !matches!(canvas.pixel(x, y), theme::BG | theme::ROW_HI))), "row {row} is not drawn at {pct}%");
                    assert_eq!(canvas.pixel(l.row_x0 + s(8, layout_scale(pct)), (top + bottom) / 2) != theme::BG, row == menu.at, "row {row} at {pct}%");
                    for size in sizes {
                        let (box_x, box_y, w, h) = l.placed(size);
                        for (x, y) in [(l.row_x0, top), (l.row_x1 - 1, bottom - 1), (l.label_x, (top + bottom) / 2), (l.step_x, top + 1)] {
                            let want = (x < w && y < h).then_some(BoxHit { row, x });
                            assert_eq!(hit_test_menu_box((box_x + x, box_y + y), size, &l, first_slot, &visible), want, "row {row} at {pct}% in {size:?}");
                        }
                        for x in [l.row_x0 - 1, l.row_x1] {
                            assert_eq!(hit_test_menu_box((box_x + x, box_y + top), size, &l, first_slot, &visible), None);
                        }
                    }
                }
                let size = sizes[0];
                let (box_x, box_y, ..) = l.placed(size);
                let above = l.band(first_slot).0 - 1;
                let under = l.band(first_slot + visible.len() - 1).1;
                for y in [0, l.title_y, l.divider_y, above, under, l.footer_y, l.about_y, l.repo_y, l.height - 1] {
                    if y == under && first_slot + visible.len() < ROWS {
                        assert_eq!(l.slot_at((l.label_x, y)), Some(first_slot + visible.len()));
                    }
                    assert_eq!(hit_test_menu_box((box_x + l.label_x, box_y + y), size, &l, first_slot, &visible), None, "y {y} at {pct}%");
                }
                assert_eq!(hit_test_menu_box((box_x - 1, box_y + above + 1), size, &l, first_slot, &visible), None);
            }
        }
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160), (7680, 4320)] {
            menu.backbuffer = (width, height);
            turn_to(&mut menu, "picture");
            menu.at = 0;
            let l = menu.layout();
            assert_eq!(l, Layout::new(ui_scale(height)));
            let (first_slot, visible) = menu.visible_layout();
            let (box_x, box_y, w, h) = l.placed((width, height));
            assert_eq!((w, h), (l.width, l.height), "the box fits a picture of {width}x{height}");
            for (i, &row) in visible.iter().enumerate() {
                let (top, bottom) = l.band(first_slot + i);
                assert_eq!(menu.hit_test((box_x + l.label_x, box_y + (top + bottom) / 2)).map(|hit| hit.row), Some(row));
            }
        }
    }

    #[test]
    fn a_held_arrow_repeats_after_a_delay() {
        let ms = Duration::from_millis;
        assert_eq!((REPEAT_DELAY, REPEAT_EVERY), (ms(300), ms(60)));
        for (held, due) in [(0, 1), (10, 1), (299, 1), (300, 2), (359, 2), (360, 3), (419, 3), (420, 4), (900, 12)] {
            assert_eq!(presses_due(ms(held), true), due, "{held} ms");
        }
        assert_eq!(presses_due(ms(5000), false), 1);

        let start = std::time::Instant::now();
        let mut held = None;
        let presses: Vec<u64> = (0..=50).map(|i| i * 10).filter(|&t| key_press(&mut held, true, start + ms(t), true)).collect();
        assert_eq!(presses, [0, 300, 360, 420, 480]);
        assert!(!key_press(&mut held, false, start + ms(510), true));
        assert!(held.is_none());
        assert!(key_press(&mut held, true, start + ms(520), true));
        assert!(key_press(&mut held, true, start + ms(520 + 2000), true));
        assert!(!key_press(&mut held, true, start + ms(520 + 2010), true));
        assert!(key_press(&mut held, true, start + ms(520 + 2060), true));
        let mut held = None;
        let presses = (0..=200).filter(|&i| key_press(&mut held, true, start + ms(i * 10), i >= 100)).count();
        assert_eq!(presses, 1);
        let mut held = None;
        let presses = (0..=200).filter(|&i| key_press(&mut held, true, start + ms(i * 10), !(40..60).contains(&i))).count();
        assert_eq!(presses, 3);
    }

    #[test]
    fn the_frame_rate_line_has_a_box_of_its_own_width() {
        for pct in SCALES {
            let l = Layout::new(pct);
            let (room, height, margin) = l.pill();
            let (short, small) = render_pill("FPS: 27.5", &l).expect("a picture");
            let (long, wide) = render_pill("FPS: 127.5  FG: 765.0", &l).expect("a picture");
            assert_eq!((short.width, short.height), (l.width, height));
            assert!(small.0 < wide.0 && wide.0 < room && small.1 == height && margin > 0, "{pct}%");
            assert_eq!(long.pixel(0, 0), theme::PINK);
            assert_eq!(long.pixel(wide.0 - 1, height / 2), theme::BORDER);
            assert_eq!(long.pixel(wide.0, height / 2), theme::BG);
            assert!((0..wide.0).any(|x| (0..height).any(|y| long.pixel(x, y) == theme::TEXT)), "no text at {pct}%");
            let (_, cut) = render_pill(&"W".repeat(200), &l).expect("a picture");
            assert_eq!(cut.0, room);
        }
    }
}
