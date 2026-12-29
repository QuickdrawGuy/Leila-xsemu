use crate::update::sha256;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use ureq::ResponseExt;

pub const STREAMLINE_TAG: &str = "v2.14.16";
pub const MFG_UNLOCKER_VERSION: &str = "v1.7.2";
pub const MFG_UNLOCKER_DLL: &str = "MFGUnlocker.dll";
pub const XESS_TAG: &str = "v3.0.2";
pub const XESS_DLL: &str = "libxess.dll";
pub const XESS_FRAME_FILES: [&str; 2] = ["libxess_fg.dll", "libxell.dll"];
const XESS_ZIP_SHA256: &str = "88b8a373f30e33f3558a77a93e634f11b8132fc3047ea1a8edeead32b8471990";
const MFG_UNLOCKER_ZIP_SHA256: &str = "e002d624e3e7ba5cedab7211043c096fe8f555c30ff43500235a0686c7893f22";
const MFG_UNLOCKER_DLL_SHA256: &str = "a9b1c01727fa72763bef8f604e44ec165ce1c98272de00719572b766a11cf28f";
const STREAMLINE_FILES: [(&str, u64); 8] = [
    ("sl.interposer.dll", 652_928),
    ("sl.common.dll", 843_904),
    ("sl.dlss.dll", 422_016),
    ("sl.dlss_g.dll", 637_056),
    ("sl.reflex.dll", 388_736),
    ("sl.pcl.dll", 360_064),
    ("nvngx_dlss.dll", 58_956_912),
    ("nvngx_dlssg.dll", 7_506_544),
];
const STREAMLINE_MARK: &str = "leila-files.txt";
const STREAMLINE_TRIED: &str = "leila-tried.txt";
const RAY_RECONSTRUCTION_MARK: &str = "leila-ray-file.txt";
const RAY_RECONSTRUCTION_TRIED: &str = "leila-ray-tried.txt";
const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
pub const RAY_RECONSTRUCTION_DLL: &str = "nvngx_dlssd.dll";
const RAY_RECONSTRUCTION_SHA256: &str = "b49435ae346f227feafe7bbe937d88277ea0ee7323975ec06488f377fdb46cee";
const STREAMLINE_OPTIONAL: [&str; 1] = [RAY_RECONSTRUCTION_DLL];
pub const VC_REDIST: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

pub const STOPPED: &str = "Stopped";
const CHUNK: u64 = 4 * 1024 * 1024;
const STALLED: Duration = Duration::from_secs(20);

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("Leila")
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(STALLED))
        .timeout_per_read(Some(STALLED))
        .timeout_per_write(Some(STALLED))
        .build()
        .into()
}

pub(crate) fn unreachable(e: ureq::Error) -> String {
    format!("Leila could not download this. Check your internet connection, then try again. ({e})")
}

pub(crate) fn broke_off(e: std::io::Error) -> std::io::Error {
    std::io::Error::other(format!("The download stopped before it was done. Check your internet connection, then try again. ({e})"))
}

struct Remote<'a> {
    agent: ureq::Agent,
    url: String,
    len: u64,
    pos: u64,
    buf_start: u64,
    buf: Vec<u8>,
    fetched: u64,
    progress: &'a mut dyn FnMut(u64) -> bool,
}

impl<'a> Remote<'a> {
    fn open(url: &str, progress: &'a mut dyn FnMut(u64) -> bool) -> Result<Remote<'a>, String> {
        let agent = agent();
        let head = agent.head(url).call().map_err(unreachable)?;
        let len = head
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or("the server did not say how big the file is")?;
        let url = head.get_uri().to_string();
        Ok(Remote { agent, url, len, pos: 0, buf_start: 0, buf: Vec::new(), fetched: 0, progress })
    }

    fn fill(&mut self) -> std::io::Result<()> {
        let end = (self.pos + CHUNK).min(self.len) - 1;
        let mut response = self
            .agent
            .get(&self.url)
            .header("Range", &format!("bytes={}-{}", self.pos, end))
            .call()
            .map_err(|e| std::io::Error::other(unreachable(e)))?;
        let want = (end - self.pos + 1) as usize;
        let before = self.fetched;
        let data = receive(&mut response.body_mut().as_reader(), want, &mut |got| (self.progress)(before + got))?;
        self.buf_start = self.pos;
        self.fetched += data.len() as u64;
        self.buf = data;
        Ok(())
    }
}

fn receive(from: &mut dyn Read, want: usize, progress: &mut dyn FnMut(u64) -> bool) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::with_capacity(want);
    let mut part = vec![0u8; 64 * 1024];
    while data.len() < want {
        let n = from.read(&mut part).map_err(broke_off)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&part[..n.min(want - data.len())]);
        if !progress(data.len() as u64) {
            return Err(std::io::Error::other(STOPPED));
        }
    }
    if data.is_empty() { Err(broke_off(std::io::ErrorKind::UnexpectedEof.into())) } else { Ok(data) }
}

impl Read for Remote<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let inside = self.pos >= self.buf_start && self.pos < self.buf_start + self.buf.len() as u64;
        if !inside {
            self.fill()?;
        }
        let at = (self.pos - self.buf_start) as usize;
        let n = out.len().min(self.buf.len() - at);
        out[..n].copy_from_slice(&self.buf[at..at + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Remote<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let next = match to {
            SeekFrom::Start(n) => n as i64,
            SeekFrom::End(n) => self.len as i64 + n,
            SeekFrom::Current(n) => self.pos as i64 + n,
        };
        if next < 0 {
            return Err(std::io::Error::other("seek before the start"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

fn wanted(name: &str) -> Option<String> {
    let lower = name.to_lowercase().replace('\\', "/");
    if lower.contains("/development/") || lower.contains("/debug/") {
        return None;
    }
    let file = lower.rsplit('/').next()?.to_string();
    let in_bin = lower.contains("bin/x64/");
    let picked = STREAMLINE_FILES.iter().any(|(f, _)| *f == file) || STREAMLINE_OPTIONAL.contains(&file.as_str());
    if in_bin && (picked || (file.contains("license") && file.ends_with(".txt"))) {
        return Some(file);
    }
    if file == "license.txt" && lower.matches('/').count() <= 1 {
        return Some("streamline.license.txt".into());
    }
    None
}

fn streamline_url() -> String {
    format!("https://github.com/NVIDIA-RTX/Streamline/releases/download/{STREAMLINE_TAG}/streamline-sdk-{STREAMLINE_TAG}.zip")
}

enum Miss {
    Failed(String),
    Wrong(String),
}

impl From<String> for Miss {
    fn from(text: String) -> Miss {
        Miss::Failed(text)
    }
}

type Report<'a> = &'a mut dyn FnMut(u64, u64) -> bool;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn hold_off(mark: &Path, seconds: u64) {
    let _ = std::fs::write(mark, format!("{STREAMLINE_TAG} {}", now() + seconds));
}

fn held_off(mark: &Path) -> bool {
    let text = std::fs::read_to_string(mark).unwrap_or_default();
    let until = text.split_once(' ').filter(|(tag, _)| *tag == STREAMLINE_TAG).and_then(|(_, at)| at.trim().parse::<u64>().ok());
    until.is_some_and(|until| (1..=DAY).contains(&until.saturating_sub(now())))
}

fn attempt(mark: &Path, report: Report, fetch: impl FnOnce(Report) -> Result<(), Miss>) -> Result<(), String> {
    let mut last = (0, 0);
    let done = fetch(&mut |got, total| {
        last = (got, total);
        report(got, total)
    });
    let (text, wait) = match done {
        Ok(()) => {
            let _ = std::fs::remove_file(mark);
            return Ok(());
        }
        Err(Miss::Failed(text)) => (text, HOUR),
        Err(Miss::Wrong(text)) => (text, DAY),
    };
    if report(last.0, last.1) {
        hold_off(mark, wait);
    }
    Err(text)
}

pub fn streamline(into: &Path, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    attempt(&into.join(STREAMLINE_TRIED), report, |report| fetch_streamline(into, report))
}

fn fetch_streamline(into: &Path, report: Report) -> Result<(), Miss> {
    let total = std::cell::Cell::new(0u64);
    let mut seen = |fetched: u64| report(fetched, total.get().max(fetched));
    let remote = Remote::open(&streamline_url(), &mut seen)?;
    let mut archive = zip::ZipArchive::new(remote).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(into.join(STREAMLINE_MARK));
    let mut picks = Vec::new();
    let mut size = 0u64;
    let mut placed = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        if let Some(target) = wanted(entry.name()) {
            size += entry.compressed_size() + 512;
            picks.push((i, target));
        }
    }
    total.set(size + 65536);
    for (i, target) in picks {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let part = into.join(format!("{target}.part"));
        let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let bytes = std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        drop(out);
        if target == RAY_RECONSTRUCTION_DLL {
            let _ = std::fs::remove_file(into.join(RAY_RECONSTRUCTION_MARK));
            let tried = into.join(RAY_RECONSTRUCTION_TRIED);
            match keep_if_genuine(&part, &into.join(&target), RAY_RECONSTRUCTION_SHA256) {
                Ok(()) => drop(std::fs::remove_file(tried)),
                Err(_) => hold_off(&tried, DAY),
            }
            continue;
        }
        std::fs::rename(&part, into.join(&target)).map_err(|e| e.to_string())?;
        placed.push((target, bytes));
    }
    mark(into, &placed)?;
    if streamline_ready(into) {
        return Ok(());
    }
    Err(Miss::Wrong("The NVIDIA files are not complete after the download. Your antivirus may have removed one. Allow Leila's folder there, then try again.".into()))
}

fn mark(dir: &Path, files: &[(String, u64)]) -> Result<(), String> {
    let lines: Vec<String> = files.iter().map(|(name, bytes)| format!("{bytes} {name}")).collect();
    std::fs::write(dir.join(STREAMLINE_MARK), format!("{STREAMLINE_TAG}\n{}\n", lines.join("\n"))).map_err(|e| e.to_string())
}

fn marked(dir: &Path) -> Vec<(String, u64)> {
    let text = std::fs::read_to_string(dir.join(STREAMLINE_MARK)).unwrap_or_default();
    let mut lines = text.lines();
    if lines.next() != Some(STREAMLINE_TAG) {
        return Vec::new();
    }
    lines.filter_map(|l| l.split_once(' ')).filter_map(|(bytes, name)| Some((name.to_string(), bytes.parse().ok()?))).collect()
}

pub fn streamline_ready(dir: &Path) -> bool {
    let marked = marked(dir);
    STREAMLINE_FILES.iter().all(|(name, known)| {
        let wanted = marked.iter().find(|(n, _)| n == name).map_or(*known, |(_, bytes)| *bytes);
        wanted > 0 && std::fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() == wanted)
    })
}

pub fn streamline_wanted(dir: &Path) -> bool {
    !held_off(&dir.join(STREAMLINE_TRIED)) && !streamline_ready(dir)
}

pub fn ray_reconstruction_ready(dir: &Path) -> bool {
    let dll = dir.join(RAY_RECONSTRUCTION_DLL);
    let Some(len) = std::fs::metadata(&dll).ok().filter(|m| m.is_file() && m.len() > 0).map(|m| m.len()) else { return false };
    let mark = dir.join(RAY_RECONSTRUCTION_MARK);
    let text = std::fs::read_to_string(&mark).unwrap_or_default();
    if let Some((bytes, hash)) = text.split_once(' ') {
        if bytes.parse::<u64>().ok() == Some(len) {
            return hash == RAY_RECONSTRUCTION_SHA256;
        }
    }
    let Ok(hash) = sha256(&dll) else { return false };
    let _ = std::fs::write(&mark, format!("{len} {hash}"));
    hash == RAY_RECONSTRUCTION_SHA256
}

pub fn ray_reconstruction_wanted(dir: &Path) -> bool {
    !held_off(&dir.join(RAY_RECONSTRUCTION_TRIED)) && !ray_reconstruction_ready(dir)
}

#[cfg(test)]
pub(crate) fn fake_ray_reconstruction(dir: &Path) {
    std::fs::write(dir.join(RAY_RECONSTRUCTION_DLL), b"x").unwrap();
    std::fs::write(dir.join(RAY_RECONSTRUCTION_MARK), format!("1 {RAY_RECONSTRUCTION_SHA256}")).unwrap();
}

#[cfg(test)]
pub(crate) fn fake_streamline(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let files: Vec<(String, u64)> = STREAMLINE_FILES.iter().map(|(name, _)| (name.to_string(), 1)).collect();
    for (name, _) in &files {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    mark(dir, &files).unwrap();
}

pub fn ray_reconstruction(into: &Path, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
    attempt(&into.join(RAY_RECONSTRUCTION_TRIED), report, |report| fetch_ray_reconstruction(into, report))
}

fn fetch_ray_reconstruction(into: &Path, report: Report) -> Result<(), Miss> {
    let total = std::cell::Cell::new(0u64);
    let mut seen = |fetched: u64| report(fetched, total.get().max(fetched));
    let remote = Remote::open(&streamline_url(), &mut seen)?;
    let mut archive = zip::ZipArchive::new(remote).map_err(|e| e.to_string())?;
    let i = (0..archive.len())
        .find(|&i| archive.by_index_raw(i).is_ok_and(|e| wanted(e.name()).as_deref() == Some(RAY_RECONSTRUCTION_DLL)))
        .ok_or_else(|| Miss::Wrong("NVIDIA's archive did not have the Ray Reconstruction file".into()))?;
    let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
    total.set(entry.compressed_size() + 65536);
    let part = into.join(format!("{RAY_RECONSTRUCTION_DLL}.part"));
    let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
    out.flush().map_err(|e| e.to_string())?;
    drop(out);
    let _ = std::fs::remove_file(into.join(RAY_RECONSTRUCTION_MARK));
    keep_if_genuine(&part, &into.join(RAY_RECONSTRUCTION_DLL), RAY_RECONSTRUCTION_SHA256).map_err(Miss::Wrong)
}

fn keep_if_genuine(part: &Path, to: &Path, expected: &str) -> Result<(), String> {
    if sha256(part)? != expected {
        let _ = std::fs::remove_file(part);
        return Err(format!("{} is not NVIDIA's own file", to.file_name().unwrap_or_default().to_string_lossy()));
    }
    std::fs::rename(part, to).map_err(|e| e.to_string())
}

pub fn mfg_unlocker_ready(dir: &Path) -> Option<PathBuf> {
    let dll = dir.join(MFG_UNLOCKER_DLL);
    sha256(&dll).ok().filter(|h| h == MFG_UNLOCKER_DLL_SHA256).map(|_| dll)
}

pub fn mfg_unlocker(dir: &Path, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<PathBuf, String> {
    if let Some(dll) = mfg_unlocker_ready(dir) {
        return Ok(dll);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let zip_path = dir.join(format!("MFGUnlocker-{MFG_UNLOCKER_VERSION}.zip"));
    let url = format!("https://github.com/dashdogy/MFG-Unlocker/releases/download/{MFG_UNLOCKER_VERSION}/MFGUnlocker-{MFG_UNLOCKER_VERSION}.zip");
    file(&url, &zip_path, report)?;
    let checked = (|| {
        if sha256(&zip_path)? != MFG_UNLOCKER_ZIP_SHA256 {
            return Err("MFG Unlocker's download is not the release's own file".to_string());
        }
        let archive = std::fs::File::open(&zip_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(archive).map_err(|e| e.to_string())?;
        let mut entry = archive.by_name(MFG_UNLOCKER_DLL).map_err(|e| format!("{MFG_UNLOCKER_DLL} is not in the release: {e}"))?;
        let part = dir.join(format!("{MFG_UNLOCKER_DLL}.part"));
        let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        drop(out);
        if sha256(&part)? != MFG_UNLOCKER_DLL_SHA256 {
            let _ = std::fs::remove_file(&part);
            return Err(format!("{MFG_UNLOCKER_DLL} is not the release's own file"));
        }
        let dll = dir.join(MFG_UNLOCKER_DLL);
        let _ = std::fs::remove_file(&dll);
        std::fs::rename(&part, &dll).map_err(|e| e.to_string())?;
        Ok(dll)
    })();
    let _ = std::fs::remove_file(&zip_path);
    checked
}

pub fn xess_ready(dir: &Path) -> bool {
    crate::xess::whole(dir, XESS_DLL)
}

pub fn xess_frames_ready(dir: &Path) -> bool {
    XESS_FRAME_FILES.iter().all(|name| crate::xess::whole(dir, name))
}

fn xess_wanted(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase().replace('\\', "/");
    if lower == "bin/libxess.dll" || lower.ends_with("/bin/libxess.dll") {
        return Some(XESS_DLL);
    }
    for file in XESS_FRAME_FILES {
        if lower == format!("bin/{file}") || lower.ends_with(&format!("/bin/{file}")) {
            return Some(file);
        }
    }
    if lower.rsplit('/').next() == Some("third-party-programs.txt") && lower.matches('/').count() <= 1 {
        return Some("xess.third-party-programs.txt");
    }
    (lower.rsplit('/').next() == Some("license.txt") && lower.matches('/').count() <= 1).then_some("xess.license.txt")
}

pub fn xess(dir: &Path, frames: bool, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
    if xess_ready(dir) && (!frames || xess_frames_ready(dir)) {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let zip_path = dir.join("xess-sdk.zip");
    let number = XESS_TAG.trim_start_matches('v');
    file(&format!("https://github.com/intel/xess/releases/download/{XESS_TAG}/XeSS_SDK_{number}.zip"), &zip_path, report)?;
    let checked = (|| {
        if sha256(&zip_path)? != XESS_ZIP_SHA256 {
            return Err("the XeSS download is not Intel's own file".to_string());
        }
        let archive = std::fs::File::open(&zip_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(archive).map_err(|e| e.to_string())?;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let Some(name) = xess_wanted(entry.name()) else { continue };
            let part = dir.join(format!("{name}.part"));
            let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            drop(out);
            let to = dir.join(name);
            let _ = std::fs::remove_file(&to);
            std::fs::rename(&part, &to).map_err(|e| e.to_string())?;
        }
        if !xess_ready(dir) {
            return Err(format!("{XESS_DLL} is not in the release"));
        }
        if frames && !xess_frames_ready(dir) {
            return Err("the frame generation files are not in the release".into());
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&zip_path);
    checked
}

#[cfg(test)]
pub fn fake_xess(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::File::create(dir.join(XESS_DLL)).unwrap().set_len(crate::xess::size(XESS_DLL).unwrap()).unwrap();
}

#[cfg(test)]
pub fn fake_xess_frames(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for name in XESS_FRAME_FILES {
        std::fs::File::create(dir.join(name)).unwrap().set_len(crate::xess::size(name).unwrap()).unwrap();
    }
}

pub fn file(url: &str, to: &Path, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
    let mut response = agent().get(url).call().map_err(unreachable)?;
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let part = to.with_extension("part");
    let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut reader = response.body_mut().as_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| broke_off(e).to_string())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        if !report(got, total.max(got)) {
            drop(out);
            let _ = std::fs::remove_file(&part);
            return Err(STOPPED.into());
        }
    }
    drop(out);
    std::fs::rename(&part, to).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_runtime_files() {
        assert_eq!(wanted("streamline-sdk/bin/x64/sl.interposer.dll").as_deref(), Some("sl.interposer.dll"));
        assert_eq!(wanted("bin/x64/nvngx_dlss.dll").as_deref(), Some("nvngx_dlss.dll"));
        assert_eq!(wanted("bin/x64/development/sl.interposer.dll"), None);
        assert_eq!(wanted("bin/x64/sl.imgui.dll"), None);
        assert_eq!(wanted("license.txt").as_deref(), Some("streamline.license.txt"));
        assert_eq!(wanted("bin/x64/nvngx_dlss.license.txt").as_deref(), Some("nvngx_dlss.license.txt"));
        assert_eq!(wanted("streamline-sdk/bin/x64/nvngx_dlssd.dll").as_deref(), Some("nvngx_dlssd.dll"));
        assert_eq!(wanted("bin/x64/development/nvngx_dlssd.dll"), None);
    }

    #[test]
    fn picks_the_xess_files() {
        assert_eq!(xess_wanted("XeSS_SDK_3.0.2/bin/libxess.dll"), Some(XESS_DLL));
        assert_eq!(xess_wanted("bin\\libxess.dll"), Some(XESS_DLL));
        assert_eq!(xess_wanted("LICENSE.txt"), Some("xess.license.txt"));
        assert_eq!(xess_wanted("XeSS_SDK_3.0.2/bin/libxess_fg.dll"), Some("libxess_fg.dll"));
        assert_eq!(xess_wanted("bin\\libxell.dll"), Some("libxell.dll"));
        assert_eq!(xess_wanted("XeSS_SDK_3.0.2/third-party-programs.txt"), Some("xess.third-party-programs.txt"));
        assert_eq!(xess_wanted("lib/libxess_fg.dll"), None);
        assert_eq!(xess_wanted("bin/libxess_dx11.dll"), None);
        assert_eq!(xess_wanted("samples/third/LICENSE.txt"), None);
    }

    #[test]
    fn xess_frames_need_both_files_whole() {
        let dir = std::env::temp_dir().join(format!("leila-xess-frames-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        fake_xess(&dir);
        assert!(xess_ready(&dir) && !xess_frames_ready(&dir));
        fake_xess_frames(&dir);
        assert!(xess_frames_ready(&dir));
        assert!(xess(&dir, true, &mut |_, _| false).is_ok());
        let right = crate::xess::size("libxell.dll").unwrap();
        for size in [0, right - 1, right + 1] {
            std::fs::File::create(dir.join("libxell.dll")).unwrap().set_len(size).unwrap();
            assert!(!xess_frames_ready(&dir), "{size}");
        }
        std::fs::File::create(dir.join("libxell.dll")).unwrap().set_len(right).unwrap();
        assert!(xess_frames_ready(&dir));
        std::fs::remove_file(dir.join("libxess_fg.dll")).unwrap();
        assert!(!xess_frames_ready(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ray_reconstruction_is_optional() {
        let dir = std::env::temp_dir().join(format!("leila-dlssd-{}", std::process::id()));
        fake_streamline(&dir);
        assert!(streamline_ready(&dir));
        assert!(!ray_reconstruction_ready(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrong_nvidia_files_are_fetched_again_but_not_on_every_start() {
        let dir = std::env::temp_dir().join(format!("leila-dlss-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(streamline_wanted(&dir));
        fake_streamline(&dir);
        assert!(streamline_ready(&dir) && !streamline_wanted(&dir));
        std::fs::write(dir.join("sl.common.dll"), b"").unwrap();
        assert!(!streamline_ready(&dir) && streamline_wanted(&dir));
        hold_off(&dir.join(STREAMLINE_TRIED), HOUR);
        assert!(!streamline_wanted(&dir));
        for text in ["older 99999999999".to_string(), STREAMLINE_TAG.to_string(), format!("{STREAMLINE_TAG} {}", now() - 1), format!("{STREAMLINE_TAG} {}", now() + 2 * DAY)] {
            std::fs::write(dir.join(STREAMLINE_TRIED), &text).unwrap();
            assert!(streamline_wanted(&dir), "{text}");
        }

        fake_streamline(&dir);
        let text = std::fs::read_to_string(dir.join(STREAMLINE_MARK)).unwrap();
        std::fs::write(dir.join(STREAMLINE_MARK), text.replace(STREAMLINE_TAG, "older")).unwrap();
        assert!(!streamline_ready(&dir), "files from another version");
        std::fs::remove_file(dir.join(STREAMLINE_MARK)).unwrap();
        for (name, bytes) in STREAMLINE_FILES {
            std::fs::File::create(dir.join(name)).unwrap().set_len(bytes).unwrap();
        }
        assert!(streamline_ready(&dir), "files from before the list existed are kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_download_waits_but_a_cancelled_one_does_not() {
        let dir = std::env::temp_dir().join(format!("leila-dlss-wait-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("mark");
        let left = || std::fs::read_to_string(&mark).ok().map(|t| t.split_once(' ').unwrap().1.parse::<u64>().unwrap() - now());
        let mut calls = 0;
        let cancelled = attempt(&mark, &mut |_, _| false, |_| Err(Miss::Failed("no answer".into())));
        assert_eq!((cancelled.unwrap_err().as_str(), left()), ("no answer", None));
        assert!(attempt(&mark, &mut |_, _| true, |_| Err(Miss::Failed("no answer".into()))).is_err());
        assert!(held_off(&mark) && left().unwrap() <= HOUR);
        assert!(attempt(&mark, &mut |_, _| true, |_| Err(Miss::Wrong("bad file".into()))).is_err());
        assert!(held_off(&mark) && left().unwrap() > HOUR);
        attempt(&mark, &mut |_, _| true, |report| {
            calls += 1;
            report(1, 2);
            Ok(())
        }).unwrap();
        assert_eq!((calls, mark.exists()), (1, false), "asking again ignores the wait and clears it");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ray_reconstruction_is_checked_by_itself() {
        let dir = std::env::temp_dir().join(format!("leila-ray-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(ray_reconstruction_wanted(&dir));
        std::fs::write(dir.join(RAY_RECONSTRUCTION_DLL), b"other").unwrap();
        assert!(ray_reconstruction_wanted(&dir) && dir.join(RAY_RECONSTRUCTION_MARK).is_file());
        hold_off(&dir.join(RAY_RECONSTRUCTION_TRIED), HOUR);
        assert!(!ray_reconstruction_wanted(&dir) && streamline_wanted(&dir));
        fake_ray_reconstruction(&dir);
        assert!(ray_reconstruction_ready(&dir));
        std::fs::write(dir.join(RAY_RECONSTRUCTION_DLL), b"longer").unwrap();
        assert!(!ray_reconstruction_ready(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_download_stops_when_the_player_cancels() {
        let bytes = vec![7u8; 300_000];
        let mut seen = 0;
        let all = receive(&mut bytes.as_slice(), 200_000, &mut |got| {
            seen = got;
            true
        });
        assert_eq!((all.unwrap().len(), seen), (200_000, 200_000));
        let mut calls = 0;
        let stopped = receive(&mut bytes.as_slice(), 200_000, &mut |_| {
            calls += 1;
            calls < 2
        });
        assert_eq!((stopped.unwrap_err().to_string().as_str(), calls), (STOPPED, 2));
        assert!(receive(&mut std::io::empty(), 10, &mut |_| true).unwrap_err().to_string().contains("Check your internet"));
    }

    #[test]
    fn keeps_only_the_expected_file() {
        let dir = std::env::temp_dir().join(format!("leila-genuine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (part, to) = (dir.join("x.dll.part"), dir.join("x.dll"));
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        std::fs::write(&part, b"abd").unwrap();
        assert!(keep_if_genuine(&part, &to, abc).is_err());
        assert!(!part.exists() && !to.exists());
        std::fs::write(&part, b"abc").unwrap();
        keep_if_genuine(&part, &to, abc).unwrap();
        assert!(!part.exists() && to.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore]
    fn downloads_ray_reconstruction() {
        let dir = std::path::PathBuf::from(std::env::var("LEILA_TEST_DIR").expect("LEILA_TEST_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut last = (0, 0);
        ray_reconstruction(&dir, &mut |got, total| {
            last = (got, total);
            true
        }).unwrap();
        assert!(ray_reconstruction_ready(&dir));
        println!("fetched {} of {} bytes", last.0, last.1);
    }

    #[test]
    #[ignore]
    fn downloads_streamline() {
        let dir = std::path::PathBuf::from(std::env::var("LEILA_TEST_DIR").expect("LEILA_TEST_DIR"));
        let mut last = (0, 0);
        streamline(&dir, &mut |got, total| {
            last = (got, total);
            true
        }).unwrap();
        assert!(streamline_ready(&dir));
        assert!(last.0 < 200 * 1024 * 1024);
        println!("fetched {} of {} bytes", last.0, last.1);
    }
}
