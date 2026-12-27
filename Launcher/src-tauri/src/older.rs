use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Downloads, SHFileOperationW, SHGetKnownFolderPath, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, FO_DELETE, KF_FLAG_DEFAULT, SHFILEOPSTRUCTW,
};

const PRODUCT: &str = "Leila";
const COMPANY: &str = "tshado";
const NOT_ON_DISK: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

type Version = (u32, u32, u32);

fn version(text: &str) -> Option<Version> {
    let mut parts = text.trim().split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn is_older(file: (Version, u32), mine: (Version, u32)) -> bool {
    file.0 < mine.0 || (file.0 == mine.0 && file.1 < mine.1)
}

fn built(path: &Path) -> Option<u32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut four = [0u8; 4];
    file.seek(SeekFrom::Start(0x3c)).ok()?;
    file.read_exact(&mut four).ok()?;
    let header = u64::from(u32::from_le_bytes(four));
    file.seek(SeekFrom::Start(header)).ok()?;
    file.read_exact(&mut four).ok()?;
    if four != *b"PE\0\0" {
        return None;
    }
    file.seek(SeekFrom::Start(header + 8)).ok()?;
    file.read_exact(&mut four).ok()?;
    Some(u32::from_le_bytes(four))
}

fn words(block: &[u8], key: &str) -> Option<String> {
    let mut at = std::ptr::null_mut();
    let mut len = 0u32;
    let found = unsafe { VerQueryValueW(block.as_ptr().cast(), &HSTRING::from(key), &mut at, &mut len) };
    if !found.as_bool() || at.is_null() || len == 0 {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(at.cast::<u16>(), len as usize) };
    Some(String::from_utf16_lossy(text).trim_end_matches('\0').to_string())
}

fn leila(path: &Path) -> Option<(Version, u32)> {
    let name = HSTRING::from(path.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(&name, None) };
    if size == 0 {
        return None;
    }
    let mut block = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&name, None, size, block.as_mut_ptr().cast()) }.ok()?;
    let mut at = std::ptr::null_mut();
    let mut len = 0u32;
    let found = unsafe { VerQueryValueW(block.as_ptr().cast(), &HSTRING::from("\\VarFileInfo\\Translation"), &mut at, &mut len) };
    if !found.as_bool() || at.is_null() || len < 4 {
        return None;
    }
    let [language, page] = unsafe { at.cast::<[u16; 2]>().read_unaligned() };
    let get = |key: &str| words(&block, &format!("\\StringFileInfo\\{language:04x}{page:04x}\\{key}"));
    if get("ProductName")? != PRODUCT || get("CompanyName")? != COMPANY {
        return None;
    }
    Some((version(&get("ProductVersion")?)?, built(path)?))
}

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(text.as_wide()));
        CoTaskMemFree(Some(text.0 as *const _));
        Some(path)
    }
}

fn find() -> Vec<PathBuf> {
    let Some(own) = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok()) else { return Vec::new() };
    let Some(mine) = leila(&own) else { return Vec::new() };
    let mut found = Vec::new();
    let mut seen = vec![own.clone()];
    for folder in [own.parent().map(Path::to_path_buf), known(&FOLDERID_Desktop), known(&FOLDERID_Downloads)].into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(folder) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if !meta.is_file() || meta.file_attributes() & NOT_ON_DISK != 0 {
                continue;
            }
            let Ok(real) = std::fs::canonicalize(&path) else { continue };
            if seen.contains(&real) {
                continue;
            }
            seen.push(real);
            if leila(&path).is_some_and(|file| is_older(file, mine)) {
                found.push(path);
            }
        }
    }
    found
}

fn recycle(path: &Path) -> bool {
    let plain = path.to_string_lossy();
    let path = plain.strip_prefix(r"\\?\").map_or_else(|| path.to_path_buf(), PathBuf::from);
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut job = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut job) == 0 && !job.fAnyOperationsAborted.as_bool() && !path.exists() }
}

pub fn remove() -> usize {
    if crate::config::CHANNEL != "release" {
        return 0;
    }
    std::thread::spawn(|| {
        let ready = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let gone = find().iter().filter(|p| recycle(p)).count();
        if ready {
            unsafe { CoUninitialize() };
        }
        gone
    })
    .join()
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_older_versions_count() {
        let mine = ((2, 4, 0), 100);
        assert!(is_older(((2, 3, 0), 900), mine));
        assert!(is_older(((1, 9, 9), 0), mine));
        assert!(is_older(((2, 4, 0), 99), mine));
        assert!(!is_older(((2, 4, 0), 100), mine));
        assert!(!is_older(((2, 4, 0), 101), mine));
        assert!(!is_older(((2, 10, 0), 1), mine));
        assert_eq!(version("2.10.0"), Some((2, 10, 0)));
        assert_eq!(version("two"), None);
    }

    #[test]
    fn a_file_without_our_name_is_never_ours() {
        let dir = std::env::temp_dir().join(format!("leila-older-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Leila v1.exe");
        std::fs::write(&file, b"MZ not a program").unwrap();
        assert!(leila(&file).is_none());
        assert!(leila(&Path::new(&std::env::var("SystemRoot").unwrap()).join("explorer.exe")).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
