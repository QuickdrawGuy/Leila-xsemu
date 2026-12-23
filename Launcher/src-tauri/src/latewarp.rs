use crate::{config::Config, engine, launch, system};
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

pub fn explicit() -> Option<PathBuf> {
    std::env::var_os("LEILA_FRAMEWARP_DLL").filter(|p| !p.is_empty()).map(PathBuf::from)
}

pub fn ready(cfg: &Config, specs: &system::Specs, preparing: bool) -> bool {
    let engine = engine::dir(&cfg.install_dir);
    let model = if (preparing && launch::wants_dlss(cfg, specs)) || launch::upscaler(cfg, specs) == "dlss" {
        cfg.nvidia_dir()
    } else {
        engine.join("dlss")
    };
    let path =
        explicit().map(|p| engine.join(p)).or_else(|| Some(model.join(DLL)).filter(|p| p.is_file())).or_else(steam);
    path.and_then(|p| crate::update::sha256(&p).ok()).is_some_and(|h| h == SUPPORTED)
}

#[cfg(test)]
mod tests {
    use super::*;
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
