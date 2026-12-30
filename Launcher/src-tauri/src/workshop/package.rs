use super::catalog::{hex, sha, Entry, Kind, Origin};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;

pub const MARK: &str = ".leila-item";
const FILES_MAX: usize = 5000;
const UNPACKED_MAX: u64 = 1 << 30;
const PATH_MAX: usize = 160;
const OURS: &[&str] = &[
    "winmm.dll", "version.dll", "dinput.dll", "dinput8.dll", "dsound.dll", "dbghelp.dll", "winhttp.dll", "wininet.dll", "ws2_32.dll", "dwmapi.dll",
    "kernel32.dll", "kernelbase.dll", "ntdll.dll", "user32.dll", "gdi32.dll", "opengl32.dll", "vulkan-1.dll", "dcomp.dll", "dxil.dll", "dxcompiler.dll",
    "mfgunlocker.dll", "gameinput.dll", "gameinputredist.dll", "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll", "ucrtbase.dll", "rtx40mfg-ui.ini",
];
const OURS_FROM: &[&str] = &[
    "leila", "d3d", "dxgi", "sl.", "nvngx", "nvapi", "nvlowlatency", "nvcuda", "nvoptix", "libxe", "xess", "igdext", "amd_fidelityfx", "ffx_", "amdxc",
    "amdxn", "amd_ags", "atiadlxx", "xinput", "dstorage", "xaudio",
];
const PLAIN: &[&str] = &["readme", "license", "licence", "changelog", "changes", "credits", "install", "installation", "instructions"];
const UNUSED: &[&str] = &["md", "url", "pdf"];
const NEVER_PLACED: &[&str] = &["exe", "bat", "cmd", "ps1", "vbs", "lnk", "msi", "scr", "com", "reg"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Piece {
    pub from: String,
    pub to: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Package {
    pub entry: Entry,
    pub origin: Origin,
    pub pieces: Vec<Piece>,
}

impl Package {
    pub fn read(dir: &Path) -> Option<Package> {
        serde_json::from_slice(&std::fs::read(dir.join(MARK)).ok()?).ok()
    }

    pub fn write(&self, dir: &Path) -> Result<(), String> {
        let text = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(MARK), text).map_err(|e| e.to_string())
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn program(path: &str) -> bool {
    let name = path.to_ascii_lowercase();
    name.ends_with(".dll") || name.ends_with(".asi")
}

fn part_ok(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.starts_with(' ')
        && part != MARK
        && !part.chars().any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
        && !crate::paths::RESERVED.contains(&stem.as_str())
        && !["conin$", "conout$", "com¹", "com²", "com³", "lpt¹", "lpt²", "lpt³"].contains(&stem.as_str())
}

pub fn path_ok(path: &str) -> bool {
    path.chars().count() <= PATH_MAX && path.split('/').all(part_ok)
}

fn taken(path: &str) -> bool {
    let name = file_name(path).to_ascii_lowercase();
    OURS.contains(&name.as_str()) || (program(&name) && OURS_FROM.iter().any(|p| name.starts_with(p)))
}

fn write(from: &mut dyn Read, to: &Path, budget: &mut u64) -> Result<(u64, String), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut out = std::fs::File::create_new(to).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut size = 0;
    loop {
        let n = from.read(&mut buf).map_err(|e| format!("The ZIP file is damaged.\n{e}"))?;
        if n == 0 {
            break;
        }
        *budget = budget.checked_sub(n as u64).ok_or("The ZIP file is too large when it is unpacked.")?;
        hash.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        size += n as u64;
    }
    Ok((size, hex(&hash.finalize())))
}

pub fn unpack(zip: &Path, to: &Path) -> Result<Vec<Mark>, String> {
    let file = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "This is not a ZIP file, or it is damaged.")?;
    if zip.len() > FILES_MAX {
        return Err("The ZIP file holds too many files.".into());
    }
    let mut names = Vec::new();
    let mut files = HashSet::new();
    let mut folders = HashSet::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(|e| e.to_string())?;
        let raw = entry.name().replace('\\', "/");
        let name = raw.trim_end_matches('/');
        if entry.unix_mode().is_some_and(|m| !matches!(m & 0o170000, 0 | 0o040000 | 0o100000)) {
            return Err("The ZIP file has a link in it, so Leila does not open it.".into());
        }
        if entry.encrypted() {
            return Err("The ZIP file has a password, so Leila cannot open it.".into());
        }
        if !path_ok(name) {
            return Err("The ZIP file has an unsafe file name in it, so Leila does not open it.".into());
        }
        let key = name.to_lowercase();
        for (at, _) in key.match_indices('/') {
            folders.insert(key[..at].to_string());
        }
        if raw.ends_with('/') {
            folders.insert(key);
            continue;
        }
        total = total.saturating_add(entry.size());
        if total > UNPACKED_MAX {
            return Err("The ZIP file is too large when it is unpacked.".into());
        }
        if !files.insert(key) {
            return Err("The ZIP file has two files with the same name, so Leila does not open it.".into());
        }
        names.push((i, name.to_string()));
    }
    if files.iter().any(|f| folders.contains(f)) {
        return Err("The ZIP file has two files with the same name, so Leila does not open it.".into());
    }
    let mut budget = UNPACKED_MAX;
    let mut out = Vec::new();
    for (i, path) in names {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let time = entry.last_modified().map_or(0, crate::share::unix);
        let target = to.join(&path);
        let (size, sha256) = write(&mut entry, &target, &mut budget)?;
        if time > 315_619_200 {
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&target) {
                let _ = f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(time));
            }
        }
        out.push(Mark { path, size, sha256 });
    }
    if out.is_empty() {
        return Err("The ZIP file is empty.".into());
    }
    Ok(out)
}

pub fn single(from: &Path, name: &str, to: &Path) -> Result<Vec<Mark>, String> {
    if !path_ok(name) || name.contains('/') {
        return Err("Leila cannot use a file with this name.".into());
    }
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    crate::paths::copy_file(from, &to.join(name))?;
    let size = std::fs::metadata(to.join(name)).map_err(|e| e.to_string())?.len();
    Ok(vec![Mark { path: name.into(), size, sha256: sha(&to.join(name)).map_err(|e| e.to_string())? }])
}

fn unused(path: &str) -> bool {
    let name = file_name(path).to_ascii_lowercase();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    let mac = path.to_ascii_lowercase().split('/').any(|p| p == "__macosx") || name.starts_with("._");
    let text = !path.contains('/') && ["", "txt", "rtf"].contains(&ext) && PLAIN.iter().any(|p| stem.starts_with(p));
    let extra = !path.contains('/') && UNUSED.contains(&ext) || NEVER_PLACED.contains(&ext);
    mac || text || extra || [".ds_store", "desktop.ini", "thumbs.db"].contains(&name.as_str())
}

pub fn pieces(files: &[Mark]) -> Result<Vec<Piece>, String> {
    if let Some(bad) = files.iter().find(|f| taken(&f.path)) {
        return Err(format!("It holds {}, a file that belongs to Leila, Windows or your graphics driver. Leila does not add it.", file_name(&bad.path)));
    }
    let real = |f: &&Mark| !f.path.to_ascii_lowercase().split('/').any(|p| p == "__macosx") && !file_name(&f.path).starts_with("._");
    let depth = |p: &str| p.matches('/').count();
    let programs: Vec<&Mark> = files.iter().filter(real).filter(|f| program(&f.path)).collect();
    let mut root = "";
    if let Some(top) = programs.iter().map(|f| depth(&f.path)).min() {
        let folders: HashSet<&str> =
            programs.iter().filter(|f| depth(&f.path) == top).map(|f| f.path.rsplit_once('/').map_or("", |(d, _)| d)).collect();
        if folders.len() > 1 {
            return Err("It holds more than one mod in separate folders. Add them one by one.".into());
        }
        root = folders.into_iter().next().unwrap_or("");
    }
    let mut out = Vec::new();
    for f in files {
        let to = if root.is_empty() { Some(f.path.as_str()) } else { f.path.strip_prefix(root).and_then(|r| r.strip_prefix('/')) };
        let Some(to) = to.filter(|t| !unused(t)) else { continue };
        out.push(Piece { from: f.path.clone(), to: to.into(), size: f.size, sha256: f.sha256.clone() });
    }
    if out.is_empty() { Err("Leila found no mod in it.".into()) } else { Ok(out) }
}

const VISE_FOLDERS: &[&str] = &["plugins", "scripts", "packages", "mods", "profiles"];

pub fn vise_pieces(files: &[Mark]) -> Result<Vec<Piece>, String> {
    if let Some(bad) = files.iter().find(|f| taken(&f.path)) {
        return Err(format!("It holds {}, a file that belongs to Leila, Windows or your graphics driver. Leila does not add it.", file_name(&bad.path)));
    }
    let known = |path: &str| match path.split_once('/') {
        Some((top, _)) => VISE_FOLDERS.contains(&top.to_ascii_lowercase().as_str()),
        None => true,
    };
    let top = files.first().and_then(|f| f.path.split_once('/')).map(|(top, _)| format!("{top}/"));
    let root = top.filter(|t| !known(t) && files.iter().all(|f| f.path.starts_with(t.as_str()))).unwrap_or_default();
    let inside = files.iter().filter_map(|f| Some((f, f.path.strip_prefix(root.as_str())?)));
    let out: Vec<Piece> = inside
        .filter(|(_, to)| known(to) && !unused(to))
        .map(|(f, to)| Piece { from: f.path.clone(), to: to.into(), size: f.size, sha256: f.sha256.clone() })
        .collect();
    if out.is_empty() { Err("Leila found no mod in it.".into()) } else { Ok(out) }
}

pub fn has_programs(files: &[Mark]) -> bool {
    files.iter().any(|f| program(&f.path) && !unused(&f.path))
}

pub fn prepare(entry: &Entry, origin: Origin, file: &Path, name: &str, to: &Path) -> Result<Package, String> {
    if to.exists() {
        std::fs::remove_dir_all(to).map_err(|e| e.to_string())?;
    }
    let files = if super::catalog::extension(name) == "zip" { unpack(file, to)? } else { single(file, name, to)? };
    let mut entry = entry.clone();
    if origin == Origin::Mine {
        entry.kind = if has_programs(&files) { Kind::Mod } else { Kind::Save };
    }
    let pieces = match entry.kind.loads() {
        true if entry.vise() => vise_pieces(&files)?,
        true => pieces(&files)?,
        false => Vec::new(),
    };
    let package = Package { entry, origin, pieces };
    package.write(to)?;
    Ok(package)
}
