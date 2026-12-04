use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use serde::Serialize;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Gpu {
    pub name: String,
    pub vram_mb: u64,
    pub vendor: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Specs {
    pub cpu: String,
    pub threads: usize,
    pub ram_mb: u64,
    pub gpu: Option<Gpu>,
    pub os: String,
    pub os_build: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Measured {
    pub median: f32,
    pub low: f32,
    pub high: f32,
    pub samples: usize,
    pub when: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub pc: String,
    pub fps: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Estimate {
    pub score: u32,
    pub label: String,
    pub fps: String,
    pub basis: String,
    pub measured: Option<Measured>,
    pub references: Vec<Reference>,
    pub preset: String,
    pub console: String,
    pub dlss: String,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub specs: Specs,
    pub estimate: Estimate,
}

fn cpu_name() -> String {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0")
        .and_then(|k| k.get_value::<String, _>("ProcessorNameString"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "Unknown CPU".into())
}

fn os_info() -> (String, u32) {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let Ok(key) = key else { return ("Windows".into(), 0) };
    let build: u32 = key.get_value::<String, _>("CurrentBuild").ok().and_then(|b| b.parse().ok()).unwrap_or(0);
    let version: String = key.get_value("DisplayVersion").unwrap_or_default();
    let name = if build >= 22000 { "Windows 11" } else { "Windows 10" };
    (format!("{name} {version} (build {build})").replace("  ", " "), build)
}

fn ram_mb() -> u64 {
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status) }.map(|_| status.ullTotalPhys / (1024 * 1024)).unwrap_or(0)
}

fn gpu() -> Option<Gpu> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut best: Option<Gpu> = None;
    for i in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]).trim().to_string();
        let vendor = match desc.VendorId {
            0x10de => "NVIDIA",
            0x1002 => "AMD",
            0x8086 => "Intel",
            _ => "Other",
        }
        .to_string();
        let gpu = Gpu { name, vram_mb: desc.DedicatedVideoMemory as u64 / (1024 * 1024), vendor };
        if best.as_ref().is_none_or(|b| gpu.vram_mb > b.vram_mb) {
            best = Some(gpu);
        }
    }
    best
}

pub fn specs() -> Specs {
    let (os, os_build) = os_info();
    Specs {
        cpu: cpu_name(),
        threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
        ram_mb: ram_mb(),
        gpu: gpu(),
        os,
        os_build,
    }
}

fn number_after(name: &str, prefix: &str) -> Option<u32> {
    let at = name.find(prefix)? + prefix.len();
    let digits: String = name[at..].trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

const REFERENCES: &[(&str, &str)] = &[
    ("Ryzen 7 9800X3D, RTX 5070 12 GB, 64 GB RAM", "26-30 fps"),
    ("Ryzen 7 7800X3D, RTX 4070 SUPER 12 GB, 32 GB RAM", "27-30 fps"),
    ("Core i5-14400F, RTX 2060 SUPER 8 GB, 16 GB RAM", "about 10 fps, dips to 3"),
];

fn frame_line(line: &str) -> Option<(f32, u32)> {
    let at = line.find("leila_gpu::host").or_else(|| line.find("victory_gpu::host"))?;
    let rest = &line[at..];
    let fps_end = rest.find(" fps, ")?;
    let fps: f32 = rest[..fps_end].rsplit(|c: char| c.is_whitespace() || c == 'm').next()?.parse().ok()?;
    let after = &rest[fps_end..];
    let paren = after.find("), ")?;
    let draws: u32 = after[paren + 3..].chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()?;
    Some((fps, draws))
}

fn measure_file(path: &Path) -> Option<Measured> {
    let file = std::fs::File::open(path).ok()?;
    let mut fps: Vec<f32> = BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|l| frame_line(&String::from_utf8_lossy(&l)))
        .filter(|&(_, draws)| draws >= 1000)
        .map(|(f, _)| f)
        .collect();
    if fps.len() < 20 {
        return None;
    }
    fps.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f32| fps[((fps.len() - 1) as f32 * q).round() as usize];
    let when = std::fs::metadata(path).and_then(|m| m.modified()).ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Measured { median: at(0.5), low: at(0.1), high: at(0.9), samples: fps.len(), when })
}

pub fn measured(dirs: &[PathBuf]) -> Option<Measured> {
    let mut logs: Vec<(SystemTime, PathBuf)> = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    logs.iter().take(12).find_map(|(_, p)| measure_file(p))
}

pub fn rtx_series(gpu: &Gpu) -> Option<u32> {
    if gpu.vendor != "NVIDIA" {
        return None;
    }
    number_after(&gpu.name.to_uppercase(), "RTX").map(|n| n / 1000)
}

pub fn estimate(specs: &Specs, measured: Option<Measured>) -> Estimate {
    let mut notes = Vec::new();
    let gpu = specs.gpu.clone().unwrap_or(Gpu { name: "Unknown".into(), vram_mb: 0, vendor: "Other".into() });
    let series = rtx_series(&gpu);
    let x3d = specs.cpu.to_uppercase().contains("X3D");
    let avx2 = std::arch::is_x86_feature_detected!("avx2");
    let ram_ok = specs.ram_mb >= 30_000;

    if !avx2 {
        notes.push("Your CPU has no AVX2. The engine needs it.".into());
    }
    let other_card = series.is_none() && specs.gpu.is_some();
    if other_card {
        notes.push("Not an NVIDIA RTX card: AMD FSR upscaling and FSR frame generation are used instead of DLSS. Not measured on AMD or Intel yet.".into());
    }
    if !ram_ok {
        notes.push(format!(
            "{} GB of RAM. 32 GB is recommended. Use a page file of 24 GB or more.",
            (specs.ram_mb + 512) / 1024
        ));
    }
    if gpu.vram_mb > 0 && gpu.vram_mb < 8000 {
        notes.push("Under 8 GB of video memory. Textures will load slower.".into());
    }
    notes.push("Your CPU limits the frame rate more than graphics settings do.".into());
    notes.push("The game runs at 30 fps at most.".into());
    if series == Some(3) {
        notes.push("DLSS frame generation on RTX 30 uses a community mod (experimental).".into());
    }

    let references = REFERENCES.iter().map(|(pc, fps)| Reference { pc: (*pc).into(), fps: (*fps).into() }).collect();
    let strong = x3d && ram_ok && series.is_some_and(|s| s >= 4) && gpu.vram_mb >= 11_000;
    let weak = !ram_ok || series.is_none_or(|s| s <= 2) || gpu.vram_mb < 8000;
    let (preset, console) = if strong {
        ("medium", "series-x")
    } else if weak {
        ("low", "series-s")
    } else {
        ("medium", "series-s")
    };
    let dlss = match series {
        None => "off",
        Some(_) if weak => "performance",
        Some(_) => "quality",
    };
    let (preset, console) = if other_card { ("low", "series-s") } else { (preset, console) };

    let (score, label, fps, basis) = if let Some(m) = &measured {
        let score = match m.median {
            f if f >= 25.0 => 4,
            f if f >= 18.0 => 3,
            f if f >= 12.0 => 2,
            f if f >= 7.0 => 1,
            _ => 0,
        };
        let label = ["Below playable", "Struggles", "Playable", "Good", "Great"][score as usize];
        (score, label.to_string(), format!("{:.0} fps", m.median), "Measured on this PC".to_string())
    } else if !avx2 || specs.gpu.is_none() {
        (0, "Not supported".into(), "Not expected to run".into(), "Below the requirements".into())
    } else if other_card {
        (1, "Untested".into(), "Unknown".into(), "No AMD or Intel card measured yet".into())
    } else if strong {
        (4, "Great".into(), "26-30 fps".into(), "Estimate from similar PCs".into())
    } else if weak {
        (1, "Struggles".into(), "About 10 fps".into(), "Estimate from similar PCs".into())
    } else {
        (2, "Unmeasured".into(), "10-30 fps".into(), "Rough estimate, no similar PC measured".into())
    };
    Estimate {
        score,
        label,
        fps,
        basis,
        measured,
        references,
        preset: preset.into(),
        console: console.into(),
        dlss: dlss.into(),
        notes,
    }
}

pub fn log_dirs(install_logs: PathBuf) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(install) = install_logs.parent() {
        dirs.push(install.join("home").join("logs"));
    }
    dirs.push(install_logs);
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("victory").join("logs"));
    }
    dirs
}

pub fn report(specs: &Specs, install_logs: PathBuf) -> Report {
    let estimate = estimate(specs, measured(&log_dirs(install_logs)));
    Report { specs: specs.clone(), estimate }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(gpu: &str, vram: u64, threads: usize, ram: u64) -> Specs {
        Specs {
            cpu: "test".into(),
            threads,
            ram_mb: ram,
            gpu: Some(Gpu { name: gpu.into(), vram_mb: vram, vendor: "NVIDIA".into() }),
            os: "Windows 11".into(),
            os_build: 26200,
        }
    }

    #[test]
    fn estimates() {
        let weak = pc("NVIDIA GeForce RTX 2060 SUPER", 8000, 16, 16300);
        assert_eq!(estimate(&weak, None).fps, "About 10 fps");
        let mut strong = pc("NVIDIA GeForce RTX 4070 SUPER", 12000, 16, 32000);
        strong.cpu = "AMD Ryzen 7 7800X3D 8-Core Processor".into();
        assert_eq!(estimate(&strong, None).label, "Great");
        let m = Measured { median: 10.5, low: 3.1, high: 12.4, samples: 111, when: 0 };
        let e = estimate(&weak, Some(m));
        assert_eq!((e.label.as_str(), e.fps.as_str()), ("Struggles", "10 fps"));
        let mut amd = pc("AMD Radeon RX 7800 XT", 16000, 16, 32000);
        amd.gpu.as_mut().unwrap().vendor = "AMD".into();
        let e = estimate(&amd, None);
        assert_eq!((e.label.as_str(), e.dlss.as_str(), e.console.as_str()), ("Untested", "off", "series-s"));
    }

    #[test]
    fn reads_frame_lines() {
        let line = "\u{1b}[2mvictory_gpu::host\u{1b}[0m\u{1b}[2m:\u{1b}[0m 10.5 fps, 95.2 ms/frame (12.5 preparing: copies 8.1 ms 7.9 MB; 0.8 on the GPU), 3479 draws";
        assert_eq!(frame_line(line), Some((10.5, 3479)));
    }
}
