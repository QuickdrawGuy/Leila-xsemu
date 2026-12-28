use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const FETCH_D3D12: &str = include_str!("../../../../Scripts/get-d3d12.ps1");

#[derive(clap::Args)]
pub struct Play {
    pub exe: PathBuf,
    #[arg(long)]
    pub series_s: bool,
    #[arg(help = "Output resolution (`4k`, `1440`, `1080`, or `<W>x<H>`); left unset, the console's own default is used (1920x1080 for `--series-s`, 3840x2160 for Series X), so `--series-s` keeps the Series S profile's resolution. The startup advisor treats an unset resolution as no choice made")]
    #[arg(long)]
    pub res: Option<String>,
    #[arg(long, default_value = "off")]
    pub dlss: String,
    #[arg(long = "fg-type", default_value = "auto")]
    pub fg_type: String,
    #[arg(long)]
    pub framegen: Option<u32>,
    #[arg(long)]
    pub fps: Option<u32>,
    #[arg(long = "set", value_name = "NAME=VALUE")]
    pub set: Vec<String>,
}

fn resolution(res: &str) -> String {
    match res {
        "4k" | "2160" => "3840x2160".into(),
        "1440" | "1080to1440" => "2560x1440".into(),
        "1080" => "1920x1080".into(),
        other => other.into(),
    }
}

fn dlss_scale(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "dlaa" => "1",
        "ultraquality" => "0.77",
        "quality" => "0.667",
        "balanced" => "0.58",
        "performance" => "0.5",
        "ultraperformance" => "0.333",
        _ => return None,
    })
}

impl Play {
    pub fn explicit_resolution(&self) -> bool {
        self.res.is_some()
            || self.set.iter().any(|s| {
                s.split_once('=').is_some_and(|(k, v)| {
                    matches!(k.trim(), "LEILA_RESOLUTION" | "LEILA_NATIVE_OUTPUT" | "LEILA_NATIVE_SIZE")
                        && crate::advisor::valid_output_size(v)
                })
            })
    }
}

pub fn environment(p: &Play, given: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut set = |k: &str, v: String| out.push((k.to_owned(), v));
    let switch = |name: &str| {
        p.set.iter().rev().find_map(|s| s.split_once('=').filter(|(k, _)| k.trim() == name).map(|(_, v)| v.to_owned())).or_else(|| given(name))
    };
    if let Some(res) = &p.res {
        set("LEILA_RESOLUTION", resolution(res));
    }
    let fsr = p.fg_type.starts_with("fsr");
    match dlss_scale(&p.dlss) {
        Some(scale) => {
            set("LEILA_UPSCALER", "dlss".into());
            set("LEILA_UPSCALER_SCALE", scale.into());
        }
        None if fsr && p.fg_type == "fsr4" => {
            set("LEILA_UPSCALER", "fsr".into());
            set("LEILA_UPSCALER_SCALE", "0.667".into());
        }
        None => set("LEILA_UPSCALER", "off".into()),
    }
    match p.framegen.filter(|&n| n >= 2 && p.fg_type != "auto" && p.fg_type != "off") {
        Some(n) => {
            set("LEILA_FRAME_GENERATION", n.min(6).to_string());
            if fsr {
                set("LEILA_FRAME_GENERATOR", "fsr".into());
            } else if matches!(p.fg_type.as_str(), "mvfg" | "ditto" | "xess") {
                set("LEILA_FRAME_GENERATOR", p.fg_type.clone());
            }
        }
        None => set("LEILA_FRAME_GENERATION", "0".into()),
    }
    if let Some(fps) = p.fps {
        let fps = if fps == 0 { 1000 } else { fps.clamp(1, 1000) };
        set("LEILA_FRAME_RATE", fps.to_string());
    }
    if switch("LEILA_FULLSCREEN").as_deref() == Some("1") && switch("LEILA_DISPLAY_MODE").is_none() {
        set("LEILA_DISPLAY_MODE", "borderless".into());
    }
    if switch("LEILA_ALLOW_NO_RT").is_none() {
        set("LEILA_ALLOW_NO_RT", "1".into());
    }
    if switch("LEILA_ALLOW_NO_MESH").is_none() {
        set("LEILA_ALLOW_NO_MESH", "1".into());
    }
    if switch("LEILA_DLSS_PATH").is_none() {
        if let Some(dir) = switch("LEILA_STREAMLINE_DIR") {
            set("LEILA_DLSS_PATH", dir);
        }
    }
    if switch("LEILA_FSR_PATH").is_none() {
        if let Some(dir) = switch("LEILA_FIDELITYFX_DIR") {
            set("LEILA_FSR_PATH", dir);
        }
    }
    if switch("LEILA_GAME_DIR").is_none() {
        if let Some(dir) = p.exe.parent().filter(|d| !d.as_os_str().is_empty()) {
            set("LEILA_GAME_DIR", dir.to_string_lossy().into_owned());
        }
    }
    for pair in &p.set {
        if let Some((k, v)) = pair.split_once('=') {
            let k = k.trim();
            if !k.is_empty() && !k.contains('\0') && !v.contains('\0') {
                set(k, v.to_owned());
            }
        }
    }
    out
}

fn default_no_rt(existing: Option<&std::ffi::OsStr>) -> bool {
    existing.is_none_or(|v| v.to_string_lossy().is_empty())
}

pub(crate) fn default_allow_no_rt() {
    let existing = std::env::var_os("LEILA_ALLOW_NO_RT");
    if default_no_rt(existing.as_deref()) {
        unsafe { std::env::set_var("LEILA_ALLOW_NO_RT", "1") };
    }
}

pub fn apply(p: &Play) {
    let pairs = environment(p, &|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
    for (k, v) in pairs {
        unsafe { std::env::set_var(k, v) };
    }
}

fn d3d12_dir() -> Result<PathBuf> {
    let program = std::env::current_exe().context("this program's own path")?;
    Ok(program.parent().map(Path::to_path_buf).unwrap_or_default().join("D3D12"))
}

pub fn get_d3d12() -> Result<()> {
    let to = d3d12_dir()?;
    std::fs::create_dir_all(&to).with_context(|| format!("creating {}", to.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let script = std::env::temp_dir().join(format!("leila-get-d3d12-{}-{stamp:x}.ps1", std::process::id()));
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&script)
            .with_context(|| format!("creating {}", script.display()))?;
        file.write_all(FETCH_D3D12.as_bytes()).with_context(|| format!("writing {}", script.display()))?;
    }
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(&to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join("D3D12Core.dll").is_file(),
        "Microsoft's Direct3D 12 runtime did not arrive"
    );
    Ok(())
}

pub fn preload(paths: &[PathBuf]) -> Result<()> {
    default_allow_no_rt();
    let game_dir = paths.first().context("no game folder given")?;
    let cfg = leila_core::Config::load()?;
    let manifest = std::fs::read_to_string(game_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = leila_hle::runtime::Title::from_manifest(&manifest);
    let settings = cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini");
    leila_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?, crate::run::pipelines_dir(&cfg, &settings)?);
    leila_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    let began = std::time::Instant::now();
    let mut said: Option<u64> = None;
    let done = leila_hle::modules::d3d12x::preload_list(&mut |made, of| {
        if said.is_none() {
            println!("{of} pipelines known; {of} to make, 1 processes");
        }
        if said != Some(made) {
            said = Some(made);
            println!("{made} of {of}, {} s", began.elapsed().as_secs());
        }
    });
    match done {
        Some((queued, made)) => println!("pipelines      {made} of {queued} made before the game"),
        None => println!("pipelines      no GPU device here; the game makes them"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(args: &[&str]) -> Play {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            play: Play,
        }
        let mut all = vec!["leila"];
        all.extend_from_slice(args);
        <Cli as clap::Parser>::parse_from(all).play
    }

    fn env(p: &Play) -> std::collections::HashMap<String, String> {
        environment(p, &|_| None).into_iter().collect()
    }

    #[test]
    fn dlss_balanced_with_dlss_frame_generation() {
        let e = env(&play(&["g.exe", "--res", "1440", "--dlss", "balanced", "--fg-type", "dlss", "--framegen", "3", "--fps", "1000"]));
        assert_eq!(e["LEILA_RESOLUTION"], "2560x1440");
        assert_eq!(e["LEILA_UPSCALER"], "dlss");
        assert_eq!(e["LEILA_UPSCALER_SCALE"], "0.58");
        assert_eq!(e["LEILA_FRAME_GENERATION"], "3");
        assert!(!e.contains_key("LEILA_FRAME_GENERATOR"), "the default generator is left unnamed");
        assert_eq!(e["LEILA_FRAME_RATE"], "1000");
        assert!(!e.contains_key("LEILA_GAME_DIR"));
    }

    #[test]
    fn series_s_without_a_resolution_keeps_the_console_default() {
        let e = env(&play(&["g.exe", "--series-s"]));
        assert!(!e.contains_key("LEILA_RESOLUTION"), "{e:?}");
        let e = env(&play(&["g.exe", "--series-s", "--res", "1080"]));
        assert_eq!(e["LEILA_RESOLUTION"], "1920x1080");
    }

    #[test]
    fn frame_generation_five_and_six_times_reach_the_engine() {
        for n in ["5", "6"] {
            let e = env(&play(&["g.exe", "--dlss", "quality", "--fg-type", "dlss", "--framegen", n]));
            assert_eq!(e["LEILA_FRAME_GENERATION"], n);
        }
        let e = env(&play(&["g.exe", "--dlss", "quality", "--fg-type", "dlss", "--framegen", "9"]));
        assert_eq!(e["LEILA_FRAME_GENERATION"], "6");
    }

    #[test]
    fn dlss_ultra_quality_renders_at_077() {
        let e = env(&play(&["g.exe", "--dlss", "ultraquality"]));
        assert_eq!(e["LEILA_UPSCALER"], "dlss");
        assert_eq!(e["LEILA_UPSCALER_SCALE"], "0.77");
    }

    #[test]
    fn fsr_frame_generation_on_dlss_upscaling() {
        let e = env(&play(&["d/g.exe", "--dlss", "performance", "--fg-type", "fsr", "--framegen", "2"]));
        assert_eq!(e["LEILA_UPSCALER"], "dlss");
        assert_eq!(e["LEILA_FRAME_GENERATOR"], "fsr");
        assert_eq!(e["LEILA_GAME_DIR"], "d");
    }

    #[test]
    fn amd_gets_fsr_upscaling() {
        let e = env(&play(&["g.exe", "--dlss", "off", "--fg-type", "fsr4"]));
        assert_eq!(e["LEILA_UPSCALER"], "fsr");
        assert_eq!(e["LEILA_FRAME_GENERATION"], "0");
    }

    #[test]
    fn launcher_switches_become_settings() {
        let e = env(&play(&[
            "g.exe",
            "--set",
            "LEILA_FULLSCREEN=1",
            "--set",
            "LEILA_MNK=1",
            "--set",
            "LEILA_STREAMLINE_DIR=C:\\sl",
            "--set",
            "LEILA_FIDELITYFX_DIR=C:\\amd",
        ]));
        assert_eq!(e["LEILA_DISPLAY_MODE"], "borderless");
        assert!(!e.contains_key("LEILA_CONTROLS"), "the F1 menu's Input mode decides");
        assert_eq!(e["LEILA_ALLOW_NO_RT"], "1");
        assert_eq!(e["LEILA_ALLOW_NO_MESH"], "1");
        assert_eq!(e["LEILA_DLSS_PATH"], "C:\\sl");
        assert_eq!(e["LEILA_FSR_PATH"], "C:\\amd");
    }

    #[test]
    fn set_pairs_win_and_empty_names_are_left_out() {
        let e = env(&play(&["g.exe", "--dlss", "quality", "--set", "LEILA_UPSCALER=off", "--set", "=x", "--set", " =y"]));
        assert_eq!(e["LEILA_UPSCALER"], "off");
        assert!(!e.contains_key(""));
    }

    #[test]
    fn resolution_auto_reaches_the_engine_as_the_auto_value() {
        let e = env(&play(&["g.exe", "--res", "auto"]));
        assert_eq!(e["LEILA_RESOLUTION"], "auto");
    }

    #[test]
    fn fps_zero_is_uncapped_and_fg_type_off_is_off() {
        let e = env(&play(&["g.exe", "--fps", "0", "--fg-type", "off", "--framegen", "3"]));
        assert_eq!(e["LEILA_FRAME_RATE"], "1000");
        assert_eq!(e["LEILA_FRAME_GENERATION"], "0");
    }

    #[test]
    fn an_unset_resolution_is_the_console_default_and_not_an_explicit_choice() {
        let default = play(&["g.exe"]);
        assert!(!env(&default).contains_key("LEILA_RESOLUTION"));
        assert!(!default.explicit_resolution());
        assert_eq!(env(&play(&["g.exe", "--res", "4k"]))["LEILA_RESOLUTION"], "3840x2160");
        assert!(play(&["g.exe", "--res", "1080"]).explicit_resolution());
        assert!(play(&["g.exe", "--res", "4k"]).explicit_resolution());
        assert!(play(&["g.exe", "--set", "LEILA_RESOLUTION=1920x1080"]).explicit_resolution());
        assert!(!play(&["g.exe", "--set", "LEILA_RESOLUTION=junk"]).explicit_resolution());
        assert!(!play(&["g.exe", "--set", "LEILA_SHADER_OPT=255"]).explicit_resolution());
    }

    #[test]
    fn dlss_frame_generation_leaves_the_generator_unnamed_and_explicit_pins_win() {
        let e = env(&play(&["g.exe", "--dlss", "performance", "--fg-type", "dlss", "--framegen", "2"]));
        assert_eq!(e["LEILA_FRAME_GENERATION"], "2");
        assert!(!e.contains_key("LEILA_FRAME_GENERATOR"), "DLSS is the default, FSR takes over where DLSS cannot");
        let pinned = env(&play(&[
            "g.exe",
            "--dlss",
            "performance",
            "--fg-type",
            "dlss",
            "--framegen",
            "2",
            "--set",
            "LEILA_FRAME_GENERATOR=dlss",
        ]));
        assert_eq!(pinned["LEILA_FRAME_GENERATOR"], "dlss", "an explicit choice is kept");
        let mvfg = env(&play(&["g.exe", "--fg-type", "mvfg", "--framegen", "2"]));
        assert_eq!(mvfg["LEILA_FRAME_GENERATOR"], "mvfg");
        let xess = env(&play(&["g.exe", "--fg-type", "xess", "--framegen", "2"]));
        assert_eq!(xess["LEILA_FRAME_GENERATOR"], "xess");
    }

    #[test]
    fn a_launch_without_the_no_rt_switch_sets_it_unless_it_was_given() {
        assert!(super::default_no_rt(None));
        assert!(super::default_no_rt(Some(std::ffi::OsStr::new(""))));
        for given in [" ", "0", "1", "off", "on"] {
            assert!(!super::default_no_rt(Some(std::ffi::OsStr::new(given))), "{given:?}");
        }
    }
}
