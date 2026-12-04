use std::path::{Path, PathBuf};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/engine_files.rs"));
}

pub fn bundled() -> bool {
    embedded::FILES.iter().any(|(name, _)| *name == "leila.exe")
}

fn line(text: &str, index: usize) -> Option<String> {
    text.lines().nth(index).map(|l| l.trim().to_string()).filter(|l| !l.is_empty())
}

fn embedded_text() -> Option<String> {
    embedded::FILES.iter().find(|(name, _)| *name == "engine.txt").map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
}

pub fn version() -> Option<String> {
    line(&embedded_text()?, 1)
}

pub fn translator() -> Option<String> {
    let text = embedded_text()?;
    line(&text, 2).or_else(|| line(&text, 1))
}

pub fn dir(install: &Path) -> PathBuf {
    install.join("engine")
}

pub fn exe(install: &Path) -> PathBuf {
    dir(install).join("leila.exe")
}

pub fn fsr_dir(install: &Path) -> PathBuf {
    dir(install).join("amd")
}

pub fn installed_version(install: &Path) -> Option<String> {
    std::fs::read_to_string(dir(install).join("engine.txt")).ok().and_then(|t| line(&t, 1))
}

pub fn ready(install: &Path) -> bool {
    exe(install).is_file() && installed_version(install).is_some() && installed_version(install) == version()
}

pub fn unpack(install: &Path) -> Result<bool, String> {
    if !bundled() {
        return Err("This build of Leila has no engine inside it.".into());
    }
    let root = dir(install);
    const GAME_ICON: &[u8] = include_bytes!("../icons/game.ico");
    let icon = root.join("leila.ico");
    if std::fs::read(&icon).ok().as_deref() != Some(GAME_ICON) {
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        std::fs::write(&icon, GAME_ICON).map_err(|e| e.to_string())?;
    }
    let mfg_menu = root.join("RTX40MFG-UI.ini");
    if !mfg_menu.exists() {
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        std::fs::write(&mfg_menu, "[Overlay]\r\nFirstLaunchMenuShown=1\r\n").map_err(|e| e.to_string())?;
    }
    if let Some((name, bytes)) = embedded::FILES.iter().find(|(n, _)| *n == "starter-pipelines.bin") {
        let to = root.join(name);
        if to.parent().is_some_and(Path::is_dir) && std::fs::read(&to).ok().as_deref() != Some(*bytes) {
            std::fs::write(&to, bytes).map_err(|e| e.to_string())?;
        }
    }
    if ready(install) {
        return Ok(false);
    }
    for (name, bytes) in embedded::FILES {
        if *name == "engine.txt" {
            continue;
        }
        let to = root.join(name);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&to, bytes).map_err(|e| format!("could not write {}: {e}", to.display()))?;
    }
    if let Some((_, bytes)) = embedded::FILES.iter().find(|(n, _)| *n == "engine.txt") {
        std::fs::write(root.join("engine.txt"), bytes).map_err(|e| e.to_string())?;
    }
    Ok(true)
}
