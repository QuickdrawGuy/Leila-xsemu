use crate::config::{Config, GAME_EXE};
use crate::launch::{emit_progress, streamline_dir};
use crate::{download, engine, system};
use serde::Serialize;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use tauri::AppHandle;
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub required: bool,
    pub detail: String,
    pub fix: Option<String>,
}

fn check(id: &str, name: &str, ok: bool, required: bool, detail: impl Into<String>, fix: Option<&str>) -> Check {
    Check { id: id.into(), name: name.into(), ok, required, detail: detail.into(), fix: fix.filter(|_| !ok).map(String::from) }
}

fn vc_runtime() -> Option<String> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for path in [
        r"SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\X64",
        r"SOFTWARE\WOW6432Node\Microsoft\VisualStudio\14.0\VC\Runtimes\X64",
    ] {
        if let Ok(key) = hklm.open_subkey(path) {
            let installed: u32 = key.get_value("Installed").unwrap_or(0);
            if installed == 1 {
                return Some(key.get_value::<String, _>("Version").unwrap_or_else(|_| "installed".into()));
            }
        }
    }
    None
}

fn page_file() -> (bool, String) {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
    let Ok(key) = key else { return (true, "Could not read the page file setting".into()) };
    let files: Vec<String> = key.get_value("PagingFiles").unwrap_or_default();
    if files.is_empty() || files.iter().all(|f| f.trim().is_empty()) {
        return (false, "No page file. Set one of 24 GB or more.".into());
    }
    let mut max_mb = 0u64;
    let mut managed = false;
    for f in &files {
        let parts: Vec<&str> = f.split_whitespace().collect();
        if parts.len() >= 3 {
            let max: u64 = parts[2].parse().unwrap_or(0);
            if max == 0 {
                managed = true;
            }
            max_mb += max;
        } else {
            managed = true;
        }
    }
    if managed {
        (true, "Managed by Windows".into())
    } else if max_mb >= 16384 {
        (true, format!("Up to {} GB", max_mb / 1024))
    } else {
        (false, format!("Up to {} GB. 24 GB or more is recommended.", max_mb / 1024))
    }
}

fn free_space_gb(path: &Path) -> Option<u64> {
    free_space_mb(path).map(|mb| mb / 1024)
}

pub fn free_space_mb(path: &Path) -> Option<u64> {
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            windows::core::PCWSTR(wide.as_ptr()),
            Some(&mut free),
            None,
            None,
        )
        .ok()?;
    }
    Some(free / (1024 * 1024))
}

pub fn checks() -> Vec<Check> {
    let cfg = Config::load();
    let specs = system::specs();
    let mut out = Vec::new();

    let game = cfg.game_dir.as_ref().is_some_and(|d| d.join(GAME_EXE).is_file());
    out.push(check(
        "build",
        "Game build",
        game,
        true,
        if game { cfg.game_dir.as_ref().unwrap().display().to_string() } else { "Add the folder that has the game files and the exe".into() },
        None,
    ));

    let windows_ok = specs.os_build >= 19041;
    out.push(check("windows", "Windows 10 2004 or newer", windows_ok, true, specs.os.clone(), None));

    let gpu_ok = specs.gpu.as_ref().is_some_and(|g| g.vram_mb >= 3500);
    out.push(check(
        "gpu",
        "DirectX 12 graphics card",
        gpu_ok,
        true,
        specs.gpu.as_ref().map(|g| format!("{} ({} GB)", g.name, (g.vram_mb + 512) / 1024)).unwrap_or_else(|| "No graphics card found".into()),
        Some("driver"),
    ));

    let vc = vc_runtime();
    out.push(check(
        "vcredist",
        "Microsoft Visual C++ Runtime",
        vc.is_some(),
        true,
        vc.unwrap_or_else(|| "Not installed".into()),
        Some("vcredist"),
    ));

    let ram_gb = (specs.ram_mb + 512) / 1024;
    out.push(check("ram", "16 GB of RAM", specs.ram_mb >= 15000, true, format!("{ram_gb} GB"), None));

    let (page_ok, page_detail) = page_file();
    out.push(check("pagefile", "Page file", page_ok, false, page_detail, Some("pagefile")));

    let free = free_space_gb(&cfg.install_dir);
    out.push(check(
        "space",
        "20 GB free for shaders and data",
        free.is_none_or(|f| f >= 20),
        false,
        free.map(|f| format!("{f} GB free on {}", cfg.install_dir.display())).unwrap_or_else(|| "Unknown".into()),
        None,
    ));

    let nvidia = specs.gpu.as_ref().is_some_and(|g| g.vendor == "NVIDIA" && g.name.to_uppercase().contains("RTX"));
    if nvidia {
        let ready = download::streamline_ready(&streamline_dir(&cfg));
        out.push(check(
            "dlss",
            "NVIDIA DLSS files",
            ready,
            false,
            if ready { "Downloaded" } else { "About 120 MB from NVIDIA" },
            Some("dlss"),
        ));
    }

    let engine_ok = engine::ready(&cfg.install_dir);
    out.push(check(
        "engine",
        "Leila engine",
        engine_ok,
        true,
        if engine_ok { "Unpacked" } else if engine::bundled() { "Unpacked on the next launch" } else { "Missing from this build" },
        Some("engine"),
    ));
    out
}

pub fn fix(app: &AppHandle, id: &str) -> Result<(), String> {
    let cfg = Config::load();
    match id {
        "vcredist" => {
            let to = std::env::temp_dir().join("leila-vc_redist.x64.exe");
            let mut report = |got: u64, total: u64| {
                emit_progress(app, "fix", "Downloading Visual C++ Runtime", format!("{:.1} MB", got as f64 / 1_048_576.0), got, total);
            };
            download::file(download::VC_REDIST, &to, &mut report)?;
            emit_progress(app, "fix", "Installing Visual C++ Runtime", String::new(), 0, 0);
            let status = std::process::Command::new(&to).args(["/install", "/passive", "/norestart"]).status().map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&to);
            if status.success() || status.code() == Some(3010) || status.code() == Some(1638) {
                Ok(())
            } else {
                Err(format!("The installer ended with code {}", status.code().unwrap_or(-1)))
            }
        }
        "dlss" => {
            let mut report = |got: u64, total: u64| {
                emit_progress(app, "fix", "Downloading NVIDIA DLSS files", format!("{:.1} MB", got as f64 / 1_048_576.0), got, total);
            };
            download::streamline(&streamline_dir(&cfg), &mut report)
        }
        "engine" => {
            emit_progress(app, "fix", "Unpacking the engine", String::new(), 0, 0);
            engine::unpack(&cfg.install_dir).map(|_| ())
        }
        "pagefile" => std::process::Command::new("SystemPropertiesPerformance.exe").spawn().map(|_| ()).map_err(|e| e.to_string()),
        "driver" => {
            let specs = system::specs();
            let url = match specs.gpu.map(|g| g.vendor).as_deref() {
                Some("NVIDIA") => "https://www.nvidia.com/en-us/drivers/",
                Some("AMD") => "https://www.amd.com/en/support/download/drivers.html",
                Some("Intel") => "https://www.intel.com/content/www/us/en/download-center/home.html",
                _ => "https://www.nvidia.com/en-us/drivers/",
            };
            tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
        }
        _ => Err("Nothing to fix".into()),
    }
}
