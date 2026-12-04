use std::path::{Path, PathBuf};

pub const FILE: &str = "folders.txt";
pub const PICKED_HOME: &str = "LEILA_HOME_PICKED";
pub const PICKED_CACHE: &str = "LEILA_CACHE_DIR_PICKED";
pub const HOME: &str = "LEILA_HOME";
pub const CACHE: &str = "LEILA_CACHE_DIR";
pub const MOVE_HOME_FROM: &str = "MOVE_HOME_FROM";
pub const MOVE_CACHE_FROM: &str = "MOVE_CACHE_FROM";

pub fn file() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|base| PathBuf::from(base).join("leila-engine").join(FILE))
}

pub fn parse(text: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = Vec::new();
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let (k, v) = (k.trim().to_owned(), v.trim().to_owned());
        if k.starts_with('#') {
            continue;
        }
        all.retain(|(old, _)| *old != k);
        all.push((k, v));
    }
    all
}

pub fn value<'a>(lines: &'a [(String, String)], key: &str) -> Option<&'a str> {
    lines.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn cache_named() -> bool {
    std::env::var_os(CACHE).is_some() && !picked(PICKED_CACHE)
}

fn picked(marker: &str) -> bool {
    std::env::var_os(marker).is_some_and(|v| v == "1")
}

fn outside(var: &str, marker: &str) -> bool {
    std::env::var_os(var).is_some_and(|v| !v.is_empty()) && !picked(marker)
}

pub unsafe fn apply() -> Vec<String> {
    let Some(file) = file() else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(&file) else { return Vec::new() };
    let lines = parse(&text);
    let mut said = Vec::new();
    let home_outside = outside(HOME, PICKED_HOME);
    let cache_outside = outside(CACHE, PICKED_CACHE);
    for (var, marker, from_outside) in [(HOME, PICKED_HOME, home_outside), (CACHE, PICKED_CACHE, cache_outside)] {
        if from_outside {
            continue;
        }
        match value(&lines, var).filter(|v| !v.is_empty()) {
            Some(v) => unsafe {
                std::env::set_var(var, v);
                std::env::set_var(marker, "1");
            },
            None => unsafe {
                std::env::remove_var(var);
                std::env::remove_var(marker);
            },
        }
    }
    let home_from = value(&lines, MOVE_HOME_FROM).filter(|v| !v.is_empty()).map(PathBuf::from);
    let cache_from = value(&lines, MOVE_CACHE_FROM).filter(|v| !v.is_empty()).map(PathBuf::from);
    if home_from.is_none() && cache_from.is_none() {
        return said;
    }
    let cache_picked = value(&lines, CACHE).is_some_and(|v| !v.is_empty());
    let home_from = home_from.filter(|_| !home_outside);
    let cache_from = cache_from.filter(|_| !cache_outside && (cache_picked || !home_outside));
    let Some(home) = crate::config::home_override().or_else(|| file.parent().map(Path::to_path_buf)) else { return said };
    let (home_tried, cache_tried) = (home_from.is_some(), cache_from.is_some());
    if !home_tried && !cache_tried {
        return said;
    }
    if let Some(from) = home_from.as_deref().filter(|from| !same(from, &home) && from.is_dir()) {
        said.push(format!("Leila folder: copying settings, saves and downloads from {} to {} ...", from.display(), home.display()));
        match copy_home(from, &home) {
            Ok(()) => said.push(format!("Leila folder: done. The old folder {} is kept; delete it once all is well.", from.display())),
            Err(e) => said.push(format!("Leila folder: not all was copied ({e}); the old folder {} is kept.", from.display())),
        }
    }
    if let Some(from) = cache_from.as_deref().filter(|from| from.is_dir()) {
        match move_picked_cache(from, home_from.as_deref(), &home) {
            Ok(Some(message)) => said.push(message),
            Ok(None) => {}
            Err(e) => said.push(format!("Shader cache: could not verify the folders ({e:#}). Kept {} in place.", from.display())),
        }
    }
    let kept: String = lines
        .iter()
        .filter(|(k, _)| !(home_tried && k == MOVE_HOME_FROM) && !(cache_tried && k == MOVE_CACHE_FROM))
        .map(|(k, v)| format!("{k}={v}\r\n"))
        .collect();
    let _ = std::fs::write(&file, format!("# The folders picked in F1 (TOOLS). Empty: the default.\r\n{kept}"));
    said
}

fn same(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    norm(a) == norm(b)
}

fn move_picked_cache(from: &Path, old_home: Option<&Path>, home: &Path) -> anyhow::Result<Option<String>> {
    let config = crate::Config::load()?;
    let to = config.cache_dir.as_path();
    if same(from, to) {
        return Ok(None);
    }
    let old_data = old_home.filter(|_| same(&config.data_dir, &home.join("data"))).map(|old| old.join("data"));
    for data in std::iter::once(config.data_dir.as_path()).chain(old_data.as_deref()) {
        for cache in [from, to] {
            if crate::policy::is_within(cache, data)? || crate::policy::is_within(data, cache)? {
                return Ok(Some(format!("Shader cache: {} overlaps the save folder {}. Skipped the move.", cache.display(), data.display())));
            }
        }
    }
    Ok(Some(move_cache(from, to)))
}

fn nested(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| format!("{}\\", p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase());
    let (a, b) = (norm(a), norm(b));
    a.starts_with(&b) || b.starts_with(&a)
}

fn stays(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "cache" || name.starts_with("cache-") || name == "logs" || name == FILE
}

fn copy_home(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    let mut first_error = None;
    for entry in std::fs::read_dir(from)?.flatten() {
        let name = entry.file_name();
        if stays(&name.to_string_lossy()) {
            continue;
        }
        if let Err(e) = copy_tree(&entry.path(), &to.join(&name)) {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)?.flatten() {
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if kind.is_file() {
        if !to.exists() {
            std::fs::copy(from, to)?;
        }
        Ok(())
    } else {
        Ok(())
    }
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).map_or(true, |mut d| d.next().is_none())
}

fn move_cache(from: &Path, to: &Path) -> String {
    if nested(from, to) {
        return format!("Shader cache: {} and {} are one inside the other; not moved.", from.display(), to.display());
    }
    if to.exists() && !is_empty_dir(to) {
        return format!("Shader cache: {} already holds files and is used as it is; the old cache {} is kept.", to.display(), from.display());
    }
    if let Some(parent) = to.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_dir(to);
    let same_drive = |a: &Path, b: &Path| a.components().next() == b.components().next();
    for _ in 0..if same_drive(from, to) { 20 } else { 1 } {
        if std::fs::rename(from, to).is_ok() {
            return format!("Shader cache: moved from {} to {}.", from.display(), to.display());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    println!("Shader cache: copying {} to {} (other drive, this can take a few minutes) ...", from.display(), to.display());
    match copy_tree(from, to) {
        Ok(()) => match std::fs::remove_dir_all(from) {
            Ok(()) => format!("Shader cache: moved to {}.", to.display()),
            Err(e) => format!("Shader cache: copied to {}; the old one at {} could not all be deleted ({e}).", to.display(), from.display()),
        },
        Err(e) => format!("Shader cache: copying to {} failed ({e}); shaders the new folder lacks are made again. The old cache {} is kept.", to.display(), from.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_line_of_a_key_wins_and_comments_are_skipped() {
        let lines = parse("# x\r\nLEILA_HOME=C:\\a\r\nLEILA_HOME=D:\\leila-engine\r\nLEILA_CACHE_DIR=\r\n");
        assert_eq!(value(&lines, HOME), Some("D:\\leila-engine"));
        assert_eq!(value(&lines, CACHE), Some(""));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn folders_compare_without_case_or_a_last_slash() {
        assert!(same(Path::new(r"D:\Leila-Engine\"), Path::new(r"d:\leila-engine")));
        assert!(nested(Path::new(r"D:\leila-engine"), Path::new(r"D:\leila-engine\cache")));
        assert!(!nested(Path::new(r"D:\leila-engine"), Path::new(r"D:\leila-engine-cache")));
    }

    #[test]
    fn a_cache_moves_and_a_home_copies_without_writing_over() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (tmp.path().join("old"), tmp.path().join("new"));
        std::fs::create_dir_all(old.join("data/saves")).unwrap();
        std::fs::create_dir_all(old.join("cache/shaders")).unwrap();
        std::fs::create_dir_all(old.join("logs")).unwrap();
        std::fs::write(old.join("leila-settings.txt"), "old").unwrap();
        std::fs::write(old.join("data/saves/1.sav"), "save").unwrap();
        std::fs::write(old.join("cache/shaders/a.bin"), "shader").unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("leila-settings.txt"), "new").unwrap();
        copy_home(&old, &new).unwrap();
        assert_eq!(std::fs::read_to_string(new.join("leila-settings.txt")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(new.join("data/saves/1.sav")).unwrap(), "save");
        assert!(!new.join("cache").exists() && !new.join("logs").exists());
        assert!(old.join("data/saves/1.sav").is_file(), "a home is copied, not moved");
        let said = move_cache(&old.join("cache"), &new.join("cache"));
        assert!(said.contains("moved"), "{said}");
        assert_eq!(std::fs::read_to_string(new.join("cache/shaders/a.bin")).unwrap(), "shader");
        assert!(!old.join("cache").exists());
        std::fs::create_dir_all(old.join("cache2")).unwrap();
        std::fs::write(old.join("cache2/b.bin"), "b").unwrap();
        let said = move_cache(&old.join("cache2"), &new.join("cache"));
        assert!(said.contains("already holds"), "{said}");
        assert!(old.join("cache2/b.bin").is_file());
    }
}
