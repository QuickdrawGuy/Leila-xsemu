use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const ENGINES: &str = "engines";
const CACHES: &str = "caches";
const DATA: &str = "data";
const STATE: &str = "state";
const INSTALLED: &str = ".leila-installed";
const MIGRATED: &str = "migrated-1";
const WAITING: &str = "saves-waiting";
const SAVES: &str = "saves";
const MIGRATING: &str = ".leila-migrating-";
const NOT_MIGRATED: &[&str] = &["backups", "saves.old", "saves.incoming", "temp"];
pub(crate) const RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3",
    "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];
const NAME_MAX: usize = 48;

pub fn engine_dir(root: &Path, build: &str) -> PathBuf {
    engine_in(root, build)
}

pub fn cache_dir(root: &Path, build: &str) -> PathBuf {
    cache_in(root, build)
}

pub fn install_engine(root: &Path, build: &str, source: &Path) -> Result<PathBuf, String> {
    install_in(root, build, source)
}

type Merge = fn(&Path, &Path) -> Result<usize, String>;

#[derive(Debug)]
pub struct Missed {
    pub saves: Vec<PathBuf>,
    pub reason: String,
}

#[derive(Default)]
struct Copied {
    files: u32,
    errors: Vec<String>,
    saves_missed: bool,
}

pub fn migrate_legacy(root: &Path) -> Result<u32, Missed> {
    migrate_in(root, &legacy_data_dirs(), crate::saves::import_newer)
}

pub fn mark_started(root: &Path, build: &str) -> Result<(), String> {
    mark_started_in(root, build)
}

pub fn has_started(root: &Path, build: &str) -> bool {
    started_in(root, build)
}

pub fn forget_started(root: &Path, build: &str) {
    let _ = std::fs::remove_file(started_file(root, build));
}

pub fn cleanup_old(root: &Path, build: &str, cache: &str) -> Result<(), String> {
    cleanup_in(root, build, cache)
}

pub fn first_start(root: &Path, build: &str) -> bool {
    first_start_in(root, build)
}

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn legacy_data_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(local) = env_dir("LOCALAPPDATA") {
        out.push(local.join("Leila").join(DATA));
        out.push(local.join("leila").join(DATA));
        out.push(local.join("leila-engine").join(DATA));
    }
    if let Some(home) = env_dir("LEILA_HOME") {
        out.push(home.join(DATA));
    }
    if let Some(dir) = env_dir("LEILA_DATA_DIR") {
        out.push(dir);
    }
    if let Some(profile) = env_dir("USERPROFILE") {
        out.push(profile.join("AppData").join("LocalLow").join("leila-engine").join(DATA));
    }
    if let Some(dir) = env_dir("VICTORY_DATA_DIR") {
        out.push(dir);
    }
    if let Some(local) = env_dir("LOCALAPPDATA") {
        out.push(local.join("victory").join(DATA));
    }
    out
}

fn folder_name(build: &str) -> String {
    let mut name: String = build
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c.to_ascii_lowercase() } else { '_' })
        .collect();
    name.truncate(NAME_MAX);
    let name = name.trim_matches('.').to_string();
    let stem = name.split('.').next().unwrap_or("");
    let reserved = RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r));
    if !name.is_empty() && !reserved && name == build {
        return name;
    }
    let hash: String = Sha256::digest(build.as_bytes()).iter().take(4).map(|b| format!("{b:02x}")).collect();
    if name.is_empty() {
        format!("build-{hash}")
    } else if reserved {
        format!("build-{name}-{hash}")
    } else {
        format!("{name}-{hash}")
    }
}

fn data_in(root: &Path) -> PathBuf {
    root.join(DATA)
}

fn engine_in(root: &Path, build: &str) -> PathBuf {
    root.join(ENGINES).join(folder_name(build))
}

fn cache_in(root: &Path, build: &str) -> PathBuf {
    root.join(CACHES).join(folder_name(build))
}

fn started_file(root: &Path, build: &str) -> PathBuf {
    root.join(STATE).join(format!("{}.started", folder_name(build)))
}

fn temp_prefix(name: &str) -> String {
    format!(".{name}.tmp-")
}

fn at(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

fn stamp() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

fn complete(dir: &Path, build: &str) -> bool {
    std::fs::read_to_string(dir.join(INSTALLED)).is_ok_and(|t| t == build)
}

fn list_files(base: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut out = Vec::new();
    let mut stack = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| at(&dir, e))? {
            let entry = entry.map_err(|e| at(&dir, e))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| at(&path, e))?;
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                let size = entry.metadata().map_err(|e| at(&path, e))?.len();
                let rel = path.strip_prefix(base).map_err(|e| e.to_string())?.to_path_buf();
                out.push((rel, size));
            }
        }
    }
    out.sort();
    Ok(out)
}

pub(crate) fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).map_err(|e| at(p, e));
    let copied = std::fs::copy(from, to).map_err(|e| at(from, e))?;
    match std::fs::OpenOptions::new().write(true).open(to).and_then(|f| f.sync_all()) {
        Err(e) if e.kind() != std::io::ErrorKind::PermissionDenied => return Err(at(to, e)),
        _ => {}
    }
    if size(from)? != copied || size(to)? != copied {
        return Err(format!("the copy of {} is not complete", from.display()));
    }
    Ok(())
}

fn copy_files(from: &Path, to: &Path, files: &[(PathBuf, u64)]) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| at(to, e))?;
    for (rel, _) in files {
        let target = to.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| at(parent, e))?;
        }
        copy_file(&from.join(rel), &target)?;
    }
    let copied = list_files(to)?;
    if copied.as_slice() != files {
        return Err(format!("the copy in {} does not match {}", to.display(), from.display()));
    }
    Ok(())
}

fn write_synced(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::File::create(path).map_err(|e| at(path, e))?;
    file.write_all(text.as_bytes()).map_err(|e| at(path, e))?;
    file.sync_all().map_err(|e| at(path, e))
}

fn remove_inside(container: &Path, target: &Path, first: Option<&str>) -> Result<(), String> {
    let meta = match std::fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(at(target, e)),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refused to remove {}: it is a link", target.display()));
    }
    let container_real = std::fs::canonicalize(container).map_err(|e| at(container, e))?;
    let target_real = std::fs::canonicalize(target).map_err(|e| at(target, e))?;
    if target_real.parent() != Some(container_real.as_path()) {
        return Err(format!("refused to remove {}: it is not inside {}", target.display(), container.display()));
    }
    if meta.is_dir() {
        if let Some(name) = first {
            match std::fs::remove_file(target_real.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(at(&target_real.join(name), e)),
                _ => {}
            }
        }
        std::fs::remove_dir_all(&target_real).map_err(|e| at(target, e))
    } else {
        std::fs::remove_file(&target_real).map_err(|e| at(target, e))
    }
}

pub fn remove_child(container: &Path, target: &Path) -> Result<(), String> {
    remove_inside(container, target, None)
}

fn remove_named(container: &Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(container) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
            let _ = remove_inside(container, &entry.path(), None);
        }
    }
}

pub(crate) fn same_content(a: &Path, b: &Path) -> bool {
    let size = |p: &Path| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len());
    size(a).is_some() && size(a) == size(b) && matches!((std::fs::read(a), std::fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

const MODS: &str = "mods";
pub(crate) const MODS_ASIDE: &str = "mods-of-";

pub(crate) fn everything_in(base: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| at(&dir, e))? {
            let entry = entry.map_err(|e| at(&dir, e))?;
            let path = entry.path();
            if entry.file_type().map_err(|e| at(&path, e))?.is_dir() {
                stack.push(path);
            } else {
                out.push(path.strip_prefix(base).map_err(|e| e.to_string())?.to_path_buf());
            }
        }
    }
    out.sort();
    Ok(out)
}

pub(crate) fn move_new(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(format!("{} is already there.", to.display()));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| at(parent, e))?;
    }
    std::fs::rename(from, to).map_err(|e| at(from, e))
}

pub(crate) fn remove_empty(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            remove_empty(&entry.path());
        }
    }
    let _ = std::fs::remove_dir(dir);
}

fn mods_back(engines: &Path, name: &str) {
    let aside = engines.join(format!("{MODS_ASIDE}{name}"));
    let dest = engines.join(name);
    if !aside.is_dir() || !dest.is_dir() {
        return;
    }
    for rel in everything_in(&aside).unwrap_or_default() {
        let _ = move_new(&aside.join(&rel), &dest.join(MODS).join(&rel));
    }
    remove_empty(&aside);
}

fn mods_aside(engines: &Path, name: &str) -> Result<(), String> {
    mods_back(engines, name);
    let mods = engines.join(name).join(MODS);
    if !mods.is_dir() {
        return Ok(());
    }
    let aside = engines.join(format!("{MODS_ASIDE}{name}"));
    if aside.exists() {
        move_new(&aside, &engines.join(format!("{MODS_ASIDE}{name}.{}", stamp())))?;
    }
    move_new(&mods, &aside)
}

const MENU_SETTINGS: &str = "RTX40MFG-UI.ini";

fn repair_files(source: &Path, dest: &Path, files: &[(PathBuf, u64)]) -> Result<(), String> {
    for (rel, _) in files {
        let (from, to) = (source.join(rel), dest.join(rel));
        if same_content(&from, &to) || (rel.as_path() == Path::new(MENU_SETTINGS) && to.is_file()) {
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|e| at(parent, e))?;
        }
        let mut part = to.as_os_str().to_os_string();
        part.push(".part");
        let part = PathBuf::from(part);
        let placed = copy_file(&from, &part).and_then(|_| std::fs::rename(&part, &to).map_err(|e| at(&to, e)));
        if let Err(e) = placed {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    }
    Ok(())
}

fn install_in(root: &Path, build: &str, source: &Path) -> Result<PathBuf, String> {
    let name = folder_name(build);
    let engines = root.join(ENGINES);
    let dest = engines.join(&name);
    let files: Vec<(PathBuf, u64)> = list_files(source)?.into_iter().filter(|(rel, _)| rel.as_path() != Path::new(INSTALLED)).collect();
    if files.is_empty() {
        return Err(format!("no engine files in {}", source.display()));
    }
    if complete(&dest, build) {
        mods_back(&engines, &name);
        return repair_files(source, &dest, &files).map(|_| dest);
    }
    std::fs::create_dir_all(&engines).map_err(|e| at(&engines, e))?;
    remove_named(&engines, &temp_prefix(&name));
    let temp = engines.join(format!("{}{}", temp_prefix(&name), stamp()));
    let filled = copy_files(source, &temp, &files).and_then(|_| write_synced(&temp.join(INSTALLED), build));
    if let Err(e) = filled {
        let _ = remove_inside(&engines, &temp, None);
        return Err(e);
    }
    if let Err(e) = mods_aside(&engines, &name).and_then(|_| remove_inside(&engines, &dest, Some(INSTALLED))) {
        mods_back(&engines, &name);
        let _ = remove_inside(&engines, &temp, None);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&temp, &dest) {
        let _ = remove_inside(&engines, &temp, None);
        if complete(&dest, build) {
            return Ok(dest);
        }
        return Err(at(&dest, e));
    }
    mods_back(&engines, &name);
    Ok(dest)
}

fn not_migrated(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    NOT_MIGRATED.iter().any(|n| name == *n) || name.ends_with(".part") || name.contains(MIGRATING) || name.starts_with('.')
}

fn units(source: &Path) -> Result<Vec<(PathBuf, bool)>, String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(source).map_err(|e| at(source, e))? {
        let entry = entry.map_err(|e| at(source, e))?;
        let kind = entry.file_type().map_err(|e| at(&entry.path(), e))?;
        let name = entry.file_name();
        if kind.is_symlink() || not_migrated(&name) {
            continue;
        }
        if kind.is_file() {
            out.push((PathBuf::from(&name), false));
        } else if kind.is_dir() {
            let dir = entry.path();
            for child in std::fs::read_dir(&dir).map_err(|e| at(&dir, e))? {
                let child = child.map_err(|e| at(&dir, e))?;
                let child_kind = child.file_type().map_err(|e| at(&child.path(), e))?;
                let child_name = child.file_name();
                if child_kind.is_symlink() || not_migrated(&child_name) {
                    continue;
                }
                if child_kind.is_file() || child_kind.is_dir() {
                    out.push((PathBuf::from(&name).join(&child_name), child_kind.is_dir()));
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

fn copy_unit(from: &Path, to: &Path, is_dir: bool) -> Result<u32, String> {
    let parent = to.parent().ok_or_else(|| format!("no folder for {}", to.display()))?;
    let name = to.file_name().ok_or_else(|| format!("no name for {}", to.display()))?.to_string_lossy().into_owned();
    std::fs::create_dir_all(parent).map_err(|e| at(parent, e))?;
    let prefix = format!(".{name}{MIGRATING}");
    remove_named(parent, &prefix);
    let temp = parent.join(format!("{prefix}{}", stamp()));
    let copied = if is_dir {
        list_files(from).and_then(|files| copy_files(from, &temp, &files).map(|_| files.len() as u32))
    } else {
        copy_file(from, &temp).map(|_| 1)
    };
    match copied.and_then(|n| std::fs::rename(&temp, to).map(|_| n).map_err(|e| at(to, e))) {
        Ok(n) => Ok(n),
        Err(e) => {
            let _ = remove_inside(parent, &temp, None);
            Err(e)
        }
    }
}

fn is_saves(unit: &Path) -> bool {
    unit.components().count() == 2 && unit.file_name().is_some_and(|n| n.eq_ignore_ascii_case(SAVES))
}

fn copy_missing(source: &Path, data: &Path) -> Copied {
    let mut out = Copied::default();
    let mut found = match units(source) {
        Ok(found) => found,
        Err(e) => {
            out.errors.push(e);
            out.saves_missed = crate::share::has_saves(source);
            return out;
        }
    };
    found.sort_by_key(|(unit, _)| !is_saves(unit));
    for (unit, is_dir) in found {
        let to = data.join(&unit);
        let saves = is_dir && is_saves(&unit);
        if saves && std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir(&to);
        }
        if std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        match copy_unit(&source.join(&unit), &to, is_dir) {
            Ok(n) => out.files += n,
            Err(e) => {
                out.errors.push(e);
                out.saves_missed |= saves;
            }
        }
    }
    out
}

pub fn carry_saves(root: &Path, old_data: &Path) -> Result<(), String> {
    carry_in(root, old_data, crate::saves::import_newer)
}

fn carry_in(root: &Path, old_data: &Path, merge: Merge) -> Result<(), String> {
    if !old_data.is_dir() {
        return Ok(());
    }
    let data = data_in(root);
    let had = crate::share::has_saves(&data);
    let copied = copy_missing(old_data, &data);
    if copied.saves_missed {
        return Err(copied.errors.join("; "));
    }
    if had {
        merge(&data, old_data)?;
    }
    Ok(())
}

fn waiting_in(root: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(root.join(STATE).join(WAITING)).unwrap_or_default().lines().map(PathBuf::from).collect()
}

fn set_waiting(root: &Path, saves: &[PathBuf]) -> Result<(), String> {
    let state = root.join(STATE);
    let file = state.join(WAITING);
    if saves.is_empty() {
        let _ = std::fs::remove_file(file);
        return Ok(());
    }
    std::fs::create_dir_all(&state).map_err(|e| at(&state, e))?;
    let list: Vec<String> = saves.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    write_synced(&file, &list.join("\n"))
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn migrate_in(root: &Path, sources: &[PathBuf], merge: Merge) -> Result<u32, Missed> {
    let marker = root.join(STATE).join(MIGRATED);
    if marker.is_file() {
        return Ok(0);
    }
    let data = data_in(root);
    let data_real = std::fs::canonicalize(&data).ok();
    let mut seen: Vec<PathBuf> = Vec::new();
    let waiting = waiting_in(root);
    let mut copied = 0;
    let mut missed = Vec::new();
    let mut errors = Vec::new();
    for source in sources {
        let Ok(real) = std::fs::canonicalize(source) else { continue };
        if !real.is_dir() || seen.contains(&real) {
            continue;
        }
        seen.push(real.clone());
        if data_real.as_deref().is_some_and(|d| overlaps(d, &real)) {
            continue;
        }
        let late = waiting.contains(&real) && crate::share::has_saves(&data);
        let result = copy_missing(&real, &data);
        copied += result.files;
        errors.extend(result.errors);
        let mut failed = result.saves_missed;
        if late {
            match merge(&data, &real) {
                Ok(n) => copied += n as u32,
                Err(e) => {
                    errors.push(e);
                    failed = true;
                }
            }
        }
        if failed {
            missed.push(real);
        }
    }
    if let Err(e) = set_waiting(root, &missed) {
        errors.push(e);
    }
    if errors.is_empty() {
        let state = root.join(STATE);
        let marked = std::fs::create_dir_all(&state).map_err(|e| at(&state, e)).and_then(|_| write_synced(&marker, &copied.to_string()));
        match marked {
            Ok(()) => return Ok(copied),
            Err(e) => errors.push(e),
        }
    }
    Err(Missed { saves: missed, reason: errors.join("; ") })
}

fn mark_started_in(root: &Path, build: &str) -> Result<(), String> {
    let file = started_file(root, build);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| at(parent, e))?;
    }
    write_synced(&file, build)
}

fn started_in(root: &Path, build: &str) -> bool {
    started_file(root, build).is_file()
}

fn cleanup_in(root: &Path, build: &str, cache: &str) -> Result<(), String> {
    if !started_in(root, build) {
        return Ok(());
    }
    let Ok(root_real) = std::fs::canonicalize(root) else { return Ok(()) };
    let data_real = std::fs::canonicalize(data_in(root)).ok();
    let mut errors = Vec::new();
    for (kind, kept) in [(ENGINES, build), (CACHES, cache)] {
        let name = folder_name(kept);
        let temps = temp_prefix(&name);
        let container = root.join(kind);
        let Ok(meta) = std::fs::symlink_metadata(&container) else { continue };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            errors.push(format!("refused to clean {}: it is not a plain folder", container.display()));
            continue;
        }
        let Ok(container_real) = std::fs::canonicalize(&container) else { continue };
        let named = container_real.file_name().is_some_and(|n| n.eq_ignore_ascii_case(kind));
        if container_real.parent() != Some(root_real.as_path()) || !named || data_real.as_deref().is_some_and(|d| overlaps(d, &container_real)) {
            errors.push(format!("refused to clean {}: it is not the launcher's own folder", container.display()));
            continue;
        }
        let entries = match std::fs::read_dir(&container) {
            Ok(entries) => entries,
            Err(e) => {
                errors.push(at(&container, e));
                continue;
            }
        };
        for entry in entries.flatten() {
            let entry_name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if entry_name == name || entry_name.starts_with(&temps) {
                continue;
            }
            if kind == ENGINES && (entry_name == MODS || entry_name.starts_with(MODS_ASIDE)) {
                continue;
            }
            let path = container.join(entry.file_name());
            match std::fs::canonicalize(&path) {
                Ok(real) if data_real.as_deref().is_some_and(|d| overlaps(d, &real)) || root_real.starts_with(&real) => {
                    errors.push(format!("refused to remove {}: it holds player data", path.display()));
                    continue;
                }
                Ok(real) if real.parent() != Some(container_real.as_path()) => {
                    errors.push(format!("refused to remove {}: it is not inside {}", path.display(), container.display()));
                    continue;
                }
                Ok(_) => {}
                Err(e) => {
                    errors.push(at(&path, e));
                    continue;
                }
            }
            let mods = path.join(MODS);
            if kind == ENGINES && mods.is_dir() && everything_in(&mods).map_or(true, |all| !all.is_empty()) {
                errors.push(format!("kept {}: there are mods in it", path.display()));
                continue;
            }
            let first = if kind == ENGINES { Some(INSTALLED) } else { None };
            if let Err(e) = remove_inside(&container, &path, first) {
                errors.push(e);
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

fn first_start_in(root: &Path, build: &str) -> bool {
    match std::fs::read_dir(cache_in(root, build)) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Temp(PathBuf);

    impl Temp {
        fn new(label: &str) -> Temp {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!("leila-paths-{label}-{}-{n}", stamp()));
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn no_merge(_: &Path, _: &Path) -> Result<usize, String> {
        panic!("nothing was waiting")
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        out.sort();
        out
    }

    fn engine_source(t: &Temp) -> PathBuf {
        let source = t.path().join("source");
        put(&source.join("leila.exe"), "engine binary");
        put(&source.join("engine.txt"), "leila\nabc123\n");
        put(&source.join("D3D12").join("D3D12Core.dll"), "core");
        source
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(folder_name("abc123"), "abc123");
        assert_eq!(folder_name("v2.2.0-rc1"), "v2.2.0-rc1");
        assert_ne!(folder_name("ABC"), folder_name("abc"));
        assert!(folder_name("ABC").starts_with("abc-"));
        for id in ["../escape", "a/b", "a\\b", "c:\\x", "..", ".", "", "   ", "con", "NUL.txt", "lpt1", "a:b*c?", "trail."] {
            let name = folder_name(id);
            assert!(!name.is_empty(), "{id}");
            assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'), "{id} -> {name}");
            assert!(!name.starts_with('.') && !name.ends_with('.'), "{id} -> {name}");
            let stem = name.split('.').next().unwrap();
            assert!(!RESERVED.contains(&stem), "{id} -> {name}");
            assert_ne!(name, "..");
        }
        assert!(folder_name(&"x".repeat(500)).len() <= NAME_MAX + 9);
        assert_eq!(folder_name("../escape"), folder_name("../escape"));
        assert_ne!(folder_name("a/b"), folder_name("a\\b"));
    }

    #[test]
    fn layout_is_under_the_root() {
        let root = Path::new("R");
        assert_eq!(data_in(root), root.join("data"));
        assert_eq!(engine_in(root, "abc"), root.join("engines").join("abc"));
        assert_eq!(cache_in(root, "abc"), root.join("caches").join("abc"));
        assert_eq!(engine_in(root, "../x").parent(), Some(root.join("engines").as_path()));
        assert_eq!(cache_in(root, "..").parent(), Some(root.join("caches").as_path()));
    }

    #[test]
    fn fresh_install() {
        let t = Temp::new("fresh");
        let root = t.path().join("root");
        let source = engine_source(&t);
        let dest = install_in(&root, "abc123", &source).unwrap();
        assert_eq!(dest, engine_in(&root, "abc123"));
        assert_eq!(read(&dest.join("leila.exe")), "engine binary");
        assert_eq!(read(&dest.join("D3D12").join("D3D12Core.dll")), "core");
        assert_eq!(read(&dest.join(INSTALLED)), "abc123");
        assert_eq!(names(&root.join(ENGINES)), vec!["abc123".to_string()]);
        assert!(read(&source.join("leila.exe")) == "engine binary" && !source.join(INSTALLED).exists());
    }

    #[test]
    fn reinstall_over_a_complete_install_repairs_only_its_files() {
        let t = Temp::new("again");
        let root = t.path().join("root");
        let source = engine_source(&t);
        put(&source.join(MENU_SETTINGS), "first");
        let dest = install_in(&root, "abc123", &source).unwrap();
        let menu = dest.join(MENU_SETTINGS);
        put(&menu, "changed in the game");
        put(&dest.join("kept.txt"), "still here");
        for damage in [None, Some(""), Some("ENGINE BINARY")] {
            let exe = dest.join("leila.exe");
            match damage {
                None => std::fs::remove_file(&exe).unwrap(),
                Some(text) => put(&exe, text),
            }
            std::fs::remove_dir_all(dest.join("D3D12")).unwrap();
            assert_eq!(install_in(&root, "abc123", &source).unwrap(), dest);
            assert_eq!(read(&exe), "engine binary");
            assert_eq!(read(&dest.join("D3D12").join("D3D12Core.dll")), "core");
            assert_eq!(read(&menu), "changed in the game");
        }
        std::fs::remove_file(&menu).unwrap();
        install_in(&root, "abc123", &source).unwrap();
        assert_eq!(read(&menu), "first");
        assert_eq!(read(&dest.join("kept.txt")), "still here");
        assert_eq!(names(&dest), vec![".leila-installed", "D3D12", MENU_SETTINGS, "engine.txt", "kept.txt", "leila.exe"]);
        assert_eq!(names(&root.join(ENGINES)), vec!["abc123".to_string()]);
    }

    #[test]
    fn a_half_written_install_is_replaced() {
        let t = Temp::new("half");
        let root = t.path().join("root");
        let source = engine_source(&t);
        let dest = engine_in(&root, "abc123");
        put(&dest.join("leila.exe"), "engi");
        put(&dest.join("leftover.dll"), "old");
        let stale = root.join(ENGINES).join(format!("{}1-2", temp_prefix("abc123")));
        put(&stale.join("leila.exe"), "e");
        assert_eq!(install_in(&root, "abc123", &source).unwrap(), dest);
        assert_eq!(read(&dest.join("leila.exe")), "engine binary");
        assert!(!dest.join("leftover.dll").exists());
        assert_eq!(read(&dest.join(INSTALLED)), "abc123");
        assert_eq!(names(&root.join(ENGINES)), vec!["abc123".to_string()]);
    }

    #[test]
    fn an_install_marked_for_another_build_is_replaced() {
        let t = Temp::new("other");
        let root = t.path().join("root");
        let source = engine_source(&t);
        let dest = engine_in(&root, "abc123");
        put(&dest.join(INSTALLED), "something else");
        put(&dest.join("leftover.dll"), "old");
        install_in(&root, "abc123", &source).unwrap();
        assert!(!dest.join("leftover.dll").exists());
        assert_eq!(read(&dest.join(INSTALLED)), "abc123");
    }

    #[test]
    fn an_empty_source_installs_nothing() {
        let t = Temp::new("empty");
        let root = t.path().join("root");
        let source = t.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        assert!(install_in(&root, "abc123", &source).is_err());
        assert!(install_in(&root, "abc123", &t.path().join("missing")).is_err());
        assert!(!engine_in(&root, "abc123").exists());
    }

    #[test]
    fn migration_copies_only_missing_files_and_runs_once() {
        let t = Temp::new("migrate");
        let root = t.path().join("root");
        let data = data_in(&root);
        put(&data.join("7952987A").join("settings.ini"), "new");
        let first = t.path().join("first");
        put(&first.join("7952987A").join("settings.ini"), "old");
        put(&first.join("7952987A").join("saves").join("slot").join("0"), "save");
        put(&first.join("7952987A").join("saves").join("slot").join("manifest"), "m");
        put(&first.join("7952987A").join("backups").join("b.zip"), "b");
        put(&first.join("7952987A").join("temp").join("t"), "t");
        put(&first.join("7952987A").join("x.part"), "p");
        put(&first.join("top.txt"), "top");
        let second = t.path().join("second");
        put(&second.join("7952987A").join("saves").join("slot").join("0"), "other");
        put(&second.join("7952987A").join("controls.ini"), "keys");
        let sources = vec![first.clone(), second.clone(), t.path().join("missing"), first.clone()];

        assert_eq!(migrate_in(&root, &sources, no_merge).unwrap(), 4);
        let title = data.join("7952987A");
        assert_eq!(read(&title.join("settings.ini")), "new");
        assert_eq!(read(&title.join("saves").join("slot").join("0")), "save");
        assert_eq!(read(&title.join("saves").join("slot").join("manifest")), "m");
        assert_eq!(read(&title.join("controls.ini")), "keys");
        assert_eq!(read(&data.join("top.txt")), "top");
        assert!(!title.join("backups").exists() && !title.join("temp").exists() && !title.join("x.part").exists());
        assert_eq!(names(&title), vec!["controls.ini", "saves", "settings.ini"]);

        assert_eq!(read(&first.join("7952987A").join("settings.ini")), "old");
        assert_eq!(read(&first.join("7952987A").join("saves").join("slot").join("0")), "save");
        assert_eq!(read(&first.join("top.txt")), "top");
        assert_eq!(read(&second.join("7952987A").join("saves").join("slot").join("0")), "other");

        put(&first.join("later.txt"), "later");
        assert_eq!(migrate_in(&root, &sources, no_merge).unwrap(), 0);
        assert!(!data.join("later.txt").exists());
    }

    #[test]
    fn a_new_folder_gets_a_copy_of_the_saves() {
        let t = Temp::new("carry");
        let (old, root) = (t.path().join("old").join("data"), t.path().join("new"));
        put(&old.join("7952987A").join("saves").join("slot"), "mine");
        put(&old.join("7952987A").join("settings.ini"), "gamma = 20");
        carry_in(&root, &old, no_merge).unwrap();
        let slot = data_in(&root).join("7952987A").join("saves").join("slot");
        assert_eq!(read(&slot), "mine");
        assert_eq!(read(&data_in(&root).join("7952987A").join("settings.ini")), "gamma = 20");
        assert_eq!(read(&old.join("7952987A").join("saves").join("slot")), "mine", "the old folder stays as it was");

        fn fails(_: &Path, _: &Path) -> Result<usize, String> {
            Err("merged".into())
        }
        assert_eq!(carry_in(&root, &old, fails).unwrap_err(), "merged", "saves already there are merged, not skipped");
        assert_eq!(read(&slot), "mine");
        carry_in(&root, &t.path().join("nothing"), no_merge).unwrap();
    }

    #[test]
    fn migration_never_merges_into_existing_saves() {
        let t = Temp::new("merge");
        let root = t.path().join("root");
        let data = data_in(&root);
        put(&data.join("7952987A").join("saves").join("a"), "mine");
        let old = t.path().join("old");
        put(&old.join("7952987A").join("saves").join("a"), "theirs");
        put(&old.join("7952987A").join("saves").join("b"), "theirs");
        assert_eq!(migrate_in(&root, &[old], no_merge).unwrap(), 0);
        assert_eq!(read(&data.join("7952987A").join("saves").join("a")), "mine");
        assert!(!data.join("7952987A").join("saves").join("b").exists());
    }

    #[test]
    fn saves_that_could_not_be_copied_are_tried_again() {
        let t = Temp::new("retry");
        let root = t.path().join("root");
        let data = data_in(&root);
        let old = t.path().join("old");
        put(&old.join("7952987A").join("saves").join("a"), "old save");
        put(&old.join("7952987A").join("controls.ini"), "keys");
        put(&data.join("7952987A"), "a file where the folder should be");
        let missed = migrate_in(&root, &[old.clone()], no_merge).unwrap_err();
        let real = std::fs::canonicalize(&old).unwrap();
        assert_eq!(missed.saves, vec![real.clone()]);
        assert_eq!(waiting_in(&root), vec![real.clone()]);
        assert!(!root.join(STATE).join(MIGRATED).exists());

        std::fs::remove_file(data.join("7952987A")).unwrap();
        std::fs::create_dir_all(data.join("7952987A").join("saves")).unwrap();
        assert_eq!(migrate_in(&root, &[old.clone()], no_merge).unwrap(), 2);
        assert_eq!(read(&data.join("7952987A").join("saves").join("a")), "old save");
        assert!(waiting_in(&root).is_empty());
    }

    #[test]
    fn waiting_saves_are_merged_when_a_new_game_was_started_meanwhile() {
        let t = Temp::new("late");
        let root = t.path().join("root");
        let data = data_in(&root);
        let old = t.path().join("old");
        put(&old.join("7952987A").join("saves").join("a"), "old save");
        put(&data.join("7952987A").join("saves").join("b"), "new game");
        let real = std::fs::canonicalize(&old).unwrap();
        set_waiting(&root, &[real.clone()]).unwrap();
        fn fails(_: &Path, _: &Path) -> Result<usize, String> {
            Err("locked".into())
        }
        fn merges(data: &Path, from: &Path) -> Result<usize, String> {
            std::fs::copy(from.join("7952987A").join("saves").join("a"), data.join("7952987A").join("saves").join("a")).unwrap();
            Ok(1)
        }
        assert_eq!(migrate_in(&root, &[old.clone()], fails).unwrap_err().saves, vec![real]);
        assert_eq!(migrate_in(&root, &[old.clone()], merges).unwrap(), 1);
        assert_eq!(read(&data.join("7952987A").join("saves").join("a")), "old save");
        assert_eq!(read(&data.join("7952987A").join("saves").join("b")), "new game");
        assert!(waiting_in(&root).is_empty() && root.join(STATE).join(MIGRATED).is_file());
    }

    #[test]
    fn migration_skips_the_data_folder_itself() {
        let t = Temp::new("self");
        let root = t.path().join("root");
        let data = data_in(&root);
        put(&data.join("7952987A").join("settings.ini"), "same");
        assert_eq!(migrate_in(&root, &[data.clone(), root.clone()], no_merge).unwrap(), 0);
        assert_eq!(names(&data), vec!["7952987A"]);
        assert!(root.join(STATE).join(MIGRATED).is_file());
    }

    #[test]
    fn cleanup_waits_for_a_successful_start_and_keeps_data() {
        let t = Temp::new("cleanup");
        let root = t.path().join("root");
        let source = engine_source(&t);
        install_in(&root, "one", &source).unwrap();
        install_in(&root, "two", &source).unwrap();
        put(&cache_in(&root, "one").join("pipelines").join("p.bin"), "1");
        put(&cache_in(&root, "two").join("pipelines").join("p.bin"), "2");
        put(&data_in(&root).join("7952987A").join("saves").join("s"), "save");
        put(&root.join("engine").join("leila.exe"), "legacy");
        put(&root.join("cache").join("pipelines").join("p.bin"), "legacy");

        cleanup_in(&root, "two", "two").unwrap();
        assert!(engine_in(&root, "one").is_dir() && cache_in(&root, "one").is_dir());

        mark_started_in(&root, "two").unwrap();
        assert!(started_in(&root, "two") && !started_in(&root, "one"));
        forget_started(&root, "two");
        assert!(!has_started(&root, "two"));
        mark_started_in(&root, "two").unwrap();
        cleanup_in(&root, "two", "two").unwrap();
        assert!(!engine_in(&root, "one").exists() && !cache_in(&root, "one").exists());
        assert_eq!(read(&engine_in(&root, "two").join("leila.exe")), "engine binary");
        assert_eq!(read(&cache_in(&root, "two").join("pipelines").join("p.bin")), "2");
        assert_eq!(read(&data_in(&root).join("7952987A").join("saves").join("s")), "save");
        assert_eq!(read(&root.join("engine").join("leila.exe")), "legacy");
        assert_eq!(read(&root.join("cache").join("pipelines").join("p.bin")), "legacy");
        assert!(started_file(&root, "two").is_file());
        assert_eq!(names(&root.join(ENGINES)), vec!["two".to_string()]);
        assert_eq!(names(&root.join(CACHES)), vec!["two".to_string()]);
    }

    #[test]
    fn cleanup_keeps_the_mods_of_the_player() {
        let t = Temp::new("ownmods");
        let root = t.path().join("root");
        let source = engine_source(&t);
        for build in ["one", "two", "three"] {
            install_in(&root, build, &source).unwrap();
        }
        put(&root.join(ENGINES).join("mods").join("sub").join("own.asi"), "own");
        put(&engine_in(&root, "one").join("mods").join("other.asi"), "other");
        std::fs::create_dir_all(engine_in(&root, "two").join("mods").join("empty")).unwrap();
        mark_started_in(&root, "three").unwrap();
        assert!(cleanup_in(&root, "three", "three").is_err());
        assert_eq!(names(&root.join(ENGINES)), vec!["mods".to_string(), "one".to_string(), "three".to_string()]);
        assert_eq!(read(&root.join(ENGINES).join("mods").join("sub").join("own.asi")), "own");
        assert_eq!(read(&engine_in(&root, "one").join("mods").join("other.asi")), "other");
    }

    #[test]
    fn unpacking_an_engine_again_keeps_its_mods() {
        let t = Temp::new("modsstay");
        let root = t.path().join("root");
        let source = engine_source(&t);
        let mods = engine_in(&root, "one").join("mods");
        put(&mods.join("sub").join("a.json"), "first");
        install_in(&root, "one", &source).unwrap();
        assert_eq!(read(&mods.join("sub").join("a.json")), "first");
        std::fs::remove_file(engine_in(&root, "one").join(INSTALLED)).unwrap();
        install_in(&root, "one", &source).unwrap();
        assert_eq!(read(&mods.join("sub").join("a.json")), "first");
        assert_eq!(names(&root.join(ENGINES)), vec!["one".to_string()]);

        let aside = root.join(ENGINES).join("mods-of-one");
        std::fs::rename(&mods, &aside).unwrap();
        install_in(&root, "one", &source).unwrap();
        assert_eq!(read(&mods.join("sub").join("a.json")), "first");
        assert!(!aside.exists());
    }

    #[test]
    fn cleanup_keeps_the_shaders_an_update_still_uses() {
        let t = Temp::new("sharedcache");
        let root = t.path().join("root");
        let source = engine_source(&t);
        install_in(&root, "one", &source).unwrap();
        install_in(&root, "two", &source).unwrap();
        put(&cache_in(&root, "one").join("pipelines").join("p.bin"), "1");
        put(&cache_in(&root, "zero").join("pipelines").join("p.bin"), "0");
        mark_started_in(&root, "two").unwrap();
        cleanup_in(&root, "two", "one").unwrap();
        assert_eq!(names(&root.join(ENGINES)), vec!["two".to_string()]);
        assert_eq!(names(&root.join(CACHES)), vec!["one".to_string()]);
    }

    #[test]
    fn cleanup_without_a_root_does_nothing() {
        let t = Temp::new("noroot");
        let root = t.path().join("missing");
        assert!(cleanup_in(&root, "two", "two").is_ok());
        mark_started_in(&root, "two").unwrap();
        assert!(cleanup_in(&root, "two", "two").is_ok());
        assert!(!root.join(ENGINES).exists() && !root.join(CACHES).exists());
    }

    #[test]
    fn removal_refuses_paths_outside_its_folder() {
        let t = Temp::new("refuse");
        let root = t.path().join("root");
        let outside = t.path().join("outside");
        put(&outside.join("keep.txt"), "keep");
        put(&data_in(&root).join("keep.txt"), "keep");
        let engines = root.join(ENGINES);
        std::fs::create_dir_all(&engines).unwrap();
        assert!(remove_inside(&engines, &outside, None).is_err());
        assert!(remove_inside(&engines, &data_in(&root), None).is_err());
        assert!(remove_inside(&engines, &engines.join("..").join(DATA), None).is_err());
        assert!(remove_inside(&engines, &root, None).is_err());
        assert_eq!(read(&outside.join("keep.txt")), "keep");
        assert_eq!(read(&data_in(&root).join("keep.txt")), "keep");
        assert!(remove_inside(&engines, &engines.join("absent"), None).is_ok());
    }

    #[test]
    fn cleanup_refuses_links_out_of_its_folders() {
        let t = Temp::new("links");
        let root = t.path().join("root");
        let outside = t.path().join("outside");
        put(&outside.join("keep.txt"), "keep");
        put(&data_in(&root).join("keep.txt"), "keep");
        std::fs::create_dir_all(root.join(ENGINES)).unwrap();
        std::fs::create_dir_all(root.join(STATE)).unwrap();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(&outside, root.join(ENGINES).join("old")).is_ok()
            && std::os::windows::fs::symlink_dir(data_in(&root), root.join(CACHES)).is_ok();
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, root.join(ENGINES).join("old")).is_ok()
            && std::os::unix::fs::symlink(data_in(&root), root.join(CACHES)).is_ok();
        mark_started_in(&root, "two").unwrap();
        let result = cleanup_in(&root, "two", "two");
        if made {
            assert!(result.is_err());
        }
        assert_eq!(read(&outside.join("keep.txt")), "keep");
        assert_eq!(read(&data_in(&root).join("keep.txt")), "keep");
    }

    #[test]
    fn first_start_follows_the_cache() {
        let t = Temp::new("first");
        let root = t.path().join("root");
        assert!(first_start_in(&root, "abc"));
        std::fs::create_dir_all(cache_in(&root, "abc")).unwrap();
        assert!(first_start_in(&root, "abc"));
        put(&cache_in(&root, "abc").join("pipelines").join("p.bin"), "p");
        assert!(!first_start_in(&root, "abc"));
        assert!(first_start_in(&root, "def"));
    }
}
