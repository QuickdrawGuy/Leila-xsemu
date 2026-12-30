mod catalog;
mod header;
mod own;
mod package;
mod place;
mod state;

use crate::config::{Config, Options};
use crate::launch::{self, Shared};
use catalog::{Entry, Kind, Miss, Origin};
use own::Choices;
use package::{Package, Piece};
use place::Area;
use serde::{Deserialize, Serialize};
use state::{Installed, State};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

static STATE: Mutex<()> = Mutex::new(());
static TURN: Mutex<()> = Mutex::new(());
static STAGING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static STAGED: Condvar = Condvar::new();
static OFFLINE: AtomicBool = AtomicBool::new(false);
static RUNNING: Mutex<BTreeMap<String, Arc<AtomicBool>>> = Mutex::new(BTreeMap::new());

const PLAYING: &str = "Close the game first.";
const OWN_KEYS: [&str; 2] = ["F1", "F4"];
const ALONG_MAX: usize = 16;
const CORE: &str = "vise_core.dll";

pub struct Shop {
    root: PathBuf,
    build: String,
    mods: PathBuf,
    others: Vec<PathBuf>,
    data: PathBuf,
    controls: PathBuf,
    cfg: Config,
    base: String,
    releases: String,
    moves: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ClashKind {
    File,
    Said,
    Key,
    Save,
    Settings,
    Controls,
    Needs,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Clash {
    kind: ClashKind,
    soft: bool,
    blocked: bool,
    what: String,
    with_id: Option<String>,
    with_name: Option<String>,
    mine: Option<u64>,
    theirs: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    clashes: Vec<Clash>,
    accept: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    saves: Option<Vec<own::Row>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    free: Option<usize>,
    #[serde(skip)]
    ask: bool,
    #[serde(skip)]
    chosen: Vec<String>,
}

impl Check {
    fn stops(&self, accept: &str) -> bool {
        self.ask || self.clashes.iter().any(|c| c.blocked) || (!self.clashes.is_empty() && self.accept != accept)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Install,
    TurnOn,
    TurnOff,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    Plain,
    Back,
    Keep,
}

#[derive(Debug, Serialize)]
struct Have {
    version: String,
    on: bool,
    update: bool,
    date: u64,
}

#[derive(Debug, PartialEq, Serialize)]
struct Extra {
    id: String,
    name: String,
}

struct Along {
    entry: Entry,
    origin: Origin,
    have: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    kind: Kind,
    name: String,
    by: String,
    text: String,
    about: String,
    #[serde(rename = "use")]
    how: Option<String>,
    key: Option<String>,
    slot: Option<String>,
    pictures: usize,
    size: u64,
    version: String,
    added: String,
    changes: Option<String>,
    game_ok: bool,
    source: Origin,
    installed: Option<Have>,
    liked: bool,
    gone: bool,
    needs: Vec<String>,
    adds: Vec<Extra>,
    licence: Option<String>,
    page: Option<String>,
    failed: Option<&'static str>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Failed {
    name: String,
    text: &'static str,
}

fn why_not(code: u32) -> &'static str {
    match code {
        126 => "Did not start last time. A file it needs is missing.",
        127 => "Did not start last time. A file it needs has the wrong version.",
        193 => "Did not start last time. It is not made for 64-bit programs, or the file is damaged.",
        _ => "Did not start last time. Windows could not load it.",
    }
}

fn failed_in(log: &str) -> BTreeMap<String, &'static str> {
    let line = |l: &str| {
        let (name, rest) = l.strip_prefix("Mod ")?.split_once(" did not load (Windows error ")?;
        Some((name.to_lowercase(), why_not(rest.split_once(')')?.0.parse().ok()?)))
    };
    log.lines().filter_map(line).collect()
}

fn last_log(logs: &Path) -> Option<(u64, String)> {
    use std::io::Read;
    const START: u64 = 4 << 20;
    let number = |name: &str| name.strip_prefix("game-")?.strip_suffix(".log")?.parse::<u64>().ok();
    let (began, path) = std::fs::read_dir(logs).ok()?.flatten().filter_map(|e| Some((number(&e.file_name().to_string_lossy())?, e.path()))).max()?;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(START).read_to_end(&mut bytes).ok()?;
    Some((began, String::from_utf8_lossy(&bytes).into_owned()))
}

fn stem(to: &str) -> Option<String> {
    let (stem, ext) = to.rsplit_once('.')?;
    (!to.contains('/') && ["dll", "asi"].contains(&ext.to_lowercase().as_str())).then(|| stem.to_lowercase())
}

#[derive(Debug, Serialize)]
pub struct View {
    items: Vec<Item>,
    offline: bool,
    empty: bool,
    checked: u64,
    note: Option<String>,
    #[serde(rename = "allOff")]
    all_off: bool,
    mods: usize,
    failed: Vec<Failed>,
}

#[derive(Debug, Serialize)]
pub struct Answer {
    done: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    view: Option<View>,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<Check>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

fn unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn clear(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn whole(dir: &Path, e: &Entry) -> Option<Package> {
    Package::read(dir).filter(|p| p.entry.sha256 == e.sha256 && p.entry.kind == e.kind && p.pieces.iter().all(|x| place::same(&dir.join(&x.from), x)))
}

struct Shelf {
    dir: PathBuf,
    old: PathBuf,
    ready: PathBuf,
}

impl Shelf {
    fn back(self) {
        let _ = std::fs::rename(&self.dir, &self.ready);
        if self.old.exists() {
            let _ = clear(&self.dir);
            let _ = std::fs::rename(&self.old, &self.dir);
        }
    }
}

impl Shop {
    fn of(cfg: &Config) -> Shop {
        let install = &cfg.install_dir;
        let mut others = vec![install.join("engines").join("mods")];
        others.extend(std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("leila").join("mods")));
        Shop {
            root: install.join("workshop"),
            build: crate::engine::build(),
            mods: crate::engine::dir(install).join("mods"),
            others,
            data: cfg.data_dir(),
            controls: launch::controls_ini(cfg),
            cfg: cfg.clone(),
            base: catalog::BASE.into(),
            releases: catalog::RELEASES.into(),
            moves: own::MOVES,
        }
    }

    fn mods_of(&self, build: &str) -> PathBuf {
        crate::paths::engine_dir(&self.cfg.install_dir, build).join("mods")
    }

    fn item(&self, id: &str) -> PathBuf {
        self.root.join("items").join(id)
    }

    fn ready(&self, id: &str) -> PathBuf {
        self.root.join("ready").join(id)
    }

    fn replaced(&self, id: &str) -> PathBuf {
        self.root.join("replaced").join(id)
    }

    fn vise(&self) -> PathBuf {
        self.root.join("vise")
    }

    fn kept(&self, id: &str) -> PathBuf {
        self.root.join("kept").join(id)
    }

    fn read_list(&self, file: &Path) -> Vec<Entry> {
        let bytes = std::fs::metadata(file).ok().filter(|m| m.len() <= catalog::LIST_MAX).and_then(|_| std::fs::read(file).ok());
        bytes.and_then(|b| catalog::parse(&b, &self.base, &self.releases).ok()).unwrap_or_default()
    }

    fn listing(&self) -> Vec<(Entry, Origin)> {
        let tried: Vec<_> = self.read_list(&self.root.join("try").join(catalog::LIST)).into_iter().map(|e| (e, Origin::Try)).collect();
        let listed = self.read_list(&self.root.join(catalog::LIST)).into_iter().filter(|e| tried.iter().all(|(t, _)| t.id != e.id));
        let listed: Vec<_> = listed.map(|e| (e, Origin::Workshop)).collect();
        tried.into_iter().chain(listed).collect()
    }

    fn refresh(&self) -> Result<Option<String>, String> {
        let cached = self.root.join(catalog::LIST);
        match catalog::small(&format!("{}{}", self.base, catalog::LIST), catalog::LIST_MAX) {
            Ok(bytes) => {
                let list = match catalog::parse(&bytes, &self.base, &self.releases) {
                    Ok(list) => list,
                    Err(note) => return Ok(Some(note)),
                };
                std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
                let part = cached.with_extension("json.part");
                std::fs::write(&part, bytes).and_then(|_| std::fs::rename(&part, &cached)).map_err(|e| e.to_string())?;
                self.prune_pictures(&list);
                Ok(None)
            }
            Err(Miss::Absent) => {
                let _ = std::fs::remove_file(cached);
                Ok(None)
            }
            Err(Miss::Failed(e)) => Err(e),
        }
    }

    fn picture_file(&self, e: &Entry, index: usize) -> Option<PathBuf> {
        let name = format!("{}-{index}-{:.16}", e.id, own_hash(&format!("{} {}", e.pictures.get(index)?, e.item_version)));
        Some(self.root.join("pictures").join(name))
    }

    fn prune_pictures(&self, list: &[Entry]) {
        let used: Vec<PathBuf> = list.iter().flat_map(|e| (0..e.pictures.len()).filter_map(|i| self.picture_file(e, i))).collect();
        for e in std::fs::read_dir(self.root.join("pictures")).into_iter().flatten().flatten() {
            if !used.contains(&e.path()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    fn picture(&self, id: &str, index: usize) -> Result<String, String> {
        let gone = "This picture is not there any more.";
        let (e, origin) = self.listing().into_iter().find(|(e, _)| e.id == id).ok_or(gone)?;
        let path = e.pictures.get(index).ok_or(gone)?;
        let shown = |bytes: &[u8]| catalog::picture_type(bytes).map(|t| format!("data:{t};base64,{}", catalog::base64(bytes)));
        let read = |p: &Path| std::fs::metadata(p).ok().filter(|m| m.len() <= catalog::PICTURE_MAX).and_then(|_| std::fs::read(p).ok());
        if origin == Origin::Try && !path.contains("://") {
            return read(&self.root.join("try").join(path)).and_then(|b| shown(&b)).ok_or_else(|| gone.into());
        }
        let cached = self.picture_file(&e, index).ok_or(gone)?;
        if let Some(url) = read(&cached).and_then(|b| shown(&b)) {
            return Ok(url);
        }
        let url = catalog::address(&self.base, &self.releases, path).ok_or(gone)?;
        let bytes = catalog::small(&url, catalog::PICTURE_MAX)?;
        let url = shown(&bytes).ok_or("This picture could not be shown.")?;
        let part = cached.with_extension("part");
        let _ = std::fs::create_dir_all(self.root.join("pictures")).and_then(|_| std::fs::write(&part, &bytes)).and_then(|_| std::fs::rename(&part, &cached));
        Ok(url)
    }

    fn find(&self, state: &State, id: &str) -> Result<(Entry, Origin), String> {
        if !catalog::id_ok(id) {
            return Err(Miss::Absent.into());
        }
        let ready = || Package::read(&self.ready(id)).filter(|p| p.entry.id == id && p.origin == Origin::Mine).map(|p| (p.entry, p.origin));
        let had = || state.items.get(id).map(|i| (i.entry.clone(), i.origin));
        self.listing().into_iter().find(|(e, _)| e.id == id).or_else(ready).or_else(had).ok_or_else(|| Miss::Absent.into())
    }

    fn package(&self, e: &Entry) -> Option<(PathBuf, Package)> {
        [self.ready(&e.id), self.item(&e.id)].into_iter().find_map(|d| whole(&d, e).map(|p| (d, p)))
    }

    fn stage_all(&self, state: &State, id: &str, main: bool, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
        let e = if main { self.find(state, id)?.0 } else { state.items.get(id).ok_or("This is not added yet.")?.entry.clone() };
        let mut wanted: Vec<Entry> = along(state, &self.listing(), &e)?.into_iter().filter(|a| !a.have).map(|a| a.entry).collect();
        wanted.extend(main.then_some(e));
        wanted.retain(|e| self.package(e).is_none());
        let total: u64 = wanted.iter().map(|e| e.size).sum();
        let mut done = 0;
        for e in wanted {
            self.stage(state, &e.id, &mut |got, _| report(done + got, total))?;
            done += e.size;
        }
        Ok(())
    }

    fn stage(&self, state: &State, id: &str, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
        let (e, origin) = self.find(state, id)?;
        if self.package(&e).is_some() {
            return Ok(());
        }
        let _stage = Stage::begin(self.ready(id), &mut || report(0, e.size))?;
        if self.package(&e).is_some() {
            return Ok(());
        }
        let needed = (e.size >> 20) * 3 + 100;
        if crate::prereqs::free_space_mb(&self.root).is_some_and(|free| free < needed) {
            return Err(format!("There is not enough free space on this drive. Free about {needed} MB, then try again."));
        }
        let local = self.root.join("try").join(&e.file);
        let mut name = e.file.rsplit('/').next().unwrap_or_default().to_string();
        if e.kind == Kind::Controls && catalog::extension(&name) == "ini" && !name.eq_ignore_ascii_case(launch::CONTROLLERS) {
            name = "controls.ini".into();
        }
        let downloads = self.root.join("downloads");
        let got = downloads.join(format!("{}.{}", e.sha256, catalog::extension(&name)));
        let file = if origin == Origin::Try && !e.file.contains("://") {
            if !catalog::same(&local, &e) {
                return Err("The file in the try folder does not match its list, so Leila did not use it.".into());
            }
            &local
        } else {
            std::fs::create_dir_all(&downloads).map_err(|e| e.to_string())?;
            let url = catalog::address(&self.base, &self.releases, &e.file).filter(|_| origin != Origin::Mine).ok_or(Miss::Absent)?;
            catalog::item(&url, &e, &got, report)?;
            &got
        };
        let made = package::prepare(&e, origin, file, &name, &self.ready(id));
        if made.is_err() {
            let _ = clear(&self.ready(id));
        }
        if made.is_ok() || !file.starts_with(self.root.join("try")) {
            let _ = std::fs::remove_file(&got);
        }
        made.map(|_| ())
    }

    fn clashes(&self, state: &State, e: &Entry, pieces: Option<&[Piece]>, group: &[String], choices: &dyn Choices) -> Vec<Clash> {
        let blank = blank();
        let with = |i: &Installed| with(&i.entry);
        let on: Vec<&Installed> = state.items.values().filter(|i| i.on && !group.contains(&i.entry.id)).collect();
        let mut out = Vec::new();
        if let Some(pieces) = pieces {
            let area = Area::of(e);
            let others = place::elsewhere(self, area);
            for piece in pieces {
                if let Some(theirs) = place::in_the_way(self, state, area, piece).or_else(|| place::blocker(&others, piece)) {
                    let mine = std::fs::metadata(&theirs).ok().map(|m| crate::share::modified(&m));
                    out.push(Clash { blocked: true, what: piece.to.clone(), mine, ..blank.clone() });
                }
            }
            for i in on.iter().filter(|i| Area::of(&i.entry) == area) {
                out.extend(differing(&i.pieces, pieces).map(|p| Clash { what: p.to.clone(), ..with(i) }));
            }
        }
        for i in &on {
            if e.clashes.contains(&i.entry.id) || i.entry.clashes.contains(&e.id) {
                out.push(Clash { kind: ClashKind::Said, soft: !i.entry.kind.loads(), what: i.entry.name.clone(), ..with(i) });
            }
        }
        if e.kind.loads() {
            if let Some(key) = &e.key {
                let named = crate::controls::key_named(key);
                for i in on.iter().filter(|i| i.entry.kind.loads() && i.entry.key.as_ref().is_some_and(|k| crate::controls::key_named(k) == named)) {
                    out.push(Clash { kind: ClashKind::Key, soft: true, what: key.clone(), ..with(i) });
                }
                if OWN_KEYS.contains(&named.as_str()) {
                    out.push(Clash { kind: ClashKind::Key, soft: true, what: key.clone(), ..blank.clone() });
                }
            }
        }
        if matches!(e.kind, Kind::Preset | Kind::Controls) {
            out.extend(own::option_clashes(self, state, &e.id, e.kind, choices));
        }
        out
    }

    fn coming(&self, state: &State, e: &Entry, picks: Option<&[String]>, fresh: bool, choices: &dyn Choices) -> Result<(Vec<Clash>, Option<own::Picks>), String> {
        let along = along(state, &self.listing(), e)?;
        let mut group: Vec<String> = along.iter().map(|a| a.entry.id.clone()).collect();
        group.push(e.id.clone());
        let mut clashes = Vec::new();
        let mut together: Vec<(&Entry, Vec<Piece>)> = Vec::new();
        for (one, have) in along.iter().map(|a| (&a.entry, a.have)).chain([(e, !fresh)]) {
            let pieces = if have { state.items.get(&one.id).map(|i| i.pieces.clone()) } else { self.package(one).map(|(_, p)| p.pieces) };
            if one.id == e.id || !state.items.get(&one.id).is_some_and(|i| i.on) {
                clashes.extend(self.clashes(state, one, pieces.as_deref(), &group, choices));
            }
            let pieces = pieces.unwrap_or_default();
            for (other, theirs) in together.iter().filter(|(o, _)| Area::of(o) == Area::of(one)) {
                clashes.extend(differing(theirs, &pieces).map(|p| Clash { blocked: true, what: p.to.clone(), ..with(other) }));
            }
            together.push((one, pieces));
        }
        let off: Vec<&str> = clashes.iter().filter(|c| !c.soft && !c.blocked).filter_map(|c| c.with_id.as_deref()).collect();
        let off = off.into_iter().filter(|id| state.items.get(*id).is_some_and(|i| i.entry.kind.loads())).map(String::from).collect();
        let more = needing(state, off).into_iter().filter(|c| c.with_id.as_ref().is_none_or(|id| !group.contains(id)));
        clashes.extend(more.collect::<Vec<_>>());
        let from = if fresh { self.package(e).map(|(dir, _)| dir) } else { Some(self.item(&e.id)) };
        let picks = match from.filter(|_| e.kind == Kind::Save) {
            Some(dir) => Some(own::picks(self, state, &e.id, &dir, picks)?),
            None => None,
        };
        if let Some(p) = picks.as_ref().filter(|p| !p.ask) {
            clashes.extend(own::save_clashes(state, &e.id, p));
        }
        Ok((clashes, picks))
    }

    fn check(&self, state: &State, id: &str, action: Action, picks: Option<&[String]>, choices: &dyn Choices) -> Result<Check, String> {
        let had = state.items.get(id).ok_or("This is not added yet.");
        let (version, (clashes, picks)) = match action {
            Action::Install => {
                let (e, _) = self.find(state, id)?;
                let coming = self.coming(state, &e, picks, true, choices)?;
                (e.item_version, coming)
            }
            Action::TurnOn => {
                let i = had?;
                let picks = picks.or(Some(i.picks.as_slice()).filter(|p| !p.is_empty()));
                (i.entry.item_version.clone(), self.coming(state, &i.entry, picks, false, choices)?)
            }
            Action::TurnOff | Action::Remove => {
                let i = had?;
                let mut clashes = if action == Action::Remove { own::changed_since(self, i, choices) } else { Vec::new() };
                if i.on && i.entry.kind.loads() {
                    clashes.extend(needing(state, vec![id.to_string()]));
                }
                (i.entry.item_version.clone(), (clashes, None))
            }
        };
        let (free, ask) = (picks.as_ref().map(|p| p.free), picks.as_ref().is_some_and(|p| p.ask));
        let (saves, chosen) = picks.map(|p| (p.rows, p.chosen)).unzip();
        let shown = serde_json::to_string(&(&clashes, &saves, &chosen)).map_err(|e| e.to_string())?;
        let accept = format!("{:.32}", own_hash(&format!("{id} {action:?} {version} {shown}")));
        Ok(Check { clashes, accept, saves, free, ask, chosen: chosen.unwrap_or_default() })
    }

    fn settle(&self, state: &State) {
        for e in std::fs::read_dir(self.root.join("items")).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".old") else { continue };
            let current = self.item(id);
            let known = state.items.get(id).map(|i| i.entry.sha256.as_str());
            if known.is_some() && Package::read(&current).map(|p| p.entry.sha256).as_deref() == known {
                let _ = clear(&e.path());
            } else if clear(&current).is_ok() {
                let _ = if known.is_some() { std::fs::rename(e.path(), current).map_err(|e| e.to_string()) } else { clear(&e.path()) };
            }
        }
        for e in std::fs::read_dir(self.root.join("replaced")).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(id) = name.strip_suffix(".old") {
                let _ = if self.replaced(id).exists() { clear(&e.path()) } else { std::fs::rename(e.path(), self.replaced(id)).map_err(|e| e.to_string()) };
            } else if name.ends_with(".new") {
                let _ = clear(&e.path());
            }
        }
    }

    fn scripts(&self, state: &State) -> Option<PathBuf> {
        let on = !state.all_off && state.items.values().any(|i| i.on && i.entry.kind.loads() && i.entry.vise());
        Some(self.vise()).filter(|dir| on && dir.join(CORE).is_file())
    }

    fn shelve(&self, id: &str) -> Result<Option<Shelf>, String> {
        let ready = self.ready(id);
        if !ready.exists() {
            return Ok(None);
        }
        let shelf = Shelf { dir: self.item(id), old: self.item(&format!("{id}.old")), ready };
        std::fs::create_dir_all(self.root.join("items")).map_err(|e| e.to_string())?;
        clear(&shelf.old)?;
        if shelf.dir.exists() {
            std::fs::rename(&shelf.dir, &shelf.old).map_err(|e| format!("The files could not be changed. {e}"))?;
        }
        if let Err(e) = std::fs::rename(&shelf.ready, &shelf.dir) {
            if shelf.old.exists() {
                let _ = std::fs::rename(&shelf.old, &shelf.dir);
            }
            return Err(format!("The files could not be changed. {e}"));
        }
        Ok(Some(shelf))
    }

    fn use_items(&self, state: &mut State, items: Vec<Installed>, clashes: &[Clash]) -> Result<(), String> {
        let before = state.clone();
        turn_off(state, clashes);
        for item in items {
            state.items.insert(item.entry.id.clone(), Installed { on: true, ..item });
        }
        self.mirrored(state, before)
    }

    fn put_own(&self, state: &mut State, item: Installed, clashes: &[Clash], choices: &dyn Choices) -> Result<(), String> {
        let before = state.clone();
        turn_off(state, clashes);
        let off: Vec<&String> = before.items.iter().filter(|(id, i)| i.on && state.items.get(*id).is_some_and(|now| !now.on)).map(|(id, _)| id).collect();
        if off.is_empty() {
            return own::put(self, state, item, choices);
        }
        self.mirrored(state, before.clone())?;
        let done = own::put(self, state, item, choices);
        if done.is_err() {
            for id in off {
                state.items.entry(id.clone()).and_modify(|i| i.on = true);
            }
            let _ = place::mirror(self, state, false);
            let _ = state.save(&self.root);
        }
        done
    }

    fn mirrored(&self, state: &mut State, before: State) -> Result<(), String> {
        let done = place::mirror(self, state, true).and_then(|_| state.save(&self.root));
        if done.is_err() {
            *state = before;
            let _ = state.save(&self.root);
        }
        done
    }

    fn fresh(&self, state: &State, entry: Entry, origin: Origin) -> Result<Installed, String> {
        let (_, package) = self.package(&entry).ok_or("The download is not there any more. Try again.")?;
        let earlier = state.items.get(&entry.id).cloned();
        Ok(Installed {
            entry,
            origin,
            date: unix(),
            on: true,
            pieces: package.pieces,
            slots: earlier.as_ref().map(|i| i.slots.clone()).unwrap_or_default(),
            picks: earlier.as_ref().map(|i| i.picks.clone()).unwrap_or_default(),
            print: earlier.and_then(|i| i.print),
        })
    }

    fn bring(&self, state: &mut State, main: Installed, check: &Check, choices: &dyn Choices) -> Result<(), String> {
        let id = main.entry.id.clone();
        let mut items = Vec::new();
        let mut new = Vec::new();
        for a in along(state, &self.listing(), &main.entry)? {
            match state.items.get(&a.entry.id) {
                Some(i) if i.on => {}
                Some(i) => items.push(i.clone()),
                None => {
                    new.push(a.entry.id.clone());
                    items.push(self.fresh(state, a.entry, a.origin)?);
                }
            }
        }
        if self.package(&main.entry).is_some_and(|(dir, _)| dir == self.ready(&id)) {
            new.push(id.clone());
        }
        items.push(main);
        let mut shelves = Vec::new();
        let mut done = Ok(());
        for id in &new {
            match self.shelve(id) {
                Ok(shelf) => shelves.extend(shelf),
                Err(e) => {
                    done = Err(e);
                    break;
                }
            }
        }
        let done = done.and_then(|_| match items.pop() {
            Some(item) if !item.entry.kind.loads() => self.put_own(state, item, &check.clashes, choices),
            last => {
                items.extend(last);
                self.use_items(state, items, &check.clashes)
            }
        });
        if done.is_err() {
            shelves.into_iter().rev().for_each(Shelf::back);
            return done;
        }
        for shelf in shelves {
            let _ = clear(&shelf.old);
        }
        for id in new.iter().chain([&id]) {
            let _ = clear(&self.ready(id));
        }
        Ok(())
    }

    fn install(&self, state: &mut State, id: &str, accept: &str, picks: Option<&[String]>, choices: &dyn Choices) -> Result<Option<Check>, String> {
        let (entry, origin) = self.find(state, id)?;
        let mut item = self.fresh(state, entry, origin)?;
        let check = match self.check(state, id, Action::Install, picks, choices) {
            Ok(check) => check,
            Err(e) => {
                if picks.is_none() {
                    let _ = clear(&self.ready(id));
                }
                return Err(e);
            }
        };
        if check.stops(accept) {
            return Ok(Some(check));
        }
        item.picks = check.chosen.clone();
        self.bring(state, item, &check, choices).map(|_| None)
    }

    fn turn(&self, state: &mut State, id: &str, on: bool, accept: &str, choices: &dyn Choices) -> Result<Option<Check>, String> {
        let mut item = state.items.get(id).cloned().ok_or("This is not added yet.")?;
        if on == item.on && !on {
            return Ok(None);
        }
        if on {
            let check = self.check(state, id, Action::TurnOn, None, choices)?;
            if check.stops(accept) {
                return Ok(Some(check));
            }
            item.picks = check.chosen.clone();
            return self.bring(state, item, &check, choices).map(|_| None);
        }
        let before = state.clone();
        if item.entry.kind.loads() {
            let check = self.check(state, id, Action::TurnOff, None, choices)?;
            if check.stops(accept) {
                return Ok(Some(check));
            }
            turn_off(state, &check.clashes);
            state.items.entry(id.into()).and_modify(|i| i.on = false);
            return self.mirrored(state, before).map(|_| None);
        }
        if !own::changed_since(self, &item, choices).is_empty() {
            return Err("You changed this since you added it. Delete it here, and Leila asks what you want to keep.".into());
        }
        own::give_back(self, &item, choices)?;
        state.items.entry(id.into()).and_modify(|i| {
            i.on = false;
            i.slots.clear();
            i.print = None;
        });
        state.save(&self.root)?;
        let _ = clear(&self.replaced(id));
        Ok(None)
    }

    fn remove(&self, state: &mut State, id: &str, choice: Choice, accept: &str, choices: &dyn Choices) -> Result<Option<Check>, String> {
        let item = state.items.get(id).cloned().ok_or("This is not added any more.")?;
        let check = self.check(state, id, Action::Remove, None, choices)?;
        let unsaid = choice == Choice::Plain && check.clashes.iter().any(|c| c.kind != ClashKind::Needs);
        if check.stops(accept) || unsaid {
            return Ok(Some(check));
        }
        if choice == Choice::Keep { own::keep_played(self, &item, choices)? } else { own::give_back(self, &item, choices)? }
        let before = state.clone();
        turn_off(state, &check.clashes);
        state.items.remove(id);
        if item.entry.kind.loads() {
            self.mirrored(state, before)?;
        } else {
            state.save(&self.root)?;
            let _ = clear(&self.replaced(id));
        }
        let _ = clear(&self.item(id));
        let _ = clear(&self.ready(id));
        Ok(None)
    }

    fn take_file(&self, state: &State, path: &Path) -> Result<String, String> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = catalog::extension(&name);
        if !["zip", "asi", "dll"].contains(&ext.as_str()) {
            return Err("Choose a ZIP, ASI or DLL file.".into());
        }
        let size = std::fs::metadata(path).ok().filter(|m| m.is_file()).ok_or("Leila cannot open this file.")?.len();
        if size == 0 || size > catalog::ITEM_MAX {
            return Err("This file is empty or larger than 512 MB.".into());
        }
        let sha256 = catalog::sha(path).map_err(|e| format!("Leila cannot open this file. {e}"))?;
        let id = match state.items.values().find(|i| i.origin == Origin::Mine && i.entry.sha256 == sha256) {
            Some(i) => i.entry.id.clone(),
            None => self.free_id(state, &name),
        };
        let secs = unix();
        let (y, m, d) = crate::share::civil((secs / 86_400) as i64);
        let today = format!("{y:04}-{m:02}-{d:02}");
        let entry = Entry {
            id: id.clone(),
            kind: Kind::Mod,
            name: catalog::line(name.rsplit_once('.').map_or(&name, |(stem, _)| stem), 80),
            by: String::new(),
            text: String::new(),
            about: String::new(),
            how: None,
            key: None,
            pictures: Vec::new(),
            file: name.clone(),
            size,
            sha256,
            item_version: today.clone(),
            added: today,
            changes: None,
            game: Vec::new(),
            clashes: Vec::new(),
            needs: Vec::new(),
            runs: None,
            licence: None,
            source: None,
        };
        self.clear_ready();
        let ready = self.ready(&id);
        let sound = package::prepare(&entry, Origin::Mine, path, &name, &ready)
            .and_then(|p| p.pieces.iter().filter(|p| stem(&p.to).is_some()).try_for_each(|p| header::check(&ready.join(&p.from))));
        if let Err(e) = sound {
            let _ = clear(&self.ready(&id));
            return Err(e);
        }
        Ok(id)
    }

    fn clear_ready(&self) {
        let running = running();
        for e in std::fs::read_dir(self.root.join("ready")).into_iter().flatten().flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            if id.starts_with("mine-") && !running.contains_key(&id) {
                let _ = clear(&e.path());
            }
        }
    }

    fn free_id(&self, state: &State, name: &str) -> String {
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_ascii_lowercase();
        let words: Vec<&str> = stem.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let plain = format!("mine-{:.48}", if words.is_empty() { "file".into() } else { words.join("-") });
        let ids = std::iter::once(plain.clone()).chain((2..).map(|n| format!("{plain}-{n}")));
        ids.into_iter().find(|id| !state.items.contains_key(id)).unwrap_or(plain)
    }

    fn view(&self, state: &State, offline: bool, note: Option<String>) -> View {
        let listing = self.listing();
        let known = state.checked > 0 && !offline;
        let mut items: Vec<Item> = listing.iter().map(|(e, origin)| shown(state, &listing, e, *origin, false)).collect();
        for i in state.items.values().filter(|i| listing.iter().all(|(e, _)| e.id != i.entry.id)) {
            let mut item = shown(state, &listing, &i.entry, i.origin, i.origin == Origin::Try || i.origin == Origin::Workshop && known);
            item.pictures = 0;
            items.push(item);
        }
        let empty = known && listing.iter().all(|(_, o)| *o != Origin::Workshop);
        let present: BTreeMap<String, PathBuf> = self.others.iter().rev().chain([&self.mods]).flat_map(|folder| place::names(folder)).collect();
        let (began, log) = last_log(&self.cfg.logs_dir()).unwrap_or_default();
        let mut failed = failed_in(&log);
        for item in &mut items {
            let Some(have) = state.items.get(&item.id).filter(|i| i.on && i.entry.kind.loads()) else { continue };
            let found: Vec<&str> = have.pieces.iter().filter_map(|p| failed.remove(&stem(&p.to)?)).collect();
            item.failed = found.first().copied().filter(|_| have.date <= began);
        }
        let failed = present.values().filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            let text = failed.get(&stem(&name)?)?;
            Some(Failed { name, text })
        });
        View {
            failed: failed.collect(),
            items,
            offline,
            empty,
            checked: state.checked,
            note: note.or_else(|| state.note.clone()),
            all_off: state.all_off,
            mods: present.len(),
        }
    }
}

fn own_hash(text: &str) -> String {
    use sha2::Digest;
    catalog::hex(&sha2::Sha256::digest(text))
}

fn shown(state: &State, listing: &[(Entry, Origin)], e: &Entry, source: Origin, gone: bool) -> Item {
    let have = state.items.get(&e.id);
    let on = |id: &String| state.items.get(id).is_some_and(|i| i.on);
    let adds = along(state, listing, e).unwrap_or_default().into_iter().map(|a| a.entry).filter(|e| !on(&e.id)).map(|e| Extra { id: e.id, name: e.name }).collect();
    let slots: Vec<&str> = have.filter(|i| i.on).map(|i| i.slots.iter().map(|s| s.name.as_str()).collect()).unwrap_or_default();
    Item {
        failed: None,
        id: e.id.clone(),
        kind: e.kind,
        name: e.name.clone(),
        by: e.by.clone(),
        text: e.text.clone(),
        about: e.about.clone(),
        how: e.how.clone(),
        key: e.key.clone(),
        slot: Some(slots.join(", ")).filter(|s| !s.is_empty()),
        pictures: e.pictures.len(),
        size: e.size,
        version: e.item_version.clone(),
        added: e.added.clone(),
        changes: e.changes.clone(),
        game_ok: catalog::game_ok(e),
        source,
        installed: have.map(|i| Have { version: i.entry.item_version.clone(), on: i.on, update: i.entry.item_version != e.item_version, date: i.date }),
        liked: state.liked.contains(&e.id),
        gone,
        needs: e.needs.clone(),
        adds,
        licence: e.licence.clone(),
        page: e.source.clone(),
    }
}

fn blank() -> Clash {
    Clash { kind: ClashKind::File, soft: false, blocked: false, what: String::new(), with_id: None, with_name: None, mine: None, theirs: None }
}

fn with(e: &Entry) -> Clash {
    Clash { with_id: Some(e.id.clone()), with_name: Some(e.name.clone()), ..blank() }
}

fn differing<'a>(theirs: &'a [Piece], ours: &'a [Piece]) -> impl Iterator<Item = &'a Piece> {
    let ours: BTreeMap<String, &str> = ours.iter().map(|p| (p.to.to_lowercase(), p.sha256.as_str())).collect();
    theirs.iter().filter(move |p| ours.get(&p.to.to_lowercase()).is_some_and(|sha| **sha != p.sha256))
}

fn along(state: &State, listing: &[(Entry, Origin)], e: &Entry) -> Result<Vec<Along>, String> {
    fn walk(state: &State, listing: &[(Entry, Origin)], e: &Entry, seen: &mut Vec<String>, out: &mut Vec<Along>) -> Result<(), String> {
        for id in &e.needs {
            if seen.contains(id) {
                continue;
            }
            seen.push(id.clone());
            let had = state.items.get(id).map(|i| Along { entry: i.entry.clone(), origin: i.origin, have: true });
            let listed = || listing.iter().find(|(e, _)| e.id == *id).map(|(e, origin)| Along { entry: e.clone(), origin: *origin, have: false });
            let found = had.or_else(listed).filter(|a| a.entry.kind.loads() && seen.len() <= ALONG_MAX);
            let found = found.ok_or("This needs something that is not in the Workshop right now. Look for new things, then try again.")?;
            walk(state, listing, &found.entry, seen, out)?;
            out.push(found);
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(state, listing, e, &mut vec![e.id.clone()], &mut out)?;
    Ok(out)
}

fn needing(state: &State, off: Vec<String>) -> Vec<Clash> {
    let mut gone = off;
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(id) = gone.get(at).cloned() {
        at += 1;
        let what = state.items.get(&id).map(|i| i.entry.name.clone()).unwrap_or_default();
        for i in state.items.values().filter(|i| i.on && i.entry.needs.contains(&id)) {
            if !gone.contains(&i.entry.id) {
                gone.push(i.entry.id.clone());
                out.push(Clash { kind: ClashKind::Needs, what: what.clone(), ..with(&i.entry) });
            }
        }
    }
    out
}

fn turn_off(state: &mut State, clashes: &[Clash]) {
    for id in clashes.iter().filter(|c| !c.soft).filter_map(|c| c.with_id.as_ref()) {
        if let Some(i) = state.items.get_mut(id).filter(|i| i.entry.kind.loads()) {
            i.on = false;
        }
    }
}

fn alone() -> MutexGuard<'static, ()> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn running() -> MutexGuard<'static, BTreeMap<String, Arc<AtomicBool>>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

fn next_turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

struct Stage(PathBuf);

impl Stage {
    fn begin(at: PathBuf, going: &mut dyn FnMut() -> bool) -> Result<Stage, String> {
        let mut all = STAGING.lock().unwrap_or_else(|e| e.into_inner());
        while all.contains(&at) {
            all = STAGED.wait_timeout(all, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
            if !going() {
                return Err(crate::download::STOPPED.into());
            }
        }
        all.insert(at.clone());
        Ok(Stage(at))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        STAGING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
        STAGED.notify_all();
    }
}

struct Run(String);

impl Run {
    fn begin(id: &str) -> Result<(Run, Arc<AtomicBool>), String> {
        let mut all = running();
        if all.contains_key(id) {
            return Err("Leila is already working on this one.".into());
        }
        let stop = Arc::new(AtomicBool::new(false));
        all.insert(id.into(), stop.clone());
        Ok((Run(id.into()), stop))
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        running().remove(&self.0);
    }
}

struct Live;

impl Choices for Live {
    fn now(&self) -> Options {
        Config::load().options
    }

    fn set(&self, next: Options) -> Result<(), String> {
        next.validate()?;
        let facts = crate::hardware::facts_here(crate::specs());
        let cfg = Config::try_update(|cfg| {
            let mut before = crate::presets::Undo::of(&cfg.options, &cfg.presets);
            before.look = crate::enhancements::look(cfg);
            crate::presets::remember(&mut cfg.presets, &before, &facts);
            cfg.set_options(next);
            Ok(())
        })?;
        let _ = crate::game_settings::apply(&cfg.data_dir(), &cfg.options);
        Ok(())
    }
}

pub fn before_start(cfg: &Config) -> Result<Vec<String>, String> {
    let _alone = alone();
    ready_to_start(&Shop::of(cfg))
}

fn ready_to_start(shop: &Shop) -> Result<Vec<String>, String> {
    let mut state = State::load(&shop.root)?;
    shop.settle(&state);
    let mirrored = place::mirror(shop, &mut state, false);
    let (rescued, programs) = place::rescue(shop, &state);
    let mut notes = mirrored?;
    notes.extend(rescued);
    if programs {
        notes.extend(place::mirror(shop, &mut state, false)?);
    }
    Ok(notes)
}

pub fn mod_files(cfg: &Config) -> Vec<PathBuf> {
    let shop = Shop::of(cfg);
    std::iter::once(&shop.mods).chain(&shop.others).flat_map(|folder| place::names(folder).into_values()).collect()
}

pub fn mod_names(cfg: &Config) -> Vec<String> {
    mod_files(cfg).iter().filter_map(|f| Some(f.file_name()?.to_string_lossy().into_owned())).collect()
}

pub fn all_off(cfg: &Config) -> bool {
    let _alone = alone();
    State::load(&Shop::of(cfg).root).is_ok_and(|s| s.all_off)
}

pub fn scripts(cfg: &Config) -> Option<PathBuf> {
    let shop = Shop::of(cfg);
    if !shop.vise().join(CORE).is_file() {
        return None;
    }
    let _alone = alone();
    shop.scripts(&State::load(&shop.root).ok()?)
}

async fn work<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

fn idle(shared: &Shared) -> Result<(), String> {
    let _turn = next_turn();
    if *shared.busy.lock().unwrap() {
        return Err(shared.busy_text(PLAYING));
    }
    if launch::game_running() { Err(PLAYING.into()) } else { Ok(()) }
}

fn now_view(shop: &Shop, state: &State) -> View {
    shop.view(state, OFFLINE.load(Ordering::SeqCst), None)
}

type Change<'a> = &'a dyn Fn(&Shop, &mut State) -> Result<Option<Check>, String>;

fn change(shared: &Arc<Shared>, root: Option<&Path>, f: Change) -> Result<Answer, String> {
    let _turn = next_turn();
    let _held = shared.hold()?;
    let cfg = crate::idle_config()?;
    if launch::game_running() {
        return Err(PLAYING.into());
    }
    launch::keep_picture();
    let shop = Shop::of(&cfg);
    if root.is_some_and(|r| r != shop.root) {
        return Err("Leila's folder was moved meanwhile. Try again.".into());
    }
    let _alone = alone();
    let mut state = State::load(&shop.root)?;
    shop.settle(&state);
    let check = f(&shop, &mut state)?;
    Ok(Answer { done: check.is_none(), view: check.is_none().then(|| now_view(&shop, &state)), check, id: None })
}

fn download(app: &AppHandle, shared: &Shared, id: &str, main: bool) -> Result<(Run, PathBuf), String> {
    idle(shared)?;
    let (run, stop) = Run::begin(id)?;
    let shop = Shop::of(&Config::load());
    let state = {
        let _alone = alone();
        State::load(&shop.root)?
    };
    let mut shown: Option<std::time::Instant> = None;
    shop.stage_all(&state, id, main, &mut |got, total| {
        if got >= total || shown.is_none_or(|at| at.elapsed().as_millis() >= 100) {
            shown = Some(std::time::Instant::now());
            let _ = app.emit("workshop-progress", serde_json::json!({ "id": id, "got": got, "total": total }));
        }
        !stop.load(Ordering::SeqCst)
    })?;
    if stop.load(Ordering::SeqCst) { Err(crate::download::STOPPED.into()) } else { Ok((run, shop.root)) }
}

type Held<'a> = tauri::State<'a, Arc<Shared>>;

#[tauri::command]
pub async fn workshop_state(refresh: bool) -> Result<View, String> {
    work(move || {
        let shop = Shop::of(&Config::load());
        let fresh = refresh.then(|| shop.refresh());
        if let Some(got) = &fresh {
            OFFLINE.store(got.is_err(), Ordering::SeqCst);
        }
        let _alone = alone();
        let mut state = State::load(&shop.root)?;
        if let Some(Ok(None)) = &fresh {
            state.checked = unix();
            let _ = state.save(&shop.root);
        }
        Ok(shop.view(&state, OFFLINE.load(Ordering::SeqCst), fresh.and_then(|f| f.ok().flatten())))
    })
    .await
}

#[tauri::command]
pub async fn workshop_picture(id: String, index: usize) -> Result<String, String> {
    work(move || Shop::of(&Config::load()).picture(&id, index)).await
}

#[tauri::command]
pub async fn workshop_check(id: String, action: Action, picks: Option<Vec<String>>) -> Result<Check, String> {
    work(move || {
        let shop = Shop::of(&Config::load());
        let _alone = alone();
        shop.check(&State::load(&shop.root)?, &id, action, picks.as_deref(), &Live)
    })
    .await
}

#[tauri::command]
pub async fn workshop_install(id: String, accept: String, picks: Option<Vec<String>>, app: AppHandle, shared: Held<'_>) -> Result<Answer, String> {
    let shared = shared.inner().clone();
    work(move || {
        let (_run, root) = download(&app, &shared, &id, true)?;
        change(&shared, Some(&root), &|shop, state| shop.install(state, &id, &accept, picks.as_deref(), &Live))
    })
    .await
}

#[tauri::command]
pub fn workshop_stop(id: String) {
    if let Some(stop) = running().get(&id) {
        stop.store(true, Ordering::SeqCst);
    }
}

#[tauri::command]
pub async fn workshop_turn(id: String, on: bool, accept: String, app: AppHandle, shared: Held<'_>) -> Result<Answer, String> {
    let shared = shared.inner().clone();
    work(move || {
        let ready = on.then(|| download(&app, &shared, &id, false)).transpose()?;
        change(&shared, ready.as_ref().map(|(_, root)| root.as_path()), &|shop, state| shop.turn(state, &id, on, &accept, &Live))
    })
    .await
}

#[tauri::command]
pub async fn workshop_remove(id: String, choice: Choice, accept: String, shared: Held<'_>) -> Result<Answer, String> {
    let shared = shared.inner().clone();
    work(move || change(&shared, None, &|shop, state| shop.remove(state, &id, choice, &accept, &Live))).await
}

#[tauri::command]
pub async fn workshop_like(id: String, on: bool) -> Result<View, String> {
    work(move || {
        if !catalog::id_ok(&id) {
            return Err(Miss::Absent.into());
        }
        let shop = Shop::of(&Config::load());
        let _alone = alone();
        let mut state = State::load(&shop.root)?;
        if on { state.liked.insert(id) } else { state.liked.remove(&id) };
        state.save(&shop.root)?;
        Ok(now_view(&shop, &state))
    })
    .await
}

#[tauri::command]
pub async fn workshop_all(on: bool) -> Result<View, String> {
    work(move || {
        let shop = Shop::of(&Config::load());
        let _alone = alone();
        let mut state = State::load(&shop.root)?;
        state.all_off = !on;
        state.save(&shop.root)?;
        Ok(now_view(&shop, &state))
    })
    .await
}

#[tauri::command]
pub async fn workshop_add_file(path: String, shared: Held<'_>) -> Result<Answer, String> {
    let shared = shared.inner().clone();
    work(move || {
        let id = Mutex::new(String::new());
        let answer = change(&shared, None, &|shop, state| {
            let new = shop.take_file(state, Path::new(&path))?;
            *id.lock().unwrap_or_else(|e| e.into_inner()) = new.clone();
            shop.install(state, &new, "", None, &Live)
        })?;
        let id = id.into_inner().unwrap_or_else(|e| e.into_inner());
        Ok(Answer { id: (!answer.done).then_some(id), ..answer })
    })
    .await
}

#[cfg(test)]
mod tests;
