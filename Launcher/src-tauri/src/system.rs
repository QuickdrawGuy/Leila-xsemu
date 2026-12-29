use std::path::Path;
use std::sync::Mutex;
use serde::{Deserialize, Serialize};
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, RelationProcessorCore, MEMORYSTATUSEX,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use winreg::enums::HKEY_LOCAL_MACHINE;
use winreg::RegKey;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Gpu {
    pub name: String,
    pub vram_mb: u64,
    pub vendor: String,
    #[serde(default)]
    pub device_id: u32,
    #[serde(default)]
    pub shared_mb: u64,
    pub integrated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Driver {
    pub number: String,
    pub date: String,
}

impl Driver {
    pub fn text(&self) -> String {
        if self.date.is_empty() { self.number.clone() } else { format!("{} ({})", self.number, self.date) }
    }
}

fn driver_number(vendor: &str, windows: &str) -> String {
    let digits: String = windows.chars().filter(char::is_ascii_digit).collect();
    if vendor == "NVIDIA" && windows.split('.').count() == 4 && digits.len() >= 6 {
        let last = &digits[digits.len() - 5..];
        return format!("{}.{}", &last[..3], &last[3..]);
    }
    windows.to_string()
}

fn driver_date(date: &str) -> String {
    let parts: Vec<u32> = date.split(['-', '/']).filter_map(|p| p.parse().ok()).collect();
    match parts[..] {
        [month, day, year] if year > 1999 => format!("{year}-{month:02}-{day:02}"),
        _ => String::new(),
    }
}

pub fn driver(gpu: &Gpu) -> Option<Driver> {
    let vendor = match gpu.vendor.as_str() {
        "NVIDIA" => 0x10de,
        "AMD" => 0x1002,
        "Intel" => 0x8086,
        _ => return None,
    };
    let card = format!("ven_{vendor:04x}&dev_{:04x}", gpu.device_id);
    let class = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}").ok()?;
    class.enum_keys().flatten().find_map(|name| {
        let key = class.open_subkey(name).ok()?;
        let id: String = key.get_value("MatchingDeviceId").ok()?;
        if !id.to_ascii_lowercase().contains(&card) {
            return None;
        }
        let windows: String = key.get_value("DriverVersion").ok()?;
        let date: String = key.get_value("DriverDate").unwrap_or_default();
        Some(Driver { number: driver_number(&gpu.vendor, &windows), date: driver_date(&date) })
    })
}

const AMD_IGPU_IDS: [u32; 8] = [0x164E, 0x1638, 0x1636, 0x15BF, 0x15C8, 0x1681, 0x15D8, 0x163F];

impl Gpu {
    pub fn is_integrated(&self) -> bool {
        if self.vendor == "NVIDIA" {
            return false;
        }
        if self.vram_mb < 2048 {
            return true;
        }
        let vendor_id = match self.vendor.as_str() {
            "AMD" => 0x1002,
            "Intel" => 0x8086,
            _ => 0,
        };
        if is_integrated(&self.name, vendor_id, self.device_id) {
            return true;
        }
        let name = self.name.to_ascii_uppercase().replace("(TM)", "").replace("(R)", "");
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        match self.vendor.as_str() {
            "Intel" => !["ARC A", "ARC B", "ARC PRO"].iter().any(|mark| name.contains(mark)),
            "AMD" => {
                AMD_IGPU_IDS.contains(&self.device_id)
                    || (name.contains("VEGA") && !name.contains("VEGA 56") && !name.contains("VEGA 64"))
                    || [" 660M", " 680M", " 610M", " 740M", " 760M", " 780M", " 840M", " 860M", " 870M", " 880M", " 890M"]
                        .iter().any(|core| name.ends_with(core))
            }
            _ => false,
        }
    }

    pub fn rdna1(&self) -> bool {
        self.vendor == "AMD"
            && (amd_rdna1_device(self.device_id) || amd_rdna1_model(&self.name))
    }
}

pub fn amd_rdna1_device(device_id: u32) -> bool {
    matches!(device_id, 0x7310..=0x731f | 0x7340..=0x734f | 0x7360..=0x736f)
}

pub fn amd_rdna1_model(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let rx = number_after(&upper, "RX");
    let w = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|part| {
            let rest = part.strip_prefix('W')?;
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().ok()
        });
    [rx, w].into_iter().flatten().any(|model| (5000..=5999).contains(&model))
}

fn is_amd_apu(device_id: u32) -> bool {
    matches!(
        device_id,
        0x15BF | 0x15C8 | 0x1900 | 0x1901 | 0x164D | 0x1681 | 0x164E | 0x164F | 0x150E | 0x1586
            | 0x1114 | 0x1902 | 0x1506 | 0x1636 | 0x1638 | 0x163F | 0x164C
    )
}

pub fn is_integrated_gpu(vendor: &str, name: &str, device_id: u32, vram_mb: u64) -> bool {
    let upper = name.to_ascii_uppercase();
    match vendor {
        "AMD" => {
            if is_amd_apu(device_id) {
                return true;
            }
            let discrete = (upper.contains("RX") && !upper.contains("VEGA"))
                || upper.contains("PRO") || upper.contains("FIREPRO");
            !discrete
                && (upper.contains("RADEON(TM) GRAPHICS")
                    || upper.contains("RADEON GRAPHICS")
                    || upper.contains("VEGA 8")
                    || upper.contains("VEGA 11")
                    || upper.contains("GRAPHICS")
                    || upper.contains("VEGA")
                    || vram_mb < 4096)
        }
        "Intel" => {
            if upper.contains("ARC") {
                let stripped = upper.replace("(TM)", "").replace("(R)", "");
                let rest = stripped.split("ARC").nth(1).unwrap_or("").trim_start();
                let discrete = rest.starts_with('A')
                    || rest.starts_with('B')
                    || rest.starts_with("PRO")
                    || upper.contains("MAX");
                !discrete
            } else if upper.contains("MAX") || upper.contains("PRO") {
                false
            } else {
                upper.contains("UHD")
                    || upper.contains("IRIS")
                    || upper.contains("GRAPHICS")
                    || upper.contains("INTEL")
                    || vram_mb < 1024
            }
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageFile {
    pub configured: bool,
    pub managed: bool,
    pub max_mb: u64,
    pub commit_limit_mb: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Storage {
    Nvme,
    Sata,
    Hdd,
    #[default]
    Unknown,
}

pub fn classify_storage(seek_penalty: Option<bool>, nvme_bus: bool) -> Storage {
    match (seek_penalty, nvme_bus) {
        (Some(true), _) => Storage::Hdd,
        (_, true) => Storage::Nvme,
        (Some(false), false) => Storage::Sata,
        (None, false) => Storage::Unknown,
    }
}

fn volume_device(path: &Path) -> Option<std::fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW};
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut mount = [0u16; 1024];
    unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut mount) }.ok()?;
    let mut name = [0u16; 1024];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut name) }.ok()?;
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..end]);
    let device = name.strip_suffix('\\').unwrap_or(&name);
    std::fs::OpenOptions::new().access_mode(0).open(device).ok()
}

fn query_seek_penalty(volume: &std::fs::File) -> Option<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut bytes = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            HANDLE(volume.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(std::ptr::addr_of!(query).cast()),
            std::mem::size_of_val(&query) as u32,
            Some(std::ptr::addr_of_mut!(answer).cast()),
            std::mem::size_of_val(&answer) as u32,
            Some(&mut bytes),
            None,
        )
    }
    .is_ok();
    (ok && bytes >= std::mem::size_of_val(&answer) as u32).then_some(answer.IncursSeekPenalty)
}

fn query_nvme(volume: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::BusTypeNvme;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
    };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut raw = [0u64; 128];
    let mut bytes = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            HANDLE(volume.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(std::ptr::addr_of!(query).cast()),
            std::mem::size_of_val(&query) as u32,
            Some(raw.as_mut_ptr().cast()),
            std::mem::size_of_val(&raw) as u32,
            Some(&mut bytes),
            None,
        )
    }
    .is_ok();
    if !ok || bytes < 32 {
        return false;
    }
    let desc = unsafe { &*(raw.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>()) };
    desc.BusType == BusTypeNvme
}

pub fn storage_of(path: &Path) -> Storage {
    let Some(volume) = volume_device(path) else { return Storage::Unknown };
    let seek = query_seek_penalty(&volume);
    let nvme = query_nvme(&volume);
    classify_storage(seek, nvme)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Platform {
    pub probed: bool,
    pub windows10: bool,
    pub upload_heaps: bool,
    pub enhanced_barriers: bool,
    pub raytracing_tier: u32,
    pub slow_cores: bool,
}

impl Default for Platform {
    fn default() -> Self {
        Platform { probed: false, windows10: false, upload_heaps: false, enhanced_barriers: true, raytracing_tier: 11, slow_cores: false }
    }
}

impl Platform {
    pub fn legacy(&self) -> bool {
        self.probed && (self.windows10 || !self.upload_heaps || !self.enhanced_barriers || self.raytracing_tier == 0)
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Specs {
    pub cpu: String,
    pub cores: usize,
    pub threads: usize,
    pub avx2: bool,
    pub avx512: bool,
    pub avx2_half: bool,
    pub ram_mb: u64,
    pub gpu: Option<Gpu>,
    pub os: String,
    pub os_build: u32,
    #[serde(default)]
    pub hybrid: bool,
    #[serde(default)]
    pub on_battery: bool,
    #[serde(default)]
    pub battery_saver: bool,
    pub page_file: Option<PageFile>,
    #[serde(default)]
    pub platform: Platform,
}

#[cfg(target_arch = "x86_64")]
fn physical_cores(threads: usize) -> usize {
    let threads = threads.max(1);
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    let basic = __cpuid(0);
    let max_basic = basic.eax;
    let max_ext = __cpuid(0x8000_0000).eax;
    let intel = basic.ebx == 0x756e6547 && basic.edx == 0x49656e69 && basic.ecx == 0x6c65746e;
    for leaf in [0x1f, 0x0b] {
        if max_basic >= leaf {
            let smt = __cpuid_count(leaf, 0);
            let core = __cpuid_count(leaf, 1);
            let per_core = smt.ebx & 0xffff;
            let per_package = core.ebx & 0xffff;
            if per_core > 0 && per_package >= per_core {
                let cores = (per_package / per_core) as usize;
                if cores >= 1 {
                    return cores.min(threads);
                }
            }
        }
    }
    if !intel && max_ext >= 0x8000_0008 {
        let cores = ((__cpuid(0x8000_0008).ecx & 0xff) + 1) as usize;
        if cores >= 1 {
            return cores.min(threads);
        }
    }
    threads
}

#[cfg(not(target_arch = "x86_64"))]
fn physical_cores(threads: usize) -> usize {
    threads.max(1)
}

fn vendor_string(ebx: u32, edx: u32, ecx: u32) -> String {
    let mut bytes = [0u8; 12];
    bytes[0..4].copy_from_slice(&ebx.to_le_bytes());
    bytes[4..8].copy_from_slice(&edx.to_le_bytes());
    bytes[8..12].copy_from_slice(&ecx.to_le_bytes());
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_arch = "x86_64")]
fn cpu_identity() -> (String, u32, u32) {
    use std::arch::x86_64::__cpuid;
    let leaf0 = __cpuid(0);
    let vendor = vendor_string(leaf0.ebx, leaf0.edx, leaf0.ecx);
    let eax = __cpuid(1).eax;
    let base_family = (eax >> 8) & 0xf;
    let ext_family = (eax >> 20) & 0xff;
    let family = if base_family == 0xf { base_family + ext_family } else { base_family };
    let base_model = (eax >> 4) & 0xf;
    let ext_model = (eax >> 16) & 0xf;
    let model = if family >= 6 { (ext_model << 4) | base_model } else { base_model };
    (vendor, family, model)
}

#[cfg(not(target_arch = "x86_64"))]
fn cpu_identity() -> (String, u32, u32) {
    (String::new(), 0, 0)
}

fn zen1_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if !upper.contains("RYZEN") && !upper.contains("THREADRIPPER") && !upper.contains("ATHLON") {
        return false;
    }
    for token in upper.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let split = token.find(|c: char| !c.is_ascii_digit()).unwrap_or(token.len());
        if split != 4 {
            continue;
        }
        let Ok(n) = token[..4].parse::<u32>() else { continue };
        let suffix = &token[4..];
        if (1000..3000).contains(&n)
            && matches!(suffix, "" | "X" | "XT" | "AF" | "WX" | "G" | "GE" | "U" | "H" | "HS" | "HX")
        {
            return true;
        }
        if (3000..4000).contains(&n) && matches!(suffix, "G" | "GE" | "U" | "H" | "HS" | "HX") {
            return true;
        }
    }
    false
}

fn avx2_half_rate(vendor: &str, family: u32, model: u32, name: &str) -> bool {
    if vendor == "AuthenticAMD" && family == 0x17 && model < 0x30 {
        return true;
    }
    zen1_name(name)
}

fn core_classes() -> Vec<u8> {
    let mut len = 0;
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
    let first = buffer.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
    if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(first), &mut len) }.is_err() {
        return Vec::new();
    }
    let bytes: Vec<u8> = buffer.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    classes_in(&bytes)
}

fn classes_in(bytes: &[u8]) -> Vec<u8> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(size) = bytes.get(at + 4..at + 8) {
        let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
        let Some(class) = bytes.get(at + 9).filter(|_| size >= 10) else { break };
        found.push(*class);
        at += size;
    }
    found
}

fn slow_cores(classes: &[u8]) -> bool {
    classes.iter().min() != classes.iter().max()
}

fn cpu_features(threads: usize, name: &str) -> (usize, bool, bool, bool) {
    let avx2 = std::arch::is_x86_feature_detected!("avx2");
    let avx512 = std::arch::is_x86_feature_detected!("avx512f");
    let (vendor, family, model) = cpu_identity();
    let avx2_half = avx2 && avx2_half_rate(&vendor, family, model, name);
    (physical_cores(threads), avx2, avx512, avx2_half)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub specs: Specs,
    pub xess_frames: bool,
    pub rtx: u32,
    pub cards: Vec<(String, String)>,
    pub outputs: Vec<String>,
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

pub fn commit_limit_mb() -> Option<u64> {
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok().map(|_| status.ullTotalPageFile / (1024 * 1024))
}

pub fn available_commit_mb() -> Option<u64> {
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok().map(|_| status.ullAvailPageFile / (1024 * 1024))
}

fn parse_page_file(files: &[String], commit_limit_mb: Option<u64>) -> PageFile {
    let mut pf = PageFile { commit_limit_mb, ..Default::default() };
    for f in files {
        if f.trim().is_empty() {
            continue;
        }
        pf.configured = true;
        let parts: Vec<&str> = f.split_whitespace().collect();
        if parts.len() >= 3 {
            let max: u64 = parts[2].parse().unwrap_or(0);
            if max == 0 {
                pf.managed = true;
            }
            pf.max_mb += max;
        } else {
            pf.managed = true;
        }
    }
    pf
}

fn paging_files() -> Option<Vec<String>> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management")
        .ok()?;
    Some(key.get_value("PagingFiles").unwrap_or_default())
}

pub fn page_file() -> Option<PageFile> {
    Some(parse_page_file(&paging_files()?, commit_limit_mb()))
}

fn managed_drive(files: &[String], windows: &str) -> String {
    files
        .iter()
        .find(|f| f.split_whitespace().nth(2).is_none_or(|max| max == "0") && f.trim().get(1..3) == Some(":\\"))
        .and_then(|f| f.trim().get(..2))
        .filter(|d| d.starts_with(|c: char| c.is_ascii_alphabetic()))
        .unwrap_or(windows)
        .to_string()
}

pub fn page_file_drive() -> String {
    let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    managed_drive(&paging_files().unwrap_or_default(), &windows)
}

pub fn is_integrated(name: &str, vendor_id: u32, device_id: u32) -> bool {
    let upper = name.to_ascii_uppercase();
    match vendor_id {
        0x10de => false,
        0x1002 => {
            const APUS: &[u32] = &[0x1114, 0x13c0, 0x1506, 0x1586, 0x15bf, 0x1636, 0x1638, 0x164c, 0x164e, 0x1681];
            APUS.contains(&device_id)
                || [
                    "RADEON(TM) GRAPHICS", "RADEON GRAPHICS", "RADEON VEGA", "VEGA 8", "VEGA 11",
                    "RADEON 610M", "RADEON 660M", "RADEON 680M", "RADEON 740M", "RADEON 760M",
                    "RADEON 780M", "RADEON 820M", "RADEON 840M", "RADEON 860M", "RADEON 880M", "RADEON 890M",
                ]
                .iter()
                .any(|p| upper.contains(p))
        }
        0x8086 => {
            let discrete_arc = upper.contains("ARC A") || upper.contains("ARC B")
                || (upper.contains("ARC") && ["A3", "A5", "A7", "B5", "B7"].iter().any(|p| upper.contains(p)));
            !discrete_arc
                && ["UHD GRAPHICS", "HD GRAPHICS", "IRIS", "INTEL(R) GRAPHICS", "ARC(TM) GRAPHICS"]
                    .iter()
                    .any(|p| upper.contains(p))
        }
        _ => false,
    }
}

static CARD: Mutex<String> = Mutex::new(String::new());

pub fn follow_card(data: &std::path::Path) -> bool {
    let wanted = crate::one_setting::menu_value(data, "graphics_card").unwrap_or_default();
    let mut now = CARD.lock().unwrap_or_else(|e| e.into_inner());
    let changed = *now != wanted;
    *now = wanted;
    changed
}

fn wanted_card() -> String {
    CARD.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn card_id(gpu: &Gpu, vendor: u32) -> String {
    format!("{vendor:04x}:{:04x}", gpu.device_id)
}

fn every_adapter() -> Vec<(String, Gpu, IDXGIAdapter1)> {
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return Vec::new() };
    let best_first: Option<IDXGIFactory6> = factory.cast().ok();
    let next = |i: u32| match &best_first {
        Some(f) => unsafe { f.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE) }.ok(),
        None => unsafe { factory.EnumAdapters1(i) }.ok(),
    };
    let mut out = Vec::new();
    for i in 0.. {
        let Some(adapter) = next(i) else { break };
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
        let integrated = is_integrated(&name, desc.VendorId, desc.DeviceId as u32);
        let gpu = Gpu {
            name,
            vram_mb: desc.DedicatedVideoMemory as u64 / (1024 * 1024),
            vendor,
            device_id: desc.DeviceId as u32,
            shared_mb: desc.SharedSystemMemory as u64 / (1024 * 1024),
            integrated,
        };
        out.push((card_id(&gpu, desc.VendorId), gpu, adapter));
    }
    out
}

pub fn cards() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (id, gpu, _) in every_adapter() {
        if !out.iter().any(|(known, _)| *known == id) {
            out.push((id, gpu.name));
        }
    }
    out
}

pub fn used_card() -> String {
    let all = every_adapter();
    let wanted = wanted_card();
    all.iter().find(|(id, ..)| *id == wanted).or(all.first()).map(|(id, ..)| id.clone()).unwrap_or_default()
}

fn adapters() -> Option<(Gpu, IDXGIAdapter1, bool)> {
    let mut all = every_adapter();
    let several = all.len() > 1;
    let wanted = wanted_card();
    let at = all.iter().position(|(id, ..)| *id == wanted).unwrap_or(0);
    if all.is_empty() {
        return None;
    }
    let (_, gpu, adapter) = all.swap_remove(at);
    Some((gpu, adapter, several))
}

fn adapter() -> Option<(Gpu, IDXGIAdapter1)> {
    let (gpu, adapter, _) = adapters()?;
    Some((gpu, adapter))
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    pub vrs: bool,
    pub upload: bool,
    pub enhanced_barriers: Option<bool>,
    pub raytracing_tier: Option<u32>,
}

pub fn lacks_enhanced_barriers(gpu: &Gpu) -> bool {
    let name = gpu.name.to_ascii_uppercase();
    let amd = gpu.vendor == "AMD" || name.contains("RADEON");
    if !amd {
        return false;
    }
    let id = gpu.device_id;
    if (0x67C0..=0x67FF).contains(&id)
        || (0x6980..=0x699F).contains(&id)
        || id == 0x6FDF
        || (0x6860..=0x687F).contains(&id)
        || (0x69A0..=0x69AF).contains(&id)
        || (0x66A0..=0x66AF).contains(&id)
    {
        return true;
    }
    if name.contains("VEGA") || name.contains("RADEON VII") || name.contains("RADEON(R) VII") {
        return true;
    }
    number_after(&name, "RX").is_some_and(|n| (400..=599).contains(&n))
}

fn probe() -> Option<(Gpu, Features)> {
    use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_11_0, Direct3D12::*};
    type Known = Option<(String, Option<(Gpu, Features)>)>;
    static RESULT: Mutex<Known> = Mutex::new(None);
    let wanted = wanted_card();
    let mut known = RESULT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, result)) = known.as_ref().filter(|(card, _)| *card == wanted) {
        return result.clone();
    }
    let look = || {
        let (gpu, adapter) = adapter()?;
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }.ok()?;
        let device = device?;
        let mut shading = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        let mut heap = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        let mut barriers = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let mut ray = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let vrs = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6,
                std::ptr::from_mut(&mut shading).cast(), size_of_val(&shading) as u32)
        }.is_ok() && shading.VariableShadingRateTier == D3D12_VARIABLE_SHADING_RATE_TIER_2;
        let upload = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16,
                std::ptr::from_mut(&mut heap).cast(), size_of_val(&heap) as u32)
        }.is_ok() && heap.GPUUploadHeapSupported.as_bool();
        let enhanced_barriers = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12,
                std::ptr::from_mut(&mut barriers).cast(), size_of_val(&barriers) as u32)
        }.is_ok().then(|| barriers.EnhancedBarriersSupported.as_bool());
        let raytracing_tier = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5,
                std::ptr::from_mut(&mut ray).cast(), size_of_val(&ray) as u32)
        }.is_ok().then_some(ray.RaytracingTier.0 as u32);
        Some((gpu, Features { vrs, upload, enhanced_barriers, raytracing_tier }))
    };
    let result = look();
    *known = Some((wanted, result.clone()));
    result
}

pub fn features(specs: &Specs) -> Features {
    probe().filter(|(gpu, _)| specs.gpu.as_ref().is_some_and(|g| g.name == gpu.name))
        .map_or_else(Features::default, |(_, features)| features)
}

fn power_state() -> (bool, bool) {
    let mut status = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
        power_from_status(status.ACLineStatus, status.SystemStatusFlag)
    } else {
        (false, false)
    }
}

fn power_from_status(ac_line: u8, system_status: u8) -> (bool, bool) {
    (ac_line == 1, system_status & 1 != 0)
}

pub fn specs() -> Specs {
    let (os, os_build) = os_info();
    let probed = probe();
    let gpu = probed.as_ref().map(|(gpu, _)| gpu.clone()).or_else(|| adapter().map(|(gpu, _)| gpu));
    let features = probed.as_ref().map_or_else(Features::default, |(_, features)| *features);
    let hybrid = adapters().is_some_and(|(_, _, hybrid)| hybrid);
    let (on_battery, battery_saver) = power_state();
    let cpu = cpu_name();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let (cores, avx2, avx512, avx2_half) = cpu_features(threads, &cpu);
    let platform = Platform {
        probed: gpu.is_some(),
        windows10: os_build != 0 && os_build < 22000,
        upload_heaps: features.upload,
        enhanced_barriers: features
            .enhanced_barriers
            .unwrap_or_else(|| !gpu.as_ref().is_some_and(lacks_enhanced_barriers)),
        raytracing_tier: features.raytracing_tier.unwrap_or(0),
        slow_cores: slow_cores(&core_classes()),
    };
    Specs {
        cpu,
        threads,
        cores,
        avx2,
        avx512,
        avx2_half,
        ram_mb: ram_mb(),
        gpu,
        os,
        os_build,
        hybrid,
        on_battery,
        battery_saver,
        page_file: page_file(),
        platform,
    }
}

pub fn number_after(name: &str, prefix: &str) -> Option<u32> {
    let at = name.find(prefix)? + prefix.len();
    let digits: String = name[at..].trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

pub fn radeon_before_9000(gpu: &Gpu) -> bool {
    gpu.vendor == "AMD" && number_after(&gpu.name.to_uppercase(), "RX").is_none_or(|n| !(9000..10000).contains(&n))
}

pub fn rtx_series(gpu: &Gpu) -> Option<u32> {
    if gpu.vendor != "NVIDIA" {
        return None;
    }
    number_after(&gpu.name.to_uppercase(), "RTX").map(|n| n / 1000)
        .or_else(|| rtx_series_for_device(gpu.device_id))
}

fn rtx_series_for_device(device_id: u32) -> Option<u32> {
    match device_id {
        0x28a0 | 0x28a1 | 0x28e0 | 0x28e1 => Some(4),
        0x2822 | 0x28a3 | 0x28e3 => Some(4),
        0x25a0 | 0x25a2 | 0x25a5 | 0x25ab | 0x25ac | 0x25e0 | 0x25e2 | 0x25e5 | 0x25ec => Some(3),
        0x2523 | 0x2563 => Some(3),
        _ => None,
    }
}

pub fn installed_ram_mb(specs: &Specs) -> u64 {
    let carveout = specs.gpu.as_ref().filter(|_| crate::hardware::handheld(specs)).map_or(0, |gpu| gpu.vram_mb);
    specs.ram_mb.saturating_add(carveout)
}

pub fn gpu_memory_mb(specs: &Specs, gpu: &Gpu) -> u64 {
    if crate::hardware::handheld(specs) { gpu.shared_mb.max(gpu.vram_mb) } else { gpu.vram_mb }
}

pub fn screen() -> (u32, u32) {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    let side = |n| unsafe { GetSystemMetrics(n) }.max(0) as u32;
    (side(SM_CXSCREEN), side(SM_CYSCREEN))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(gpu: &str, vram: u64, threads: usize, ram: u64) -> Specs {
        Specs {
            cpu: "test".into(),
            cores: threads,
            threads,
            avx2: true,
            avx512: false,
            avx2_half: false,
            ram_mb: ram,
            gpu: Some(Gpu { name: gpu.into(), vram_mb: vram, vendor: "NVIDIA".into(), device_id: 0, shared_mb: 0, integrated: false }),
            os: "Windows 11".into(),
            os_build: 26200,
            hybrid: false,
            on_battery: false,
            battery_saver: false,
            page_file: None,
            platform: Platform::default(),
        }
    }

    #[test]
    fn cpu_features_are_reported_without_panicking() {
        let (cores, avx2, avx512, half) = cpu_features(8, "test");
        assert!(cores >= 1 && cores <= 8);
        assert!(!(avx512 && !avx2), "AVX-512 implies AVX2 on every x86_64 part");
        assert!(!(half && !avx2));
    }

    #[test]
    fn zen1_half_rate_avx2_is_identified_from_cpuid_or_name() {
        assert!(avx2_half_rate("AuthenticAMD", 0x17, 0x01, "AMD Ryzen 5 1600 Six-Core Processor"));
        assert!(avx2_half_rate("AuthenticAMD", 0x17, 0x08, "AMD Ryzen 5 2600 Six-Core Processor"));
        assert!(!avx2_half_rate("AuthenticAMD", 0x17, 0x71, "AMD Ryzen 5 3600 6-Core Processor"));
        assert!(!avx2_half_rate("AuthenticAMD", 0x19, 0x21, "AMD Ryzen 5 5600 6-Core Processor"));
        assert!(!avx2_half_rate("GenuineIntel", 0x6, 0x9e, "Intel(R) Core(TM) i5-9400F CPU @ 2.90GHz"));
        assert!(zen1_name("AMD Ryzen 5 1600 Six-Core Processor"));
        assert!(zen1_name("AMD Ryzen 7 2700X Eight-Core Processor"));
        assert!(zen1_name("AMD Ryzen 5 3400G with Radeon Vega Graphics"));
        assert!(zen1_name("AMD Ryzen 5 3550H with Radeon Vega Mobile Gfx"));
        assert!(zen1_name("AMD Ryzen Threadripper 1920X 12-Core Processor"));
        assert!(!zen1_name("AMD Ryzen 5 3600 6-Core Processor"));
        assert!(!zen1_name("AMD Ryzen 5 5600X 6-Core Processor"));
        assert!(!zen1_name("AMD Ryzen 5 4600H with Radeon Graphics"));
        assert!(!zen1_name("Intel(R) Core(TM) i5-9400F CPU @ 2.90GHz"));
    }

    #[test]
    fn the_drive_of_a_managed_page_file_is_found() {
        let drive = |files: &[&str]| managed_drive(&files.iter().map(|f| f.to_string()).collect::<Vec<_>>(), "C:");
        assert_eq!(drive(&["D:\\pagefile.sys 0 0"]), "D:");
        assert_eq!(drive(&["D:\\pagefile.sys 512 1024", "E:\\pagefile.sys 0 0"]), "E:");
        assert_eq!((drive(&["?:\\pagefile.sys"]), drive(&[])), ("C:".into(), "C:".into()));
    }

    #[test]
    fn page_file_entries_parse_managed_and_fixed() {
        let managed = parse_page_file(&["C:\\pagefile.sys 0 0".into()], Some(18_000));
        assert_eq!((managed.configured, managed.managed, managed.max_mb, managed.commit_limit_mb), (true, true, 0, Some(18_000)));
        let fixed = parse_page_file(&["C:\\pagefile.sys 4096 24576".into()], Some(40_000));
        assert_eq!((fixed.configured, fixed.managed, fixed.max_mb), (true, false, 24576));
        let none = parse_page_file(&[], Some(16_000));
        assert_eq!((none.configured, none.managed, none.max_mb), (false, false, 0));
        let two = parse_page_file(&["C:\\a.sys 512 2048".into(), "D:\\b.sys 512 1024".into()], None);
        assert_eq!((two.configured, two.managed, two.max_mb), (true, false, 3072));
    }

    #[test]
    fn integrated_gpus_are_recognised() {
        assert!(is_integrated("AMD Radeon(TM) Graphics", 0x1002, 0x164e));
        assert!(is_integrated("AMD Radeon 780M Graphics", 0x1002, 0x15bf));
        assert!(is_integrated("Intel(R) UHD Graphics 770", 0x8086, 0x4680));
        assert!(is_integrated("Intel(R) Arc(TM) Graphics", 0x8086, 0x7d55));
        assert!(!is_integrated("AMD Radeon RX 6800 XT", 0x1002, 0x73bf));
        assert!(!is_integrated("Intel(R) Arc(TM) A770 Graphics", 0x8086, 0x56a0));
        assert!(!is_integrated("Intel(R) Arc(TM) B580 Graphics", 0x8086, 0xe20b));
        assert!(!is_integrated("NVIDIA GeForce RTX 4060", 0x10de, 0x2882));
    }

    #[test]
    fn legacy_platform_detection_and_old_amd_barriers() {
        let field = Platform::default();
        assert!(!field.legacy(), "unprobed fixtures are not legacy");
        let base = Platform { probed: true, upload_heaps: true, enhanced_barriers: true, raytracing_tier: 11, ..field.clone() };
        assert!(!base.legacy());
        for legacy in [
            Platform { windows10: true, ..base.clone() },
            Platform { upload_heaps: false, ..base.clone() },
            Platform { enhanced_barriers: false, ..base.clone() },
            Platform { raytracing_tier: 0, ..base.clone() },
        ] {
            assert!(legacy.legacy());
        }
        let amd = |name: &str, id: u32| Gpu { name: name.into(), vram_mb: 8192, vendor: "AMD".into(), device_id: id, shared_mb: 0, integrated: false };
        assert!(lacks_enhanced_barriers(&amd("AMD Radeon RX 580", 0x67DF)));
        assert!(lacks_enhanced_barriers(&amd("AMD Radeon(TM) Graphics", 0x687F)), "Vega by device id");
        assert!(lacks_enhanced_barriers(&amd("Radeon RX 570 Series", 0)), "name fallback");
        assert!(!lacks_enhanced_barriers(&amd("AMD Radeon RX 6600", 0x73FF)));
        assert!(!lacks_enhanced_barriers(&Gpu { name: "NVIDIA GeForce RTX 3060".into(), vram_mb: 12288, vendor: "NVIDIA".into(), device_id: 0x2504, shared_mb: 0, integrated: false }));
    }

    #[test]
    fn integrated_gpus_are_recognised_by_name_vendor_id_or_shared_memory() {
        let gpu = |vendor: &str, name: &str, vram_mb: u64, device_id: u32| {
            Gpu { vendor: vendor.into(), name: name.into(), vram_mb, device_id, shared_mb: 0, integrated: false }
        };
        assert!(gpu("AMD", "AMD Radeon(TM) Graphics", 512, 0x164E).is_integrated());
        assert!(gpu("AMD", "AMD Radeon 780M", 4096, 0x15BF).is_integrated());
        assert!(gpu("AMD", "AMD Radeon(TM) Vega 8 Graphics", 2048, 0x15D8).is_integrated());
        assert!(gpu("AMD", "AMD Radeon RX 680M", 4096, 0).is_integrated());
        assert!(gpu("AMD", "AMD Radeon(TM) Graphics", 4096, 0x164E).is_integrated());
        assert!(gpu("Intel", "Intel(R) UHD Graphics 630", 128, 0x3E92).is_integrated());
        assert!(gpu("Intel", "Intel(R) Arc(TM) Graphics", 128, 0x7D55).is_integrated());
        assert!(!gpu("AMD", "AMD Radeon RX 6600", 8192, 0x73FF).is_integrated());
        assert!(!gpu("AMD", "AMD Radeon RX Vega 64", 8192, 0x687F).is_integrated());
        assert!(!gpu("AMD", "AMD Radeon RX 7600M XT", 8192, 0x7480).is_integrated());
        assert!(!gpu("Intel", "Intel(R) Arc(TM) A770 Graphics", 16384, 0x56A0).is_integrated());
        assert!(!gpu("Intel", "Intel(R) Arc(TM) B580 Graphics", 12288, 0xE20B).is_integrated());
        assert!(!gpu("NVIDIA", "NVIDIA GeForce RTX 4060", 8192, 0x2882).is_integrated());
        assert!(gpu("AMD", "AMD Radeon(TM) Graphics", 4096, 0x164E).is_integrated());
    }

    #[test]
    fn reads_cores_and_cpu_features_from_the_host() {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let cores = physical_cores(threads);
        assert!(cores > 0 && cores <= threads, "cores {cores}, threads {threads}");
        let (_, avx2, avx512, half) = cpu_features(threads, "test");
        assert_eq!(avx2, std::arch::is_x86_feature_detected!("avx2"));
        assert!(!avx512 || avx2);
        assert!(!half || avx2);
    }

    #[test]
    fn slower_cores_are_found_from_what_windows_says() {
        let core = |class: u8| {
            let mut entry = vec![0u8; 48];
            entry[4] = 48;
            entry[9] = class;
            entry
        };
        let list = |classes: &[u8]| classes.iter().flat_map(|&c| core(c)).collect::<Vec<u8>>();
        assert_eq!(classes_in(&list(&[1, 1, 0])), [1, 1, 0]);
        assert!(slow_cores(&classes_in(&list(&[1, 1, 1, 1, 1, 1, 0, 0, 0, 0]))));
        assert!(!slow_cores(&classes_in(&list(&[0; 8]))));
        assert!(!slow_cores(&[]) && classes_in(&[0; 12]).is_empty());
        let here = core_classes();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        assert!(!here.is_empty() && here.len() <= threads, "{here:?}");
    }

    #[test]
    fn power_and_device_ids_identify_mobile_rtx_chips() {
        assert_eq!(power_from_status(0, 0), (false, false));
        assert_eq!(power_from_status(1, 0), (true, false));
        assert_eq!(power_from_status(1, 1), (true, true));
        assert_eq!(power_from_status(255, 0), (false, false));
        let generic = |id| Gpu { name: "NVIDIA Graphics Device".into(), vram_mb: 6144, vendor: "NVIDIA".into(), device_id: id, shared_mb: 0, integrated: false };
        assert_eq!(rtx_series(&generic(0x28e1)), Some(4));
        assert_eq!(rtx_series(&generic(0x28e0)), Some(4));
        assert_eq!(rtx_series(&generic(0x25ac)), Some(3));
        assert_eq!(rtx_series(&generic(0x28e3)), Some(4));
        assert_eq!(rtx_series(&generic(0xdead)), None);
        assert_eq!(rtx_series(&Gpu { vendor: "AMD".into(), ..generic(0x28e1) }), None);
    }

    #[test]
    fn storage_classes_follow_seek_penalty_and_bus() {
        assert_eq!(classify_storage(Some(true), false), Storage::Hdd);
        assert_eq!(classify_storage(Some(true), true), Storage::Hdd);
        assert_eq!(classify_storage(Some(false), true), Storage::Nvme);
        assert_eq!(classify_storage(None, true), Storage::Nvme);
        assert_eq!(classify_storage(Some(false), false), Storage::Sata);
        assert_eq!(classify_storage(None, false), Storage::Unknown);
        assert_eq!(serde_json::to_string(&Storage::Hdd).unwrap(), "\"hdd\"");
        assert_eq!(serde_json::from_str::<Storage>("\"sata\"").unwrap(), Storage::Sata);
        assert_eq!(Storage::default(), Storage::Unknown);
    }

    #[test]
    fn storage_query_covers_missing_paths_and_agrees_with_its_parent() {
        let root = std::env::temp_dir().join(format!("leila-storage-query-{}-a-b-c", std::process::id()));
        let here = storage_of(&std::env::current_dir().unwrap());
        assert_eq!(storage_of(&root), storage_of(&std::env::temp_dir()));
        assert_eq!(storage_of(&std::env::temp_dir()), storage_of(&std::env::temp_dir().join(".")));
        assert_eq!(storage_of(&root), storage_of(&root.parent().unwrap()));
        assert!(matches!(here, Storage::Nvme | Storage::Sata | Storage::Hdd | Storage::Unknown));
    }

    #[test]
    fn rdna1_detection_is_bounded_to_navi1x_and_discrete_amd() {
        let card = |name: &str, vendor: &str, device_id: u32, integrated: bool| Gpu {
            name: name.into(),
            vram_mb: 8192,
            vendor: vendor.into(),
            device_id,
            shared_mb: 0,
            integrated,
        };
        for name in ["AMD Radeon RX 5700 XT", "AMD Radeon RX 5600 XT", "AMD Radeon RX 5700", "AMD Radeon RX 5500 XT", "Radeon Pro W5700"] {
            assert!(card(name, "AMD", 0, false).rdna1(), "{name}");
        }
        assert!(card("Radeon OEM Navi 10", "AMD", 0x731f, false).rdna1());
        assert!(card("Radeon OEM Navi 14", "AMD", 0x7340, false).rdna1());
        assert!(card("Radeon OEM Navi 12", "AMD", 0x7360, false).rdna1());
        for (name, vendor, id, integrated) in [
            ("AMD Radeon RX 580", "AMD", 0, false),
            ("AMD Radeon RX 6600 XT", "AMD", 0x73ff, false),
            ("AMD Radeon RX 9070 XT", "AMD", 0x7550, false),
            ("AMD Radeon(TM) Graphics", "AMD", 0x1636, true),
            ("AMD Radeon RX Vega 8 Graphics", "AMD", 0x15d8, true),
            ("NVIDIA GeForce RTX 5700", "NVIDIA", 0x731f, false),
        ] {
            assert!(!card(name, vendor, id, integrated).rdna1(), "{name}");
        }
        assert!(is_integrated_gpu("AMD", "AMD Radeon(TM) Graphics", 0x1638, 512));
        assert!(!is_integrated_gpu("AMD", "AMD Radeon RX 5600 XT", 0, 6144));
        assert!(!is_integrated_gpu("AMD", "AMD Radeon RX 5700 XT", 0, 8192));
    }

    #[test]
    fn driver_numbers_are_written_as_their_makers_do() {
        assert_eq!(driver_number("NVIDIA", "32.0.15.7216"), "572.16");
        assert_eq!(driver_number("NVIDIA", "31.0.15.3623"), "536.23");
        assert_eq!(driver_number("AMD", "32.0.12033.1030"), "32.0.12033.1030");
        assert_eq!(driver_number("NVIDIA", "odd"), "odd");
        assert_eq!((driver_date("9-30-2026"), driver_date("odd")), ("2026-09-30".into(), String::new()));
    }
}
