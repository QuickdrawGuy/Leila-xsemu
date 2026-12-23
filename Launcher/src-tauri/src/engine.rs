use std::path::{Path, PathBuf};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/engine_files.rs"));
}

const MARK: &str = "engine.txt";
const CHANNEL_MARK: &str = "channel.txt";
pub const REMOVED: &str = "One of Leila's files is missing. Your antivirus may have blocked it. Allow Leila's folder there, then try again.";

pub fn bundled() -> bool {
    embedded::FILES.iter().any(|(name, _)| *name == "leila.exe")
}

fn line(text: &str, index: usize) -> Option<String> {
    text.lines().nth(index).map(|l| l.trim().to_string()).filter(|l| !l.is_empty())
}

fn embedded_text() -> Option<String> {
    embedded::FILES.iter().find(|(name, _)| *name == MARK).map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
}

pub fn version() -> Option<String> {
    line(&embedded_text()?, 1)
}

pub fn build() -> String {
    version().map(|v| safe_name(&v)).unwrap_or_else(|| "none".into())
}

pub fn cache_build() -> String {
    embedded_text().and_then(|t| line(&t, 2)).map(|v| safe_name(&v)).unwrap_or_else(build)
}

fn safe_name(v: &str) -> String {
    v.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '-' }).collect()
}

pub fn dir(install: &Path) -> PathBuf {
    crate::paths::engine_dir(install, &build())
}

pub fn exe(install: &Path) -> PathBuf {
    dir(install).join("leila.exe")
}

pub fn fsr_dir(install: &Path) -> PathBuf {
    dir(install).join("amd")
}

pub fn legacy_dir(install: &Path) -> PathBuf {
    install.join("engine")
}

pub fn fsr_regeneration_ready(install: &Path) -> bool {
    ["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_denoiser_dx12.dll"].iter().all(|dll| {
        fsr_dir(install).join(dll).is_file() || embedded::FILES.iter().any(|(name, _)| name.eq_ignore_ascii_case(&format!("amd/{dll}")))
    })
}

fn complete(root: &Path) -> bool {
    std::fs::read_to_string(root.join(MARK)).ok().and_then(|t| line(&t, 1)) == version()
        && embedded::FILES.iter().all(|(name, bytes)| std::fs::metadata(root.join(name)).is_ok_and(|m| m.len() == bytes.len() as u64))
}

fn undamaged(root: &Path) -> bool {
    embedded::FILES.iter().all(|(name, bytes)| std::fs::read(root.join(name)).is_ok_and(|found| found.as_slice() == *bytes))
}

pub fn ready(install: &Path) -> bool {
    bundled() && complete(&dir(install))
}

fn engines(install: &Path) -> PathBuf {
    dir(install).parent().map(Path::to_path_buf).unwrap_or_else(|| install.join("engines"))
}

pub fn owner(install: &Path) -> Option<String> {
    let mark = |root: &Path| std::fs::read_to_string(root.join(CHANNEL_MARK)).ok().map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    if let Some(m) = mark(&engines(install)) {
        return Some(m);
    }
    let legacy = legacy_dir(install);
    if !legacy.join(MARK).is_file() && !legacy.join("leila.exe").is_file() {
        return None;
    }
    Some(mark(&legacy).unwrap_or_else(|| "release".into()))
}

pub fn check_owner(install: &Path, channel: &str) -> Result<(), String> {
    match owner(install) {
        Some(other) if other != channel => {
            let whose = if other == "release" { "your official Leila install".to_string() } else { format!("the Leila {other} launcher") };
            Err(format!(
                "The game engine in {} belongs to {whose}. {} does not write over it. Choose another install folder in Settings > Advanced > Folders.",
                install.display(),
                crate::config::PRODUCT
            ))
        }
        _ => Ok(()),
    }
}

fn write_set(root: &Path) -> Result<(), String> {
    for (name, bytes) in embedded::FILES {
        if *name == MARK {
            continue;
        }
        let to = root.join(name);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&to, bytes).map_err(|e| format!("could not write {}: {e}", to.display()))?;
    }
    const GAME_ICON: &[u8] = include_bytes!("../icons/game.ico");
    std::fs::write(root.join("leila.ico"), GAME_ICON).map_err(|e| e.to_string())?;
    std::fs::write(root.join("RTX40MFG-UI.ini"), "[Overlay]\r\nFirstLaunchMenuShown=1\r\n").map_err(|e| e.to_string())?;
    if let Some((_, bytes)) = embedded::FILES.iter().find(|(n, _)| *n == MARK) {
        std::fs::write(root.join(MARK), bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn unpack(install: &Path) -> Result<bool, String> {
    check_owner(install, crate::config::CHANNEL)?;
    if !bundled() {
        return Err("This copy of Leila has no game engine inside it. Download Leila again.".into());
    }
    let container = engines(install);
    std::fs::create_dir_all(&container).map_err(|e| e.to_string())?;
    std::fs::write(container.join(CHANNEL_MARK), crate::config::CHANNEL).map_err(|e| e.to_string())?;
    if ready(install) && (crate::paths::has_started(install, &build()) || undamaged(&dir(install))) {
        return Ok(false);
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let staging = install.join(format!(".engine-unpack-{}-{stamp:x}", std::process::id()));
    if let Err(e) = write_set(&staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let installed = crate::paths::install_engine(install, &build(), &staging);
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    installed?;
    if ready(install) { Ok(true) } else { Err(REMOVED.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_name_is_a_plain_folder_name() {
        assert_eq!(safe_name("engine-1-0a1b2c3d"), "engine-1-0a1b2c3d");
        assert_eq!(safe_name("a/b\\c:d e"), "a-b-c-d-e");
    }

    #[test]
    fn every_build_has_its_own_engine_folder() {
        let install = Path::new(r"D:\Games\Leila");
        assert_eq!(dir(install).parent(), Some(install.join("engines").as_path()));
        assert_ne!(dir(install), legacy_dir(install));
        assert_eq!(exe(install).parent(), Some(dir(install).as_path()));
    }

    #[test]
    fn never_unpacks_over_another_channels_engine() {
        let install = std::env::temp_dir().join(format!("leila-engine-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&install);
        let legacy = legacy_dir(&install);
        std::fs::create_dir_all(&legacy).unwrap();
        assert_eq!(owner(&install), None);
        check_owner(&install, "test").unwrap();

        std::fs::write(legacy.join("engine.txt"), "official\nv1\n").unwrap();
        assert_eq!(owner(&install).as_deref(), Some("release"));
        assert!(check_owner(&install, "test").unwrap_err().contains("official Leila install"));
        check_owner(&install, "release").unwrap();

        std::fs::write(legacy.join(CHANNEL_MARK), "test\r\n").unwrap();
        check_owner(&install, "test").unwrap();
        assert!(check_owner(&install, "release").is_err());

        std::fs::create_dir_all(engines(&install)).unwrap();
        std::fs::write(engines(&install).join(CHANNEL_MARK), "elsewhere").unwrap();
        let err = unpack(&install).unwrap_err();
        assert!(err.contains("does not write over it"), "{err}");
        assert_eq!(std::fs::read_to_string(legacy.join("engine.txt")).unwrap(), "official\nv1\n");
        assert!(!exe(&install).exists());
        std::fs::remove_dir_all(install).unwrap();
    }
}
