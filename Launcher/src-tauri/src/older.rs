use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use windows::core::{GUID, HSTRING, PCWSTR};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetFileVersionInfoSizeW, GetFileVersionInfoW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, VerQueryValueW};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Downloads, SHFileOperationW, SHGetKnownFolderPath, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, FO_DELETE, KF_FLAG_DEFAULT, SHFILEOPSTRUCTW,
};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

const PRODUCT: &str = "Leila";
const COMPANY: &str = "tshado";
const NOT_ON_DISK: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

const FIXED_DRIVE: u32 = 3;
const FIRST_BUILD: u32 = 1_760_000_000;
const DAY: u64 = 86_400;

type Version = (u32, u32, u32);
type Leila = (Version, Option<u32>);

fn version(text: &str) -> Option<Version> {
    let mut parts = text.trim().split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

fn is_older(file: Leila, mine: Leila) -> bool {
    file.0 < mine.0 || (file.0 == mine.0 && matches!((file.1, mine.1), (Some(a), Some(b)) if a < b))
}

fn believable(stamp: u32) -> Option<u32> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    (stamp > FIRST_BUILD && u64::from(stamp) < now + DAY).then_some(stamp)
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
    believable(u32::from_le_bytes(four))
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

fn leila(path: &Path) -> Option<Leila> {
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
    Some((version(&get("ProductVersion")?)?, built(path)))
}

fn known(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(text.as_wide()));
        CoTaskMemFree(Some(text.0 as *const _));
        Some(path)
    }
}

fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => text.strip_prefix(r"\\?\").map_or_else(|| path.to_path_buf(), PathBuf::from),
    }
}

fn older_in(folders: &[PathBuf], own: &Path, mine: Leila, look: impl Fn(&Path) -> Option<Leila>) -> Vec<(PathBuf, Version)> {
    let mut found = Vec::new();
    let mut seen = vec![own.to_path_buf()];
    for folder in folders {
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
            if let Some(file) = look(&path).filter(|file| is_older(*file, mine)) {
                found.push((plain(&path), file.0));
            }
        }
    }
    found
}

fn stays(own: &Path, short_lived: &[PathBuf]) -> bool {
    !short_lived.iter().filter_map(|d| std::fs::canonicalize(d).ok()).any(|d| own.starts_with(d))
}

fn find() -> Vec<(PathBuf, Version)> {
    let Some(own) = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok()) else { return Vec::new() };
    let short_lived: Vec<PathBuf> = [Some(std::env::temp_dir()), std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Temp")), std::env::var_os("SystemRoot").map(|d| Path::new(&d).join("Temp"))].into_iter().flatten().collect();
    if !stays(&own, &short_lived) || own.to_string_lossy().starts_with(r"\\?\UNC\") {
        return Vec::new();
    }
    let Some(mine) = leila(&own) else { return Vec::new() };
    let folders: Vec<PathBuf> = [own.parent().map(Path::to_path_buf), known(&FOLDERID_Desktop), known(&FOLDERID_Downloads)].into_iter().flatten().collect();
    older_in(&folders, &own, mine, leila)
}

fn free(path: &Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(path).is_ok()
}

fn volume(path: &Path) -> Option<(u32, String)> {
    let mut root = [0u16; 512];
    unsafe { GetVolumePathNameW(&HSTRING::from(path.as_os_str()), &mut root) }.ok()?;
    let root = PCWSTR(root.as_ptr());
    let kind = unsafe { GetDriveTypeW(root) };
    let mut name = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(root, &mut name) }.ok()?;
    let name = String::from_utf16_lossy(&name);
    let id = name.split_once('{')?.1.split_once('}')?.0;
    Some((kind, format!("{{{id}}}")))
}

fn has_a_bin(path: &Path) -> bool {
    let Some((FIXED_DRIVE, id)) = volume(path) else { return false };
    let policy = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let forbidden = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().any(|root| {
        RegKey::predef(root).open_subkey(policy).and_then(|k| k.get_value::<u32, _>("NoRecycleFiles")).is_ok_and(|v| v != 0)
    });
    let bin = RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{id}"));
    let set = |name: &str| bin.as_ref().ok().and_then(|k| k.get_value::<u32, _>(name).ok());
    let size = std::fs::metadata(path).map_or(u64::MAX, |m| m.len());
    !forbidden && set("NukeOnDelete").unwrap_or(0) == 0 && set("MaxCapacity").is_none_or(|mb| size < u64::from(mb) << 20)
}

fn recycle(path: &Path) -> bool {
    if !free(path) || !has_a_bin(path) {
        return false;
    }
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
        let logs = crate::config::Config::load().logs_dir();
        let mut gone = 0;
        for (path, (a, b, c)) in find() {
            let done = recycle(&path);
            gone += usize::from(done);
            let what = if done { "moved to the Recycle Bin" } else { "left where it is" };
            crate::journal::note(&logs, &format!("older launcher {a}.{b}.{c} {what}: {}", path.display()));
        }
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

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leila-older-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_older_versions_count() {
        let at = |v, t| (v, Some(t));
        let mine = at((2, 4, 0), 100);
        assert!(is_older(at((2, 3, 0), 900), mine));
        assert!(is_older(((1, 9, 9), None), mine));
        assert!(is_older(at((2, 4, 0), 99), mine));
        assert!(!is_older(at((2, 4, 0), 100), mine));
        assert!(!is_older(at((2, 4, 0), 101), mine));
        assert!(!is_older(at((2, 10, 0), 1), mine));
        assert!(!is_older(((2, 4, 0), None), mine) && !is_older(at((2, 4, 0), 99), ((2, 4, 0), None)));
        assert_eq!(version("2.10.0"), Some((2, 10, 0)));
        assert_eq!(version("two"), None);
        assert_eq!(version("2.5.0-beta"), None);
        assert_eq!(version(""), None);
    }

    #[test]
    fn a_made_up_build_time_is_not_trusted() {
        assert_eq!(believable(0), None);
        assert_eq!(believable(0x4a5b_6c7d), None);
        assert_eq!(believable(0xf312_8841), None);
        assert_eq!(believable(FIRST_BUILD + 1), Some(FIRST_BUILD + 1));
    }

    #[test]
    fn a_file_without_our_name_is_never_ours() {
        let dir = folder("name");
        let file = dir.join("Leila v1.exe");
        std::fs::write(&file, b"MZ not a program").unwrap();
        assert!(leila(&file).is_none());
        assert!(leila(&Path::new(&std::env::var("SystemRoot").unwrap()).join("explorer.exe")).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_older_programs_right_in_the_folders_are_found() {
        let dir = folder("found");
        let sub = dir.join("backup.exe");
        std::fs::create_dir_all(&sub).unwrap();
        for name in ["Leila.exe", "Leila 2.3.EXE", "Leila 2.6.exe", "Same.exe", "Other.exe", "Leila 2.3.zip"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        std::fs::write(sub.join("Leila 2.3.exe"), "deeper").unwrap();
        let own = std::fs::canonicalize(dir.join("Leila.exe")).unwrap();
        let look = |p: &Path| match p.file_name().unwrap().to_str().unwrap() {
            "Other.exe" => None,
            "Leila 2.6.exe" => Some(((2, 6, 0), None)),
            "Same.exe" => Some(((2, 5, 0), None)),
            _ => Some(((2, 3, 0), None)),
        };
        let twice = [dir.clone(), std::fs::canonicalize(&dir).unwrap(), dir.join("not there")];
        let found = older_in(&twice, &own, ((2, 5, 0), Some(5)), look);
        assert_eq!(found, [(dir.join("Leila 2.3.EXE"), (2, 3, 0))]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_launcher_that_will_vanish_itself_removes_nothing() {
        let dir = folder("temp");
        let own = std::fs::canonicalize(&dir).unwrap().join("Leila.exe");
        assert!(!stays(&own, &[dir.clone()]));
        assert!(stays(&own, &[dir.join("other"), std::env::var_os("SystemRoot").unwrap().into()]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_in_use_or_locked_is_left_alone() {
        let dir = folder("busy");
        let file = dir.join("Leila.exe");
        std::fs::write(&file, b"x").unwrap();
        assert!(free(&file));
        assert!(!free(&std::env::current_exe().unwrap()));
        let mut rights = std::fs::metadata(&file).unwrap().permissions();
        rights.set_readonly(true);
        std::fs::set_permissions(&file, rights).unwrap();
        assert!(!free(&file) && !recycle(&file) && file.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plain_paths_for_windows() {
        assert_eq!(plain(Path::new(r"\\?\C:\Games\Leila.exe")), Path::new(r"C:\Games\Leila.exe"));
        assert_eq!(plain(Path::new(r"\\?\UNC\nas\games\Leila.exe")), Path::new(r"\\nas\games\Leila.exe"));
        assert_eq!(plain(Path::new(r"D:\Leila.exe")), Path::new(r"D:\Leila.exe"));
        assert!(!has_a_bin(Path::new(r"\\nas\games\Leila.exe")));
        let system = volume(Path::new(&std::env::var("SystemRoot").unwrap())).unwrap();
        assert!(system.0 == FIXED_DRIVE && system.1.len() == 38);
    }

    #[test]
    #[ignore = "puts a small file into the Recycle Bin"]
    fn an_old_file_goes_to_the_bin_and_is_not_deleted() {
        let dir = folder("bin");
        let file = dir.join(format!("leila-older-test-{}.exe", std::process::id()));
        std::fs::write(&file, b"a small test file").unwrap();
        if has_a_bin(&file) {
            assert!(recycle(&file));
            assert!(!file.exists());
        } else {
            assert!(!recycle(&file) && file.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
