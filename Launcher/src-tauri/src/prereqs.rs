use crate::config::Config;
use crate::launch::{emit_progress, streamline_dir, wants_xess_frames};
use crate::{download, engine, shell, system};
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

fn newer_than_14_40(version: &str) -> bool {
    let mut parts = version.trim_start_matches(['v', 'V']).split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (14, 40)
}

pub fn runs_xess_frames() -> bool {
    cfg!(test) || vc_runtime().is_some_and(|v| newer_than_14_40(&v))
}

const PAGE_FILE_MB: u64 = 24 * 1024;
const TOTAL_MB: u64 = 31 * 1024;
const FREE_MB: u64 = 23 * 1024;
const FREE_MANAGED_MB: u64 = 8 * 1024;

const PAGE_FILE_STEPS: &str = "Set it to 24 GB (24576 MB) or more: press Open settings, then Advanced, then Change. Restart Windows after.";

fn enough_free(managed: bool, free_mb: u64) -> bool {
    free_mb >= if managed { FREE_MANAGED_MB } else { FREE_MB }
}

fn free_memory(managed: bool, free_mb: u64) -> Check {
    let ok = enough_free(managed, free_mb);
    let need = match (ok, managed) {
        (true, _) => "",
        (false, true) => " Close other programs before you play.",
        (false, false) => " The game needs about 23 GB. Close other programs, or set the page file to 24 GB or more.",
    };
    check("commit", "Free memory", ok, false, format!("{} GB free right now, including the page file.{need}", free_mb / 1024), None)
}

fn page_file(file: Option<system::PageFile>, drive: &str, room_mb: Option<u64>) -> (bool, String) {
    let Some(file) = file else { return (false, "Could not read the page file setting".into()) };
    if !file.configured {
        return (false, format!("Windows has no page file. {PAGE_FILE_STEPS}"));
    }
    if file.managed {
        let short = file.commit_limit_mb.zip(room_mb).map_or(0, |(now, room)| TOTAL_MB.saturating_sub(now + room));
        return if short == 0 {
            (true, "Managed by Windows".into())
        } else {
            (false, format!("Windows makes it bigger when needed, but drive {drive} is too full for that. Free about {} GB more there.", short.div_ceil(1024)))
        };
    }
    let gb = file.max_mb / 1024;
    if file.max_mb < PAGE_FILE_MB {
        (false, format!("Up to {gb} GB now. {PAGE_FILE_STEPS}"))
    } else {
        (true, format!("Up to {gb} GB"))
    }
}

pub fn pagefile() -> Check {
    let drive = system::page_file_drive();
    let (ok, detail) = page_file(system::page_file(), &drive, free_space_mb(Path::new(&format!("{drive}\\"))));
    check("pagefile", "Page file", ok, false, detail, Some("pagefile"))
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

fn storage(id: &str, name: &str, path: &Path) -> Check {
    let (ok, detail) = match system::storage_of(path) {
        system::Storage::Nvme => (true, "Fast SSD."),
        system::Storage::Sata => (true, "SSD."),
        system::Storage::Hdd => (false, "Hard disk. The game may pause while the city loads. Move it to an SSD if you can."),
        system::Storage::Unknown => (true, "Leila could not tell what kind of drive this is. An SSD works best."),
    };
    check(id, name, ok, false, format!("{} · {detail}", path.display()), None)
}

fn memory(ram_mb: u64) -> Check {
    let ok = ram_mb >= 15000;
    let gb = (ram_mb + 512) / 1024;
    let detail = if ok { format!("{gb} GB") } else { format!("{gb} GB. With less than 16 GB the game may stutter or close.") };
    check("ram", "16 GB of memory", ok, false, detail, None)
}

const PAD_PROGRAMS: [(&str, &str); 6] = [
    ("ds4windows.exe", "DS4Windows"),
    ("dsx.exe", "DSX"),
    ("rewasd.exe", "reWASD"),
    ("x360ce.exe", "x360ce"),
    ("joytokey.exe", "JoyToKey"),
    ("antimicrox.exe", "AntiMicroX"),
];
const OVERLAYS: [(&str, &str); 2] = [("rtss.exe", "RivaTuner Statistics Server"), ("msiafterburner.exe", "MSI Afterburner")];

fn running(list: &[(&str, &'static str)], programs: &[String]) -> Vec<&'static str> {
    list.iter().filter(|(file, _)| programs.iter().any(|p| p.eq_ignore_ascii_case(file))).map(|(_, name)| *name).collect()
}

fn pad_programs(programs: &[String], connected: impl FnOnce() -> bool) -> Option<Check> {
    let found = running(&PAD_PROGRAMS, programs);
    let first = *found.first()?;
    connected().then(|| {
        check("pad-programs", "Controller program", false, false, format!("{first} is running. If buttons act twice, close it. Leila supports your controller by itself."), None)
    })
}

fn overlay(programs: &[String], frame_gen: bool, crashed: impl FnOnce() -> bool) -> Option<Check> {
    if !frame_gen {
        return None;
    }
    let first = *running(&OVERLAYS, programs).first()?;
    crashed().then(|| {
        check("overlay", "Overlay program", false, false, format!("{first} is running, and the game stopped last time while frame generation was on. Close it and try again."), None)
    })
}

fn programs() -> Vec<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            out.push(String::from_utf16_lossy(&entry.szExeFile[..len]));
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Device {
    handle: *mut std::ffi::c_void,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DeviceInfo {
    size: u32,
    kind: u32,
    vendor: u32,
    product: u32,
    version: u32,
    page: u16,
    usage: u16,
    rest: [u32; 2],
}

#[link(name = "user32")]
extern "system" {
    fn GetRawInputDeviceList(list: *mut Device, count: *mut u32, size: u32) -> u32;
    fn GetRawInputDeviceInfoW(device: *mut std::ffi::c_void, what: u32, data: *mut std::ffi::c_void, size: *mut u32) -> u32;
}

fn is_controller(kind: u32, page: u16, usage: u16) -> bool {
    const HID: u32 = 2;
    kind == HID && page == 1 && [4, 5].contains(&usage)
}

fn controller_connected() -> bool {
    const INFO: u32 = 0x2000_000B;
    let each = std::mem::size_of::<Device>() as u32;
    let mut count = 0;
    let mut list = vec![Device { handle: std::ptr::null_mut(), kind: 0 }; 256];
    if unsafe { GetRawInputDeviceList(std::ptr::null_mut(), &mut count, each) } != 0 || count == 0 {
        return false;
    }
    count = count.min(list.len() as u32);
    let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut count, each) };
    if got == u32::MAX {
        return false;
    }
    list[..got as usize].iter().any(|device| {
        let mut size = std::mem::size_of::<DeviceInfo>() as u32;
        let mut info = DeviceInfo { size, kind: 0, vendor: 0, product: 0, version: 0, page: 0, usage: 0, rest: [0; 2] };
        let read = unsafe { GetRawInputDeviceInfoW(device.handle, INFO, (&raw mut info).cast(), &mut size) };
        read != u32::MAX && read > 0 && is_controller(info.kind, info.page, info.usage)
    })
}

fn has_room(o: &crate::config::Options, mb: u64, shared: bool) -> bool {
    let need = crate::presets::needed_gb(o);
    if need == 0 { mb >= 3500 } else { !shared && (mb + 512) / 1024 >= u64::from(need) }
}

fn video_memory(o: &crate::config::Options, specs: &system::Specs, gpu: &system::Gpu) -> Check {
    let shared = crate::hardware::facts_of(specs).shared_memory;
    let mb = if shared { gpu.shared_mb.max(gpu.vram_mb) } else { gpu.vram_mb };
    let enough = has_room(o, mb, shared);
    let advice = if enough { "Enough for your settings." } else { "That is little for your settings. Pick the recommended preset." };
    let kind = if shared { "shared with the PC" } else { "on the card" };
    check("vram", "Video memory", enough, false, format!("{} GB {kind}. {advice}", (mb + 512) / 1024), None)
}

pub fn checks() -> Vec<Check> {
    let cfg = Config::load();
    let specs = system::specs();
    let mut out = Vec::new();

    let (game, detail) = match cfg.game_dir.as_ref().map(|d| (d, crate::folders::game(d))) {
        Some((dir, crate::folders::Game::Good)) => (true, dir.display().to_string()),
        None | Some((_, crate::folders::Game::Other)) => (false, "Add the folder that holds the game's files".into()),
        Some((_, bad)) => (false, bad.text().unwrap_or_default()),
    };
    out.push(check("build", "Game folder", game, true, detail, None));

    let handheld = crate::hardware::handheld(&specs);
    let windows_ok = specs.os_build >= 19041;
    out.push(check("windows", "Windows 10 2004 or newer", windows_ok, true, specs.os.clone(), None));
    let gpu_ok = specs.gpu.as_ref().is_some_and(|g| system::gpu_memory_mb(&specs, g) >= 3500);
    out.push(check(
        "gpu",
        "DirectX 12 graphics card",
        gpu_ok,
        true,
        specs.gpu.as_ref().map(|g| if handheld {
            format!("{} ({} GB shared with the PC)", g.name, (g.shared_mb.max(g.vram_mb) + 512) / 1024)
        } else {
            format!("{} ({} GB)", g.name, (g.vram_mb + 512) / 1024)
        }).unwrap_or_else(|| "No graphics card found".into()),
        Some("driver"),
    ));

    if let Some(driver) = specs.gpu.as_ref().and_then(system::driver) {
        out.push(check("driver-number", "Graphics driver", true, false, driver.text(), None));
    }
    out.push(check("avx2", "Processor", specs.avx2, true,
        if specs.avx2 { "Supported" } else { "This processor is too old to start the game." }, None));
    if let Some(gpu) = &specs.gpu {
        if gpu.rdna1() {
            out.push(check(
                "rdna1",
                "Radeon RX 5000 card",
                false,
                false,
                "These cards are missing something the game needs, so it will probably not start.",
                None,
            ));
        }
        out.push(video_memory(&cfg.options, &specs, gpu));
    }
    if let Some(path) = cfg.game_dir.as_ref() {
        out.push(storage("game-ssd", "Game storage", path));
    }
    out.push(storage("cache-ssd", "Leila's folder", &cfg.install_dir));

    if cfg.options.fixes.get("LEILA_ALIAS_SHARE") == Some(&true) {
        out.push(check("alias-vram", "Water-edge fix", false, false,
            "This fix uses about 1.4 GB more video memory. Turn it off under Fixes if the game stutters.", None));
    }

    let vc = vc_runtime();
    let old = wants_xess_frames(&cfg, &specs) && vc.as_deref().is_some_and(|v| !newer_than_14_40(v));
    out.push(check(
        "vcredist",
        "Microsoft Visual C++ Runtime",
        vc.is_some() && !old,
        !old,
        if old {
            "XeSS frame generation needs a newer version. FSR is used until you install it.".into()
        } else {
            vc.unwrap_or_else(|| "Not installed".into())
        },
        Some("vcredist"),
    ));

    let ram_mb = system::installed_ram_mb(&specs);
    let ram_gb = (ram_mb + 512) / 1024;
    out.push(memory(ram_mb));

    if ram_gb >= 16 && ram_gb < 32 {
        out.push(check("ram-advice", "Recommended memory", false, false,
            "32 GB is best. Close other programs before you play.", None));
    }
    if let Some(mb) = system::available_commit_mb() {
        out.push(free_memory(system::page_file().is_some_and(|f| f.managed), mb));
    }
    out.push(pagefile());
    let programs = programs();
    out.extend(pad_programs(&programs, controller_connected));
    out.extend(overlay(&programs, cfg.options.frame_gen != "off", || crate::last_run::stopped_last_time(&cfg.logs_dir())));

    let free = free_space_gb(&cfg.install_dir);
    out.push(check(
        "space",
        "20 GB of free space",
        free.is_some_and(|f| f >= 20),
        false,
        free.map(|f| format!("{f} GB free on {}", cfg.install_dir.display())).unwrap_or_else(|| "Unknown".into()),
        None,
    ));

    let nvidia = specs.gpu.as_ref().is_some_and(|g| g.vendor == "NVIDIA" && g.name.to_uppercase().contains("RTX"));
    if nvidia {
        let dir = streamline_dir(&cfg);
        let main = download::streamline_ready(&dir);
        let ready = main && download::ray_reconstruction_ready(&dir);
        out.push(check(
            "dlss",
            "NVIDIA DLSS files",
            ready,
            false,
            if ready { "Downloaded" } else if main { "One file for Ray Reconstruction is missing" } else { "About 120 MB from NVIDIA" },
            Some("dlss"),
        ));
    }

    let engine_ok = engine::ready(&cfg.install_dir);
    out.push(check(
        "engine",
        "Leila's files",
        engine::bundled(),
        true,
        if !engine::bundled() { "Missing. Download Leila again." } else if engine_ok { "Ready" } else { "Set up when you first play" },
        None,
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
                true
            };
            download::file(download::VC_REDIST, &to, &mut report)?;
            emit_progress(app, "fix", "Installing Visual C++ Runtime", String::new(), 0, 0);
            let status = std::process::Command::new(&to).args(["/install", "/passive", "/norestart"]).status().map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&to);
            if status.success() || status.code() == Some(3010) || status.code() == Some(1638) {
                Ok(())
            } else {
                crate::journal::note(&cfg.logs_dir(), &format!("runtime installer ended with {status}"));
                Err("The runtime could not be installed. Restart Windows, then try again.".into())
            }
        }
        "dlss" => {
            let mut report = |got: u64, total: u64| {
                emit_progress(app, "fix", "Downloading NVIDIA DLSS files", format!("{:.1} MB", got as f64 / 1_048_576.0), got, total);
                true
            };
            let dir = streamline_dir(&cfg);
            if download::streamline_ready(&dir) && !download::ray_reconstruction_ready(&dir) {
                return download::ray_reconstruction(&dir, &mut report);
            }
            download::streamline(&dir, &mut report)
        }
        "engine" => {
            emit_progress(app, "fix", "Setting up Leila's files", String::new(), 0, 0);
            engine::unpack(&cfg.install_dir).map(|_| ())
        }
        "pagefile" => shell::open(&shell::system32("SystemPropertiesPerformance.exe")),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_come_only_when_they_fit() {
        let open = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let pads = open(&["explorer.exe", "DS4Windows.exe"]);
        assert!(pad_programs(&pads, || false).is_none(), "no controller, no hint");
        let hint = pad_programs(&pads, || true).unwrap();
        assert!(!hint.required && hint.detail.starts_with("DS4Windows is running."));
        assert!(pad_programs(&open(&["explorer.exe", "ds4windows"]), || panic!("not asked")).is_none());
        let shown = open(&["RTSS.exe"]);
        assert!(overlay(&shown, false, || true).is_none() && overlay(&shown, true, || false).is_none());
        assert!(overlay(&shown, true, || true).unwrap().detail.starts_with("RivaTuner Statistics Server is running,"));
        assert!(overlay(&pads, true, || true).is_none());
        assert!(is_controller(2, 1, 5) && is_controller(2, 1, 4) && !is_controller(2, 1, 6) && !is_controller(1, 1, 5) && !is_controller(2, 12, 5));
        assert_eq!(std::mem::size_of::<DeviceInfo>(), 32);
        assert!(!programs().is_empty());
        controller_connected();
    }

    #[test]
    fn the_video_memory_check_agrees_with_the_preset_warnings() {
        use crate::presets::{apply, find, too_small, Facts, Saved, PRESETS};
        for mb in [4_096, 6_144, 7_900, 8_192, 10_240, 12_288, 16_376] {
            let facts = Facts { video_memory_gb: Some(((mb + 512) / 1024) as u32), ..Default::default() };
            for p in &PRESETS {
                let mut o = crate::config::Options::default();
                apply(find(p.id).unwrap(), &mut o, &mut Saved::default());
                assert_eq!(has_room(&o, mb, false), too_small(p, &facts).is_none(), "{} {mb}", p.id);
            }
        }
        let mut own = crate::config::Options::default();
        apply(find("quality").unwrap(), &mut own, &mut Saved::default());
        own.graphics.gamma = 12;
        own.sharpening = 0.7;
        assert_eq!(crate::presets::current(&own), crate::presets::CUSTOM);
        assert!(has_room(&own, 8_192, false) && !has_room(&own, 6_144, false));
        assert!(!has_room(&own, 16_384, true));
        own.console = "series-x".into();
        assert!(has_room(&own, 10_240, false) && !has_room(&own, 8_192, false));
        own.console = "series-s".into();
        own.texture_detail = 2;
        assert!(has_room(&own, 4_096, false) && has_room(&own, 4_096, true));
    }

    #[test]
    fn shared_memory_is_judged_like_the_preset_warnings() {
        use crate::presets::{apply, find, too_small, Saved, PRESETS};
        for (cpu, name, vram_mb, shared_mb) in [
            ("AMD Ryzen Z1 Extreme", "AMD Radeon Graphics", 4_096, 6_144),
            ("AMD Ryzen Z2 Extreme", "AMD Radeon 890M Graphics", 8_192, 12_288),
            ("AMD Custom APU 0405", "AMD Custom GPU 0405", 1_024, 7_680),
            ("AMD Ryzen 7 7840U", "AMD Radeon 780M Graphics", 512, 16_384),
            ("AMD Ryzen 7 8700G", "AMD Radeon 780M Graphics", 16_384, 8_192),
        ] {
            let specs = system::Specs { cpu: cpu.into(), cores: 8, threads: 16, avx2: true, avx512: false, avx2_half: false,
                ram_mb: 16_384, os: String::new(), os_build: 26100,
                gpu: Some(system::Gpu { name: name.into(), vendor: "AMD".into(), vram_mb, device_id: 0, shared_mb, integrated: false }),
                hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default() };
            let facts = crate::hardware::facts_of(&specs);
            assert!(facts.shared_memory, "{cpu}");
            for p in &PRESETS {
                let mut o = crate::config::Options::default();
                apply(find(p.id).unwrap(), &mut o, &mut Saved::default());
                let c = video_memory(&o, &specs, specs.gpu.as_ref().unwrap());
                assert_eq!(c.ok, too_small(p, &facts).is_none(), "{cpu} {}", p.id);
                assert!(!c.required && c.detail.contains("shared with the PC"), "{}", c.detail);
            }
        }
    }

    #[test]
    fn little_memory_warns_and_never_blocks() {
        for mb in [7900, 12_100, 14_000] {
            let c = memory(mb);
            assert!(!c.ok && !c.required && c.detail.contains("may stutter or close"), "{mb}");
        }
        assert!(memory(15_900).ok);
    }

    #[test]
    fn the_page_file_must_leave_room_for_the_game() {
        let managed = |limit: u64| Some(system::PageFile { configured: true, managed: true, max_mb: 0, commit_limit_mb: Some(limit * 1024) });
        let fixed = |max: u64| Some(system::PageFile { configured: true, managed: false, max_mb: max * 1024, commit_limit_mb: Some(20 * 1024) });
        let ok = |file| page_file(file, "C:", Some(500 * 1024)).0;
        assert!(ok(managed(18)) && ok(managed(37)), "Windows makes it bigger when needed");
        let full = |limit, room: u64| page_file(managed(limit), "D:", Some(room * 1024));
        assert!(!full(18, 5).0 && full(18, 13).0 && full(32, 0).0);
        assert!(full(18, 5).1.contains("drive D:") && full(18, 5).1.contains("8 GB more"));
        assert!(page_file(managed(18), "C:", None).0, "no warning about a drive that cannot be read");
        assert!(!ok(fixed(16)) && ok(fixed(24)) && ok(fixed(32)));
        assert!(!ok(Some(system::PageFile::default())) && !ok(None));
        for file in [fixed(16), Some(system::PageFile::default())] {
            assert!(page_file(file, "C:", None).1.contains(PAGE_FILE_STEPS));
        }
    }

    #[test]
    fn free_memory_depends_on_who_sets_the_page_file() {
        assert!(enough_free(true, 20 * 1024) && enough_free(true, 8 * 1024));
        assert!(!enough_free(false, 20 * 1024) && enough_free(false, 23 * 1024));
        assert!(!enough_free(true, 6 * 1024));
        let c = free_memory(true, 6 * 1024);
        assert!(!c.ok && !c.required && !c.detail.contains("page file to"));
        assert!(free_memory(false, 20 * 1024).detail.contains("24 GB or more"));
    }
}
