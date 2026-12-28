use crate::{config::Config, engine, launch, system};
use serde::Serialize;
use std::path::{Path, PathBuf};
use winreg::{
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
    RegKey,
};

const DLL: &str = "nvngx_latewarp.dll";
const FINALS: &str = r"steamapps\common\THE FINALS\Engine\Plugins\Runtime\Nvidia\StreamlineCore\Binaries\ThirdParty\Win64\nvngx_latewarp.dll";
const SUPPORTED: &str = "4cd075c1602458f731480db39c8c84965fb15c36e77c5ecc3304a6c199a893d2";

fn steam_library(root: &Path) -> Option<PathBuf> {
    use std::io::Read;
    let default = root.join(FINALS);
    if default.is_file() {
        return Some(default);
    }
    let file = std::fs::File::open(root.join(r"steamapps\libraryfolders.vdf")).ok()?;
    let mut vdf = String::new();
    file.take(1024 * 1024).read_to_string(&mut vdf).ok()?;
    let path = regex::Regex::new(r#"(?im)^\s*"path"\s+"([^"]+)""#).unwrap();
    let found = path
        .captures_iter(&vdf)
        .map(|c| PathBuf::from(c[1].replace(r"\\", r"\")))
        .filter(|p| p.is_absolute())
        .map(|p| p.join(FINALS))
        .find(|p| p.is_file());
    found
}

fn steam() -> Option<PathBuf> {
    let roots = [
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Valve\Steam")
            .ok()
            .and_then(|k| k.get_value::<String, _>("SteamPath").ok())
            .map(PathBuf::from),
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(r"Software\WOW6432Node\Valve\Steam")
            .ok()
            .and_then(|k| k.get_value::<String, _>("InstallPath").ok())
            .map(PathBuf::from),
        std::env::var_os("ProgramFiles(x86)").map(|d| PathBuf::from(d).join("Steam")),
    ];
    roots.into_iter().flatten().filter(|p| p.is_absolute()).find_map(|p| steam_library(&p))
}

pub fn chosen(cfg: &Config) -> Option<PathBuf> {
    cfg.warp_file.clone().filter(|p| known(p))
}

fn explicit(cfg: &Config) -> Option<PathBuf> {
    chosen(cfg).or_else(|| std::env::var_os("LEILA_FRAMEWARP_DLL").filter(|p| !p.is_empty()).map(PathBuf::from))
}

fn known(file: &Path) -> bool {
    crate::update::sha256(file).is_ok_and(|h| h == SUPPORTED)
}

fn file(cfg: &Config, specs: &system::Specs, preparing: bool) -> Option<PathBuf> {
    let engine = engine::dir(&cfg.install_dir);
    let model = if (preparing && launch::wants_dlss(cfg, specs)) || launch::upscaler(cfg, specs) == "dlss" {
        cfg.nvidia_dir()
    } else {
        engine.join("dlss")
    };
    explicit(cfg).map(|p| engine.join(p)).or_else(|| Some(model.join(DLL)).filter(|p| p.is_file())).or_else(steam)
}

pub fn ready(cfg: &Config, specs: &system::Specs, preparing: bool) -> bool {
    file(cfg, specs, preparing).is_some_and(|p| known(&p))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    file: Option<String>,
    good: bool,
    chosen: bool,
}

pub fn found(cfg: &Config, specs: &system::Specs) -> Found {
    let file = file(cfg, specs, true).filter(|p| p.is_file());
    Found { good: file.as_deref().is_some_and(known), chosen: chosen(cfg).is_some(), file: file.map(|p| p.to_string_lossy().into_owned()) }
}

pub fn check(file: &Path) -> Result<(), String> {
    if !file.is_absolute() || !file.is_file() {
        return Err("This file is not there any more. Choose it again.".into());
    }
    if !known(file) {
        return Err(format!("This is not the file Leila can use. Choose {DLL} from THE FINALS, in a version Leila knows."));
    }
    if !signed(file) {
        return Err("Windows could not confirm NVIDIA's signature on this file, so Leila does not use it.".into());
    }
    Ok(())
}

fn signed(file: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::Security::WinTrust::*;
    let name: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut about = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(name.as_ptr()),
        hFile: HANDLE::default(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    data.Anonymous.pFile = &mut about;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let nobody = HWND(-1isize as *mut _);
    unsafe {
        let result = WinVerifyTrust(nobody, &mut action, &mut data as *mut _ as *mut _);
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(nobody, &mut action, &mut data as *mut _ as *mut _);
        result == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strange_file_is_refused_and_a_signature_is_checked() {
        let file = std::env::temp_dir().join(format!("leila-warp-{}.dll", std::process::id()));
        assert!(check(&file).unwrap_err().contains("not there"));
        std::fs::write(&file, b"nothing").unwrap();
        assert!(check(&file).unwrap_err().contains("not the file"));
        assert!(!signed(&file));
        std::fs::remove_file(&file).unwrap();
        assert!(check(Path::new(DLL)).is_err());
    }

    #[test]
    fn steam_secondary_library_and_default_precedence() {
        let root = std::env::temp_dir().join(format!("leila-steam-{}", std::process::id()));
        let library = root.join("other library");
        let primary = root.join(FINALS);
        let other = library.join(FINALS);
        for p in [&primary, &other] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        }
        let vdf = format!("\"libraryfolders\"\n{{\n\"0\"\n{{\n\t\"path\"\t{:?}\n}}\n}}", library);
        std::fs::write(root.join(r"steamapps\libraryfolders.vdf"), vdf).unwrap();
        assert_eq!(steam_library(&root), None);
        std::fs::write(&other, []).unwrap();
        assert_eq!(steam_library(&root), Some(other));
        std::fs::write(&primary, []).unwrap();
        assert_eq!(steam_library(&root), Some(primary));
        std::fs::remove_dir_all(root).unwrap();
    }
}
