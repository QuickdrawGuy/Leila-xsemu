use crate::config;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DATA: &str = "data";
const PARTS: &[&str] = &[DATA, "engine", "engines", "cache", "caches", "state", "home", "logs", "nvidia", "nv-heap-asked", "mfg-unlocker", "controls.ini", "controller-remaps.ini"];
const STAGED: &str = ".leila-moving";
const SPARE: &str = "data-before-move";

pub fn resolve(picked: &Path) -> PathBuf {
    if picked.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(config::PRODUCT)) {
        picked.to_path_buf()
    } else {
        picked.join(config::PRODUCT)
    }
}

fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn within(inner: &Path, outer: &Path) -> bool {
    let (inner, outer) = (key(inner), key(outer));
    inner == outer || inner.starts_with(&(outer + "\\"))
}

fn system_folders() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "SystemRoot", "windir"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .map(PathBuf::from)
        .collect()
}

pub fn check_place(dir: &Path) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err("Choose a full folder path, such as D:\\Games.".into());
    }
    if let Some(system) = system_folders().iter().find(|s| within(dir, s)) {
        return Err(format!("{} is inside {}, a Windows system folder. Choose a folder outside it.", dir.display(), system.display()));
    }
    let existing = dir.ancestors().find(|a| a.is_dir()).ok_or_else(|| format!("{} is not on a drive this PC has.", dir.display()))?;
    let probe = existing.join(format!(".leila-write-test-{}", std::process::id()));
    std::fs::write(&probe, b"").map_err(|e| format!("Leila cannot write to {}: {e}", existing.display()))?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

fn cloud_folders() -> Vec<PathBuf> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallCheck {
    pub dir: PathBuf,
    pub official: bool,
    pub has_data: bool,
    pub cloud: bool,
    pub has_saves: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bring {
    Move,
    Copy,
    Add,
    Use,
}

pub fn bring_saves(how: Bring, check: &InstallCheck, old_data: &Path) -> Result<(), String> {
    match how {
        Bring::Move | Bring::Use => Ok(()),
        _ if check.official => Err("Leila does not change the saves of your official install.".into()),
        Bring::Copy if check.has_saves => Err("That folder has its own saves. Choose it again to decide which saves to keep.".into()),
        Bring::Copy | Bring::Add => crate::paths::carry_saves(&check.dir, old_data),
    }
}

pub fn check_install(picked: &Path, current: &Path, official: Option<&Path>) -> Result<InstallCheck, String> {
    let dir = resolve(picked);
    if key(&dir) == key(current) {
        return Err(format!("Leila already uses {}.", dir.display()));
    }
    if within(&dir, current) || within(current, &dir) {
        return Err("Choose a folder outside the current install, and not one that holds it.".into());
    }
    check_place(&dir)?;
    let official = official.is_some_and(|o| within(&dir, o));
    if !official {
        crate::engine::check_owner(&dir, config::CHANNEL)?;
    }
    let cloud = cloud_folders().iter().any(|c| within(&dir, c));
    Ok(InstallCheck { cloud, has_saves: crate::share::has_saves(&dir.join(DATA)), has_data: PARTS.iter().any(|p| current.join(p).exists()), dir, official })
}

fn remove(p: &Path) -> std::io::Result<()> {
    if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) }
}

fn size(p: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(p) else { return 0 };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(p).map_or(0, |entries| entries.flatten().map(|e| size(&e.path())).sum())
}

fn copy_part(src: &Path, dst: &Path, copied: &mut dyn FnMut(u64)) -> Result<(), String> {
    let mut staged = dst.as_os_str().to_os_string();
    staged.push(STAGED);
    let staged = PathBuf::from(staged);
    if staged.exists() {
        remove(&staged).map_err(|e| e.to_string())?;
    }
    let placed = if src.is_dir() { crate::saves::copy_tree_with(src, &staged, copied) } else { crate::paths::copy_file(src, &staged) };
    placed.and_then(|_| std::fs::rename(&staged, dst).map_err(|e| e.to_string())).inspect_err(|_| {
        let _ = remove(&staged);
    })
}

fn set_aside(from: &Path) -> String {
    let data = from.join(DATA);
    let names = std::iter::once(SPARE.to_string()).chain((2..100).map(|n| format!("{SPARE}-{n}")));
    let spare = names.map(|n| from.join(n)).find(|p| !p.exists());
    let kept = spare.filter(|p| std::fs::rename(&data, p).is_ok()).unwrap_or(data);
    kept.to_string_lossy().into_owned()
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Moved {
    pub left: Vec<String>,
    pub spare: Option<String>,
}

pub fn move_install(from: &Path, to: &Path, report: &mut dyn FnMut(u64, u64), save: impl FnOnce() -> Result<(), String>) -> Result<Moved, String> {
    let parts: Vec<&str> = PARTS.iter().copied().filter(|p| from.join(p).exists()).collect();
    if let Some(p) = parts.iter().find(|p| to.join(p).exists()) {
        return Err(format!("{} already has a {p} folder. Choose an empty folder, or copy only your saves there.", to.display()));
    }
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let sizes: Vec<u64> = parts.iter().map(|p| size(&from.join(p))).collect();
    let total: u64 = sizes.iter().sum();
    let mut done = 0;
    report(0, total);
    let (mut renamed, mut copied) = (Vec::new(), Vec::new());
    let mut place = || -> Result<(), String> {
        for (p, bytes) in parts.iter().zip(&sizes) {
            let (src, dst) = (from.join(p), to.join(p));
            if *p != DATA && std::fs::rename(&src, &dst).is_ok() {
                renamed.push(*p);
            } else {
                let mut now = done;
                let mut step = |n: u64| {
                    now += n;
                    report(now.min(total), total);
                };
                copy_part(&src, &dst, &mut step).map_err(|e| format!("Could not move {p}: {e}."))?;
                copied.push(*p);
            }
            done += bytes;
            report(done, total);
        }
        Ok(())
    };
    let placed = place().and_then(|_| save().map_err(|e| format!("Could not save the new folder: {e}.")));
    if let Err(e) = placed {
        for p in &copied {
            let _ = remove(&to.join(p));
        }
        let stuck = renamed.iter().filter(|p| std::fs::rename(to.join(p), from.join(p)).is_err()).count();
        let rest = if stuck == 0 { String::new() } else { format!(" Some other files stayed in {}.", to.display()) };
        return Err(format!("{e} Leila still uses {}, and your saves are there.{rest}", from.display()));
    }
    let left = copied.iter().filter(|p| **p != DATA && remove(&from.join(p)).is_err()).map(|p| p.to_string()).collect();
    let spare = copied.contains(&DATA).then(|| set_aside(from));
    Ok(Moved { left, spare })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("leila-folders-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn install_folder_changes_are_checked() {
        let root = temp("check");
        let current = root.join("current").join(config::PRODUCT);
        std::fs::create_dir_all(current.join("data")).unwrap();
        let official = root.join("Official");

        assert_eq!(resolve(&root.join("Games")), root.join("Games").join(config::PRODUCT));
        assert_eq!(resolve(&current), current);
        assert!(check_install(&current, &current, None).unwrap_err().contains("already uses"));
        assert!(check_install(&current.join("data"), &current, None).is_err(), "not inside the current install");
        assert!(check_install(Path::new("relative"), &current, None).is_err());
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            assert!(check_install(Path::new(&pf), &current, None).unwrap_err().contains("system folder"));
        }

        let ok = check_install(&root.join("Games"), &current, Some(&official)).unwrap();
        assert_eq!(ok.dir, root.join("Games").join(config::PRODUCT));
        assert!(ok.has_data && !ok.official && !ok.has_saves);
        assert!(!root.join("Games").exists(), "a check creates nothing");

        let played = root.join("Played").join(config::PRODUCT);
        std::fs::create_dir_all(played.join("data/7952987A/saves/user")).unwrap();
        assert!(check_install(&root.join("Played"), &current, Some(&official)).unwrap().has_saves);

        let into_official = check_install(&official, &current, Some(&official)).unwrap();
        assert!(into_official.official, "the official install needs the player's confirmation");

        let foreign = root.join("foreign").join(config::PRODUCT);
        std::fs::create_dir_all(foreign.join("engine")).unwrap();
        std::fs::write(foreign.join("engine").join("engine.txt"), "other\n").unwrap();
        std::fs::write(foreign.join("engine").join("channel.txt"), "nightly").unwrap();
        assert!(check_install(&foreign, &current, Some(&official)).unwrap_err().contains("does not write over it"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_install_moves_whole_and_never_overwrites() {
        let root = temp("move");
        let from = root.join("old");
        for p in ["engine", "engines/k1", "cache", "caches/k1", "state", "data/7952987A/saves", "home", "logs"] {
            std::fs::create_dir_all(from.join(p)).unwrap();
        }
        std::fs::write(from.join("data/7952987A/saves/slot"), b"save").unwrap();
        std::fs::write(from.join("logs/game-1.log"), b"log").unwrap();
        std::fs::write(from.join("nv-heap-asked"), b"").unwrap();
        std::fs::write(from.join("mine.txt"), b"not Leila's").unwrap();

        let busy = root.join("busy");
        std::fs::create_dir_all(busy.join("data")).unwrap();
        assert!(move_install(&from, &busy, &mut |_, _| {}, || Ok(())).unwrap_err().contains("already has a data folder"));
        assert!(from.join("engine").is_dir() && from.join("data/7952987A/saves/slot").is_file(), "a refused move touches nothing");

        let to = root.join("new");
        let mut seen = Vec::new();
        let moved = move_install(&from, &to, &mut |done, total| seen.push((done, total)), || Ok(())).unwrap();
        assert!(moved.left.is_empty());
        assert_eq!((seen.first(), seen.last()), (Some(&(0, 7)), Some(&(7, 7))));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0));
        assert_eq!(std::fs::read(to.join("data/7952987A/saves/slot")).unwrap(), b"save");
        assert_eq!(std::fs::read(to.join("logs/game-1.log")).unwrap(), b"log");
        assert!(to.join("engine").is_dir() && to.join("cache").is_dir() && to.join("home").is_dir() && to.join("nv-heap-asked").is_file());
        assert!(to.join("engines/k1").is_dir() && to.join("caches/k1").is_dir() && to.join("state").is_dir());
        assert!(!from.join("data").exists() && !from.join("engine").exists());
        let spare = PathBuf::from(moved.spare.unwrap());
        assert_eq!(spare, from.join(SPARE));
        assert_eq!(std::fs::read(spare.join("7952987A/saves/slot")).unwrap(), b"save", "the old saves stay as a spare copy");
        assert!(from.join("mine.txt").is_file(), "files that are not Leila's stay");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_move_that_cannot_be_saved_is_undone() {
        let root = temp("undo");
        let (from, to) = (root.join("old"), root.join("new"));
        std::fs::create_dir_all(from.join("data/7952987A/saves")).unwrap();
        std::fs::create_dir_all(from.join("engines/k1")).unwrap();
        std::fs::write(from.join("data/7952987A/saves/slot"), b"save").unwrap();
        std::fs::write(from.join("controls.ini"), b"keys").unwrap();
        std::fs::write(from.join("controller-remaps.ini"), b"pad").unwrap();
        std::fs::create_dir_all(to.join(format!("data{STAGED}"))).unwrap();
        std::fs::write(to.join(format!("data{STAGED}")).join("half"), b"from a move that was cut off").unwrap();

        let error = move_install(&from, &to, &mut |_, _| {}, || Err("disk full".into())).unwrap_err();
        assert!(error.contains("disk full") && error.contains("your saves are there"), "{error}");
        assert_eq!(std::fs::read(from.join("data/7952987A/saves/slot")).unwrap(), b"save");
        assert!(from.join("engines/k1").is_dir() && from.join("controls.ini").is_file());
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 0);

        let moved = move_install(&from, &to, &mut |_, _| {}, || Ok(())).unwrap();
        assert!(moved.spare.is_some());
        assert_eq!(std::fs::read(to.join("data/7952987A/saves/slot")).unwrap(), b"save");
        assert!(!to.join("data/half").exists());
        assert_eq!(std::fs::read(to.join("controls.ini")).unwrap(), b"keys");
        assert_eq!(std::fs::read(to.join("controller-remaps.ini")).unwrap(), b"pad");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn logs_folder_is_checked_and_followed() {
        let root = temp("logs");
        let mut cfg = Config { install_dir: root.join("install"), ..Default::default() };
        assert_eq!(cfg.logs_dir(), root.join("install").join("logs"));
        cfg.logs_folder = Some(root.join("test logs"));
        assert_eq!(cfg.logs_dir(), root.join("test logs"));
        check_place(&root.join("test logs")).unwrap();
        assert!(check_place(Path::new("logs")).is_err());
        if let Some(windows) = std::env::var_os("SystemRoot") {
            assert!(check_place(&PathBuf::from(windows).join("Logs")).is_err());
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
