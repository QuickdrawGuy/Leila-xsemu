use crate::update::sha256;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use ureq::ResponseExt;

pub const STREAMLINE_TAG: &str = "v2.14.16";
pub const MFG_UNLOCKER_VERSION: &str = "v1.7.2";
pub const MFG_UNLOCKER_DLL: &str = "MFGUnlocker.dll";
const MFG_UNLOCKER_ZIP_SHA256: &str = "e002d624e3e7ba5cedab7211043c096fe8f555c30ff43500235a0686c7893f22";
const MFG_UNLOCKER_DLL_SHA256: &str = "a9b1c01727fa72763bef8f604e44ec165ce1c98272de00719572b766a11cf28f";
pub const STREAMLINE_FILES: [&str; 8] = [
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
    "nvngx_dlss.dll",
    "nvngx_dlssg.dll",
];
pub const VC_REDIST: &str = "https://aka.ms/vs/17/release/vc_redist.x64.exe";

const CHUNK: u64 = 4 * 1024 * 1024;

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("Leila")
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .into()
}

struct Remote<'a> {
    agent: ureq::Agent,
    url: String,
    len: u64,
    pos: u64,
    buf_start: u64,
    buf: Vec<u8>,
    fetched: u64,
    progress: &'a mut dyn FnMut(u64),
}

impl<'a> Remote<'a> {
    fn open(url: &str, progress: &'a mut dyn FnMut(u64)) -> Result<Remote<'a>, String> {
        let agent = agent();
        let head = agent.head(url).call().map_err(|e| e.to_string())?;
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
            .map_err(std::io::Error::other)?;
        let mut data = Vec::with_capacity((end - self.pos + 1) as usize);
        response.body_mut().as_reader().read_to_end(&mut data)?;
        self.buf_start = self.pos;
        self.fetched += data.len() as u64;
        (self.progress)(self.fetched);
        self.buf = data;
        Ok(())
    }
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
    if in_bin && (STREAMLINE_FILES.contains(&file.as_str()) || (file.contains("license") && file.ends_with(".txt"))) {
        return Some(file);
    }
    if file == "license.txt" && lower.matches('/').count() <= 1 {
        return Some("streamline.license.txt".into());
    }
    None
}

pub fn streamline(into: &Path, report: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
    let url = format!("https://github.com/NVIDIA-RTX/Streamline/releases/download/{STREAMLINE_TAG}/streamline-sdk-{STREAMLINE_TAG}.zip");
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    let total = std::cell::Cell::new(0u64);
    let mut seen = |fetched: u64| report(fetched, total.get().max(fetched));
    let remote = Remote::open(&url, &mut seen)?;
    let mut archive = zip::ZipArchive::new(remote).map_err(|e| e.to_string())?;
    let mut picks = Vec::new();
    let mut size = 0u64;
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
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        drop(out);
        std::fs::rename(&part, into.join(&target)).map_err(|e| e.to_string())?;
    }
    if !into.join("sl.interposer.dll").is_file() {
        return Err("NVIDIA's archive did not have the DLSS files".into());
    }
    Ok(())
}

pub fn streamline_ready(dir: &Path) -> bool {
    STREAMLINE_FILES.iter().all(|f| dir.join(f).is_file())
}

pub fn mfg_unlocker_ready(dir: &Path) -> Option<PathBuf> {
    let dll = dir.join(MFG_UNLOCKER_DLL);
    sha256(&dll).ok().filter(|h| h == MFG_UNLOCKER_DLL_SHA256).map(|_| dll)
}

pub fn mfg_unlocker(dir: &Path, report: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, String> {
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

pub fn file(url: &str, to: &Path, report: &mut dyn FnMut(u64, u64)) -> Result<(), String> {
    let mut response = agent().get(url).call().map_err(|e| e.to_string())?;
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
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        report(got, total.max(got));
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
    }

    #[test]
    #[ignore]
    fn downloads_streamline() {
        let dir = std::path::PathBuf::from(std::env::var("LEILA_TEST_DIR").expect("LEILA_TEST_DIR"));
        let mut last = (0, 0);
        streamline(&dir, &mut |got, total| last = (got, total)).unwrap();
        assert!(streamline_ready(&dir));
        assert!(last.0 < 200 * 1024 * 1024);
        println!("fetched {} of {} bytes", last.0, last.1);
    }
}
