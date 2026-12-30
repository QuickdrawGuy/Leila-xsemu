use super::catalog::{sha, Entry};
use super::package::{program, Piece};
use super::state::{Placed, State};
use super::Shop;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LOOSE_MAX: u64 = 16 << 20;
const NOT_CARRIED: &[&str] = &["log", "tmp", "dmp", "leila-part"];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Area {
    Mods,
    Vise,
}

impl Area {
    pub const ALL: [Area; 2] = [Area::Mods, Area::Vise];

    pub fn of(e: &Entry) -> Area {
        if e.vise() { Area::Vise } else { Area::Mods }
    }

    pub fn dir(self, shop: &Shop) -> PathBuf {
        if self == Area::Vise { shop.vise() } else { shop.mods.clone() }
    }
}

pub struct Undo {
    dir: PathBuf,
    moved: Vec<(PathBuf, PathBuf)>,
    made: Vec<PathBuf>,
}

impl Undo {
    pub fn new(root: &Path) -> Undo {
        Undo { dir: root.join(format!("undo-{}", crate::share::stamp())), moved: Vec::new(), made: Vec::new() }
    }

    fn take(&mut self, file: &Path) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let to = self.dir.join(self.moved.len().to_string());
        std::fs::rename(file, &to).map_err(|e| format!("{} could not be moved. {e}", file.display()))?;
        self.moved.push((file.to_path_buf(), to));
        Ok(())
    }

    fn back(self) {
        for file in &self.made {
            let _ = std::fs::remove_file(file);
        }
        let mut stuck = false;
        for (file, kept) in self.moved.iter().rev() {
            let _ = file.parent().map(std::fs::create_dir_all);
            stuck |= std::fs::rename(kept, file).is_err();
        }
        if !stuck {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

struct Wanted<'a> {
    piece: &'a Piece,
    owners: BTreeSet<String>,
}

#[derive(PartialEq)]
enum Now {
    Gone,
    Same,
    Changed,
}

pub fn time(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos() as u64)
}

fn now(path: &Path, p: &Placed) -> Now {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return Now::Gone };
    if !meta.is_file() || meta.len() != p.size {
        return Now::Changed;
    }
    if p.time.is_some() && p.time == time(&meta) || sha(path).is_ok_and(|s| s == p.sha256) { Now::Same } else { Now::Changed }
}

pub fn same(path: &Path, piece: &Piece) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == piece.size) && sha(path).is_ok_and(|s| s == piece.sha256)
}

pub fn names(folder: &Path) -> BTreeMap<String, PathBuf> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file());
    files.filter_map(|p| Some((p.file_name()?.to_string_lossy().to_lowercase(), p))).filter(|(n, _)| program(n)).collect()
}

pub fn elsewhere(shop: &Shop, area: Area) -> Vec<BTreeMap<String, PathBuf>> {
    let others: &[PathBuf] = if area == Area::Mods { &shop.others } else { &[] };
    others.iter().map(|f| names(f)).collect()
}

pub fn blocker(others: &[BTreeMap<String, PathBuf>], piece: &Piece) -> Option<PathBuf> {
    if piece.to.contains('/') || !program(&piece.to) {
        return None;
    }
    let name = piece.to.to_lowercase();
    others.iter().filter_map(|f| f.get(&name)).find(|p| !same(p, piece)).cloned()
}

pub fn in_the_way(shop: &Shop, state: &State, area: Area, piece: &Piece) -> Option<PathBuf> {
    let dir = area.dir(shop);
    let path = dir.join(&piece.to);
    let theirs = match state.placed_in(area).get(&piece.to.to_lowercase()).filter(|_| area == Area::Vise || state.build == shop.build) {
        Some(p) => program(&p.to) && now(&path, p) == Now::Changed,
        None => std::fs::symlink_metadata(&path).is_ok(),
    };
    let folder = Path::new(&piece.to).ancestors().skip(1).map(|a| dir.join(a)).find(|a| a.is_file());
    folder.or_else(|| (theirs && !same(&path, piece)).then_some(path))
}

fn keep(shop: &Shop, p: &Placed, file: &Path) -> Result<(), String> {
    for id in &p.owners {
        let to = shop.kept(id).join(&p.to);
        std::fs::create_dir_all(to.parent().unwrap_or(&to)).map_err(|e| e.to_string())?;
        let part = PathBuf::from(format!("{}.leila-part", to.display()));
        crate::paths::copy_file(file, &part)?;
        std::fs::rename(&part, &to).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn tidy(root: &Path, file: &Path) {
    for dir in file.ancestors().skip(1).take_while(|d| *d != root && d.starts_with(root)) {
        if std::fs::remove_dir(dir).is_err() {
            return;
        }
    }
}

fn leave_old(shop: &Shop, state: &State) -> Result<(), String> {
    if state.build.is_empty() || state.build == shop.build {
        return Ok(());
    }
    let old = shop.mods_of(&state.build);
    if old == shop.mods || !old.is_dir() {
        return Ok(());
    }
    for p in state.placed.values() {
        let file = old.join(&p.to);
        match now(&file, p) {
            Now::Changed if !program(&p.to) => {
                keep(shop, p, &file)?;
                let _ = std::fs::remove_file(&file);
            }
            Now::Same => std::fs::remove_file(&file).map_err(|e| format!("The files could not be changed. {}: {e}", file.display()))?,
            _ => {}
        }
    }
    if state.items.values().any(|i| i.entry.kind.loads() && Area::of(&i.entry) == Area::Mods) {
        for rel in crate::paths::everything_in(&old).unwrap_or_default() {
            let (path, name) = (old.join(&rel), rel.to_string_lossy().replace('\\', "/").to_lowercase());
            let small = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= LOOSE_MAX);
            let carried = small && !program(&name) && !NOT_CARRIED.contains(&super::catalog::extension(&name).as_str());
            if carried && !state.placed.contains_key(&name) {
                let _ = carry_over(&path, &shop.mods.join(&rel));
            }
        }
    }
    Ok(())
}

fn carry_over(from: &Path, to: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Ok(());
    }
    std::fs::create_dir_all(to.parent().unwrap_or(to)).map_err(|e| e.to_string())?;
    let part = PathBuf::from(format!("{}.leila-part", to.display()));
    let done = crate::paths::copy_file(from, &part).and_then(|_| std::fs::rename(&part, to).map_err(|e| e.to_string()));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

pub fn rescue(shop: &Shop, state: &State) -> (Vec<String>, bool) {
    let engines = shop.cfg.install_dir.join("engines");
    let lasting = engines.join("mods");
    let waiting = (state.build != shop.build && !state.placed.is_empty()).then(|| shop.mods_of(&state.build));
    let (mut notes, mut programs) = (Vec::new(), false);
    for folder in std::fs::read_dir(&engines).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        let aside = folder.file_name().to_string_lossy().starts_with(crate::paths::MODS_ASIDE);
        let old = if aside { folder.path() } else { folder.path().join("mods") };
        let plain = std::fs::symlink_metadata(&old).is_ok_and(|m| m.is_dir());
        if old == shop.mods || folder.path() == lasting || waiting.as_ref() == Some(&old) || !plain {
            continue;
        }
        let files = match crate::paths::everything_in(&old) {
            Ok(files) => files,
            Err(e) => {
                notes.push(e);
                continue;
            }
        };
        let own = files.iter().any(|f| program(&f.to_string_lossy()));
        for rel in files {
            let (from, to) = (old.join(&rel), lasting.join(&rel));
            let spare = !own && crate::paths::same_content(&from, &shop.mods.join(&rel));
            let done = if spare || from.extension().is_some_and(|e| e == "leila-part") || crate::paths::same_content(&from, &to) {
                std::fs::remove_file(&from).map_err(|e| format!("The files could not be changed. {}: {e}", from.display()))
            } else {
                programs |= program(&rel.to_string_lossy());
                let aside = || shop.root.join("own").join(format!("{}-{}", folder.file_name().to_string_lossy(), crate::share::stamp())).join(&rel);
                crate::paths::move_new(&from, &if std::fs::symlink_metadata(&to).is_ok() { aside() } else { to })
            };
            notes.extend(done.err());
        }
        crate::paths::remove_empty(&old);
    }
    (notes, programs)
}

fn put(shop: &Shop, dir: &Path, piece: &Piece, owners: &BTreeSet<String>, p: &mut Placed) -> Result<(), String> {
    let to = dir.join(&piece.to);
    std::fs::create_dir_all(to.parent().unwrap_or(&to)).map_err(|e| e.to_string())?;
    let source = source(shop, piece, owners).ok_or_else(|| format!("{} is missing.", piece.from))?;
    let part = PathBuf::from(format!("{}.leila-part", to.display()));
    let _ = std::fs::remove_file(&part);
    let placed = crate::paths::copy_file(&source, &part).and_then(|_| {
        if !sha(&part).is_ok_and(|s| s == p.sha256) {
            return Err(format!("{} could not be copied in full.", piece.to));
        }
        if std::fs::symlink_metadata(&to).is_ok() {
            return Err(format!("{} is already there.", piece.to));
        }
        std::fs::rename(&part, &to).map_err(|e| e.to_string())
    });
    if let Err(e) = placed {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Check that your antivirus is not blocking Leila, then try again.\n{e}"));
    }
    p.time = std::fs::metadata(&to).ok().and_then(|m| time(&m));
    Ok(())
}

fn source(shop: &Shop, piece: &Piece, owners: &BTreeSet<String>) -> Option<PathBuf> {
    let kept = owners.iter().map(|id| shop.kept(id).join(&piece.to)).find(|p| !program(&piece.to) && p.is_file());
    kept.or_else(|| owners.iter().map(|id| shop.item(id).join(&piece.from)).find(|p| p.is_file()))
}

pub fn mirror(shop: &Shop, state: &mut State, strict: bool) -> Result<Vec<String>, String> {
    let any = state.items.values().any(|i| i.entry.kind.loads());
    if !any && state.placed.is_empty() && state.vise.is_empty() {
        return Ok(Vec::new());
    }
    let mut notes = Vec::new();
    if state.build != shop.build {
        if let Err(e) = leave_old(shop, state) {
            if strict {
                return Err(e);
            }
            notes.push(e);
            return Ok(notes);
        }
        state.build = shop.build.clone();
        state.placed.clear();
    }
    let mut undo = Undo::new(&shop.root);
    let done = Area::ALL.into_iter().try_for_each(|area| settle(shop, state, area, strict, &mut undo, &mut notes));
    match done {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&undo.dir);
            Ok(notes)
        }
        Err(e) => {
            undo.back();
            Err(e)
        }
    }
}

fn settle(shop: &Shop, state: &mut State, area: Area, strict: bool, undo: &mut Undo, notes: &mut Vec<String>) -> Result<(), String> {
    let dir = area.dir(shop);
    let items = state.items.clone();
    let others = elsewhere(shop, area);
    let mut wanted: BTreeMap<String, Wanted> = BTreeMap::new();
    for (id, item) in items.iter().filter(|(_, i)| i.on && i.entry.kind.loads() && Area::of(&i.entry) == area) {
        for piece in &item.pieces {
            if let Some(theirs) = blocker(&others, piece) {
                notes.push(format!("not used: {} of {id}, the player's own is in {}", piece.to, theirs.display()));
                continue;
            }
            let entry = wanted.entry(piece.to.to_lowercase()).or_insert_with(|| Wanted { piece, owners: BTreeSet::new() });
            if entry.piece.sha256 == piece.sha256 {
                entry.owners.insert(id.clone());
            } else {
                notes.push(format!("not used: {} of {id}, another one has the same file", piece.to));
            }
        }
    }
    for (key, p) in state.placed_in(area).clone() {
        let file = dir.join(&p.to);
        let is = now(&file, &p);
        let want = wanted.get(&key);
        if is == Now::Changed && !program(&p.to) {
            if let Err(e) = keep(shop, &p, &file) {
                if strict || want.is_none() {
                    notes.push(e.clone());
                    if strict {
                        return Err(e);
                    }
                    continue;
                }
            }
        }
        match (want, is) {
            (_, Now::Gone) => {
                state.placed_mut(area).remove(&key);
            }
            (_, Now::Changed) if program(&p.to) => {
                notes.push(format!("left alone, changed by someone else: {}", p.to));
                state.placed_mut(area).remove(&key);
            }
            (Some(w), is) if is == Now::Changed || w.piece.sha256 == p.from => {
                if let Some(p) = state.placed_mut(area).get_mut(&key) {
                    p.from = w.piece.sha256.clone();
                    p.owners = w.owners.clone();
                }
            }
            _ => match undo.take(&file) {
                Ok(()) => {
                    state.placed_mut(area).remove(&key);
                    tidy(&dir, &file);
                }
                Err(e) if strict => return Err(e),
                Err(e) => notes.push(e),
            },
        }
    }
    let mut new = Vec::new();
    for (key, w) in &wanted {
        if state.placed_in(area).contains_key(key) {
            continue;
        }
        if let Some(theirs) = in_the_way(shop, state, area, w.piece) {
            notes.push(format!("left alone, the player's own file: {}", theirs.display()));
            continue;
        }
        if std::fs::symlink_metadata(dir.join(&w.piece.to)).is_ok() {
            continue;
        }
        let from = source(shop, w.piece, &w.owners);
        let kept = from.as_ref().is_some_and(|f| w.owners.iter().any(|id| f.starts_with(shop.kept(id))));
        let (size, sha256) = match from.filter(|_| kept) {
            Some(f) => (std::fs::metadata(&f).map_err(|e| e.to_string())?.len(), sha(&f).map_err(|e| e.to_string())?),
            None => (w.piece.size, w.piece.sha256.clone()),
        };
        let p = Placed { to: w.piece.to.clone(), from: w.piece.sha256.clone(), sha256, size, time: None, owners: w.owners.clone() };
        state.placed_mut(area).insert(key.clone(), p);
        new.push(key.clone());
    }
    state.save(&shop.root)?;
    for key in new {
        let (Some(w), Some(p)) = (wanted.get(&key), state.placed_mut(area).get_mut(&key)) else { continue };
        match put(shop, &dir, w.piece, &w.owners, p) {
            Ok(()) => undo.made.push(dir.join(&w.piece.to)),
            Err(e) if strict => return Err(e),
            Err(e) => {
                state.placed_mut(area).remove(&key);
                notes.push(e);
            }
        }
    }
    let saved = state.save(&shop.root);
    if strict { saved } else { Ok(()) }
}
