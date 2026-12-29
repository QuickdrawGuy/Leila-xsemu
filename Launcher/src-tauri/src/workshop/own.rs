use super::catalog::{hex, line, sha, Kind};
use super::state::{Installed, Slot, State};
use super::{Clash, ClashKind, Shop};
use crate::config::Options;
use crate::{saves, share};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub trait Choices {
    fn now(&self) -> Options;
    fn set(&self, next: Options) -> Result<(), String>;
}

const CHOICES: &str = "options.json";
const KEYS: &str = "controls.ini";
const PADS: &str = crate::launch::CONTROLLERS;

pub fn print(dir: &Path) -> String {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&path, base, out);
            } else {
                let rel = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().to_lowercase();
                out.push((rel, sha(&path).unwrap_or_else(|_| "unreadable".into())));
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files);
    if files.is_empty() {
        return String::new();
    }
    files.sort();
    let mut hash = Sha256::new();
    for (name, sha) in files {
        hash.update(format!("{name}\n{sha}\n"));
    }
    hex(&hash.finalize())
}

pub fn options_print(o: &Options) -> String {
    let value = serde_json::to_value(o).unwrap_or_default();
    hex(&Sha256::digest(value.to_string()))
}

fn controls_files(shop: &Shop) -> [(&'static str, PathBuf); 2] {
    [(KEYS, shop.controls.clone()), (PADS, shop.controls.with_file_name(PADS))]
}

fn controls_print(shop: &Shop) -> String {
    let all: String = controls_files(shop).iter().map(|(name, p)| format!("{name} {}\n", sha(p).unwrap_or_default())).collect();
    hex(&Sha256::digest(all))
}

pub fn is_profile(container: &str) -> bool {
    container.split('~').next().is_some_and(|stem| stem.eq_ignore_ascii_case("player"))
}

fn date(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| share::modified(&m)).filter(|t| *t > 0)
}

fn newest(dir: &Path) -> Option<u64> {
    let all = std::fs::read_dir(dir).ok()?.flatten().filter_map(|e| date(&e.path().join("manifest")));
    all.max().or_else(|| date(dir))
}

pub const MOVES: bool = true;

pub struct Pick {
    pub slot: Slot,
    pub mine: Option<u64>,
    pub there: bool,
    pub holder: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub pick: String,
    pub title: String,
    pub from: String,
    pub to: Option<String>,
    pub date: u64,
}

pub struct Picks {
    pub set: String,
    pub list: Vec<Pick>,
    pub rows: Vec<Row>,
    pub chosen: Vec<String>,
    pub free: usize,
    pub ask: bool,
}

fn holder(state: &State, slot: &Slot, print: &str) -> Option<String> {
    let has = |i: &Installed| i.on && i.slots.iter().any(|s| s.place.eq_ignore_ascii_case(&slot.place) && s.print == print);
    state.items.iter().find(|(_, i)| has(i)).map(|(id, _)| id.clone()).filter(|_| !print.is_empty())
}

struct Room<'a> {
    dir: PathBuf,
    have: BTreeMap<String, u64>,
    earlier: &'a [Slot],
    used: BTreeSet<String>,
}

impl Room<'_> {
    fn number(container: &str) -> Option<u32> {
        saves::slot_number(&container.to_ascii_uppercase())
    }

    fn free(&self, number: u32) -> bool {
        !self.have.keys().chain(&self.used).any(|c| Room::number(c) == Some(number))
    }

    fn kept(&self, from: &str) -> Option<String> {
        let own = self.earlier.iter().filter(|s| s.from == from && !s.print.is_empty());
        own.filter(|s| print(&self.dir.join(&s.container)) == s.print).map(|s| s.container.clone()).next()
    }

    fn lowest(&self) -> Option<String> {
        (0..saves::AUTOSAVE).find(|n| self.free(*n)).map(saves::slot_container)
    }

    fn instead(&self, from: &str) -> Option<String> {
        let open = |container: &String| {
            let name = container.to_ascii_lowercase();
            self.have.contains_key(&name) && !self.used.contains(&name) && !self.earlier.iter().any(|s| s.container.eq_ignore_ascii_case(container))
        };
        let own = Room::number(from).filter(|n| *n != saves::AUTOSAVE).map(saves::slot_container).filter(|c| open(c));
        let oldest = (0..saves::AUTOSAVE).map(saves::slot_container).filter(|c| open(c)).min_by_key(|c| self.have[&c.to_ascii_lowercase()]);
        own.or(oldest)
    }
}

pub fn picks(shop: &Shop, state: &State, id: &str, from: &Path, wanted: Option<&[String]>) -> Result<Picks, String> {
    let preview = saves::preview(&shop.data, from).map_err(|_| "Leila found no mod and no save in it.")?;
    let set = &preview.sets[preview.chosen];
    let looks = saves::looks(from, &set.id)?;
    let saves = share::saves_dir(&shop.data);
    let (user, _) = saves::own(&saves);
    let dir = saves.join(saves::XUID).join(&user);
    let folders = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path());
    let have: BTreeMap<String, u64> =
        folders.filter_map(|p| Some((p.file_name()?.to_string_lossy().to_ascii_lowercase(), newest(&p).unwrap_or(0)))).collect();
    let stem = |container: &str| container.split('~').next().unwrap_or_default().to_ascii_lowercase();
    let all: Vec<&saves::Slot> = set.slots.iter().filter(|s| !is_profile(&s.id) && !stem(&s.id).starts_with("settings")).collect();
    if all.is_empty() {
        return Err("Leila found no save that you can load in it.".into());
    }
    let item = state.items.get(id);
    let before: Vec<String> = item.map(|i| i.picks.iter().filter(|p| all.iter().any(|s| s.id == **p)).cloned().collect()).unwrap_or_default();
    let (chosen, ask) = match wanted {
        Some([]) => return Err("Choose at least one save.".into()),
        Some(w) if w.iter().any(|p| all.iter().all(|s| s.id != *p)) => return Err("This save is not in it any more. Choose again.".into()),
        Some(w) => (w.to_vec(), false),
        None if all.len() == 1 => (vec![all[0].id.clone()], false),
        None => (before.clone(), before.is_empty()),
    };
    if let Some(l) = chosen.iter().filter_map(|c| looks.get(c)).find(|l| l.broken) {
        return Err(format!("The save {} is damaged. Nothing was changed.", line(&l.title, 80)));
    }
    let earlier = item.filter(|i| i.on).map(|i| i.slots.as_slice()).unwrap_or_default();
    let mut room = Room { dir, have, earlier, used: BTreeSet::new() };
    let free = (0..saves::AUTOSAVE).filter(|n| room.free(*n)).count();
    let moves = |s: &saves::Slot| shop.moves && looks.get(&s.id).is_some_and(|l| l.moves);
    let mut places: BTreeMap<String, String> = BTreeMap::new();
    for wave in [true, false] {
        let group: Vec<&saves::Slot> = all.iter().copied().filter(|s| chosen.contains(&s.id) == wave).collect();
        for s in &group {
            if let Some(to) = room.kept(&s.id).or_else(|| (!moves(s)).then(|| s.id.clone())) {
                room.used.insert(to.to_ascii_lowercase());
                places.insert(s.id.clone(), to);
            }
        }
        for s in group.iter().filter(|s| !places.contains_key(&s.id)).collect::<Vec<_>>() {
            let to = room.lowest().or_else(|| room.instead(&s.id).filter(|_| wave));
            if wave && to.is_none() {
                return Err("The game has room for 15 saves. Choose fewer.".into());
            }
            if let Some(to) = to {
                room.used.insert(to.to_ascii_lowercase());
                places.insert(s.id.clone(), to);
            }
        }
    }
    let at = |from: &saves::Slot, to: &str| {
        let date = looks.get(&from.id).and_then(|l| l.date).unwrap_or(from.date);
        let place = format!("{}/{user}/{to}", saves::XUID);
        let dir = saves.join(&place);
        let there = dir.exists();
        let slot = Slot { container: to.into(), from: from.id.clone(), name: saves::friendly(to), place, date, print: String::new() };
        let holder = if there { holder(state, &slot, &print(&dir)) } else { None };
        let holder = holder.filter(|h| h != id || room.earlier.iter().any(|s| s.container == to && s.from == from.id));
        Pick { slot, mine: newest(&dir).filter(|_| there), there, holder }
    };
    let mut list = Vec::new();
    let mut rows = Vec::new();
    for s in &all {
        let pick = places.get(&s.id).map(|to| at(s, to));
        let title = looks.get(&s.id).map(|l| line(&l.title, 80)).filter(|t| !t.is_empty()).unwrap_or_else(|| s.name.clone());
        let fits = pick.as_ref().filter(|p| !p.there || p.holder.as_deref() == Some(id));
        let picked = chosen.contains(&s.id);
        if picked || wanted.is_none() {
            let date = looks.get(&s.id).and_then(|l| l.date).unwrap_or(s.date);
            rows.push(Row { pick: s.id.clone(), title, from: s.name.clone(), to: fits.map(|p| p.slot.name.clone()), date });
        }
        list.extend(pick.filter(|_| picked));
    }
    if !room.have.keys().any(|c| is_profile(c)) {
        list.extend(set.slots.iter().filter(|s| is_profile(&s.id)).map(|s| at(s, &s.id)));
    }
    Ok(Picks { set: set.id.clone(), list, rows, chosen, free, ask })
}

fn hands_over(state: &State, picks: &Picks, id: &str) -> bool {
    state.items.get(id).is_some_and(|i| {
        i.slots.iter().all(|s| picks.list.iter().any(|p| p.holder.as_deref() == Some(id) && p.slot.place.eq_ignore_ascii_case(&s.place)))
    })
}

fn clash(kind: ClashKind, what: &str) -> Clash {
    Clash { kind, soft: false, blocked: false, what: what.into(), with_id: None, with_name: None, mine: None, theirs: None }
}

fn with(mut c: Clash, state: &State, id: Option<&String>) -> Clash {
    if let Some(item) = id.and_then(|id| state.items.get(id)) {
        c.with_id = Some(item.entry.id.clone());
        c.with_name = Some(item.entry.name.clone());
    }
    c
}

pub fn save_clashes(state: &State, id: &str, picks: &Picks) -> Vec<Clash> {
    let there = picks.list.iter().filter(|p| p.there && p.holder.as_deref() != Some(id));
    there
        .map(|p| {
            let c = Clash { mine: p.mine, theirs: Some(p.slot.date), ..clash(ClashKind::Save, &p.slot.name) };
            with(c, state, p.holder.as_ref().filter(|h| hands_over(state, picks, h)))
        })
        .collect()
}

fn active(state: &State, kind: Kind, print: &str) -> Option<String> {
    state.items.iter().find(|(_, i)| i.on && i.entry.kind == kind && i.print.as_deref() == Some(print)).map(|(id, _)| id.clone())
}

pub fn option_clashes(shop: &Shop, state: &State, id: &str, kind: Kind, choices: &dyn Choices) -> Vec<Clash> {
    let (of, print) = match kind {
        Kind::Preset => (ClashKind::Settings, options_print(&choices.now())),
        _ => (ClashKind::Controls, controls_print(shop)),
    };
    if kind == Kind::Controls && controls_files(shop).iter().all(|(_, p)| !p.exists()) {
        return Vec::new();
    }
    let on = active(state, kind, &print);
    if on.as_deref() == Some(id) {
        return Vec::new();
    }
    vec![with(clash(of, ""), state, on.as_ref())]
}

pub fn changed_since(shop: &Shop, item: &Installed, choices: &dyn Choices) -> Vec<Clash> {
    if !item.on {
        return Vec::new();
    }
    match item.entry.kind {
        Kind::Mod | Kind::Menu => Vec::new(),
        Kind::Save => {
            let saves = share::saves_dir(&shop.data);
            let changed = item.slots.iter().filter(|s| s.print.is_empty() || print(&saves.join(&s.place)) != s.print);
            changed.map(|s| Clash { mine: newest(&saves.join(&s.place)), theirs: Some(s.date), ..clash(ClashKind::Save, &s.name) }).collect()
        }
        Kind::Preset if item.print.as_deref() == Some(options_print(&choices.now()).as_str()) => Vec::new(),
        Kind::Controls if item.print.as_deref() == Some(controls_print(shop).as_str()) => Vec::new(),
        Kind::Preset => vec![clash(ClashKind::Settings, "")],
        Kind::Controls => vec![clash(ClashKind::Controls, "")],
    }
}

struct Swap {
    dir: PathBuf,
    old: PathBuf,
}

impl Swap {
    fn fill(shop: &Shop, id: &str, fill: impl FnOnce(&Path) -> Result<(), String>) -> Result<Swap, String> {
        let dir = shop.replaced(id);
        let (new, old) = (dir.with_file_name(format!("{id}.new")), dir.with_file_name(format!("{id}.old")));
        for spare in [&new, &old] {
            if spare.exists() {
                std::fs::remove_dir_all(spare).map_err(|e| e.to_string())?;
            }
        }
        std::fs::create_dir_all(&new).map_err(|e| e.to_string())?;
        let done = fill(&new).and_then(|_| {
            if dir.exists() {
                std::fs::rename(&dir, &old).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&new, &dir).map_err(|e| e.to_string())
        });
        let swap = Swap { dir, old };
        if let Err(e) = done {
            let _ = std::fs::remove_dir_all(&new);
            if !swap.dir.exists() {
                swap.back();
            }
            return Err(e);
        }
        Ok(swap)
    }

    fn back(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        if self.old.exists() {
            let _ = std::fs::rename(&self.old, &self.dir);
        }
    }

    fn keep(self) {
        let _ = std::fs::remove_dir_all(&self.old);
    }
}

fn whole_copy(from: &Path, to: &Path) -> Result<(), String> {
    saves::copy_tree(from, to)?;
    if print(from) != print(to) { Err("Your save could not be kept safe, so nothing was changed.".into()) } else { Ok(()) }
}

fn put_save(shop: &Shop, state: &mut State, item: &mut Installed, from: &Path) -> Result<(), String> {
    let id = item.entry.id.clone();
    let picks = picks(shop, state, &id, from, Some(&item.picks).filter(|p| !p.is_empty()).map(Vec::as_slice))?;
    if picks.ask {
        return Err("Choose at least one save.".into());
    }
    let saves = share::saves_dir(&shop.data);
    let had = state.items.get(&id).filter(|i| i.on);
    let earlier: Vec<Slot> = had.map(|i| i.slots.clone()).unwrap_or_default();
    let more = had.map(|i| i.picks.clone()).unwrap_or_default().into_iter().filter(|p| !picks.chosen.contains(p));
    item.picks = more.chain(picks.chosen.iter().cloned()).collect();
    let rest: Vec<Slot> = earlier.into_iter().filter(|s| !picks.list.iter().any(|p| p.slot.place.eq_ignore_ascii_case(&s.place))).collect();
    let given: Vec<String> = picks.list.iter().filter_map(|p| p.holder.clone()).filter(|h| *h != id && hands_over(state, &picks, h)).collect();
    let swap = Swap::fill(shop, &id, |new| {
        for s in &rest {
            let kept = shop.replaced(&id).join(&s.container);
            if kept.is_dir() {
                whole_copy(&kept, &new.join(&s.container))?;
            }
        }
        for p in picks.list.iter().filter(|p| p.there) {
            let from = match p.holder.as_ref().filter(|h| **h == id || given.contains(h)) {
                Some(h) => shop.replaced(h).join(&p.slot.container),
                None => saves.join(&p.slot.place),
            };
            if from.is_dir() {
                whole_copy(&from, &new.join(&p.slot.container))?;
            }
        }
        Ok(())
    })?;
    let before = state.clone();
    item.on = true;
    item.slots = rest.into_iter().chain(picks.list.iter().map(|p| p.slot.clone()).filter(|s| !is_profile(&s.container))).collect();
    for other in &given {
        if let Some(o) = state.items.get_mut(other) {
            o.on = false;
            o.slots.clear();
        }
    }
    state.items.insert(id.clone(), item.clone());
    let list: Vec<(String, String)> = picks.list.iter().map(|p| (p.slot.from.clone(), p.slot.container.clone())).collect();
    let done = state.save(&shop.root).and_then(|_| saves::import_to(&shop.data, from, &picks.set, &list, false).map(|_| ()));
    if let Err(e) = done {
        *state = before;
        let _ = state.save(&shop.root);
        swap.back();
        return Err(e);
    }
    swap.keep();
    for other in &given {
        let _ = std::fs::remove_dir_all(shop.replaced(other));
    }
    let saves = share::saves_dir(&shop.data);
    if let Some(i) = state.items.get_mut(&id) {
        for s in i.slots.iter_mut().filter(|s| list.iter().any(|(_, to)| *to == s.container)) {
            s.print = print(&saves.join(&s.place));
        }
    }
    let _ = state.save(&shop.root);
    Ok(())
}

fn profile(dir: &Path, now: &Options) -> Result<Options, String> {
    let mut files = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(e.path());
            } else if super::catalog::extension(&e.file_name().to_string_lossy()) == "json" {
                files.push(e.path());
            }
        }
    }
    files.sort();
    let mut last = "There are no Leila settings in it.".to_string();
    for file in files {
        match share::launcher_profile(&file, true, now.clone()) {
            Ok(options) => return Ok(options),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn stand_down(shop: &Shop, state: &mut State, id: &str, kind: Kind, handed: Option<&Path>) {
    let on: Vec<String> = state.items.iter().filter(|(i, x)| *i != id && x.on && x.entry.kind == kind).map(|(i, _)| i.clone()).collect();
    for other in on {
        let Some(o) = state.items.get_mut(&other) else { continue };
        let kept = shop.replaced(&other);
        if handed == Some(kept.as_path()) || leave(shop, o).is_ok() {
            let _ = std::fs::remove_dir_all(kept);
        }
        o.on = false;
        o.print = None;
    }
}

fn earlier(shop: &Shop, state: &State, kind: Kind, print: &str) -> Option<PathBuf> {
    active(state, kind, print).map(|id| shop.replaced(&id)).filter(|d| d.is_dir())
}

fn put_preset(shop: &Shop, state: &mut State, item: &mut Installed, from: &Path, choices: &dyn Choices) -> Result<(), String> {
    let id = item.entry.id.clone();
    let now = choices.now();
    let next = profile(from, &now)?;
    let had = earlier(shop, state, Kind::Preset, &options_print(&now));
    let swap = Swap::fill(shop, &id, |new| match &had {
        Some(dir) => crate::paths::copy_file(&dir.join(CHOICES), &new.join(CHOICES)),
        None => share::launcher_profile(&new.join(CHOICES), false, now.clone()).map(|_| ()),
    })?;
    let before = state.clone();
    item.on = true;
    item.print = Some(options_print(&next));
    state.items.insert(id.clone(), item.clone());
    if let Err(e) = state.save(&shop.root).and_then(|_| choices.set(next)) {
        *state = before;
        let _ = state.save(&shop.root);
        swap.back();
        return Err(e);
    }
    swap.keep();
    stand_down(shop, state, &id, Kind::Preset, had.as_deref());
    if let Some(i) = state.items.get_mut(&id) {
        i.print = Some(options_print(&choices.now()));
    }
    let _ = state.save(&shop.root);
    Ok(())
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for e in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(e.path());
            } else if e.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                return Some(e.path());
            }
        }
    }
    None
}

fn set_file(to: &Path, from: Option<&Path>) -> Result<(), String> {
    let Some(from) = from else {
        return match std::fs::remove_file(to) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    };
    std::fs::create_dir_all(to.parent().unwrap_or(to)).map_err(|e| e.to_string())?;
    let part = to.with_extension("ini.part");
    crate::paths::copy_file(from, &part)?;
    std::fs::rename(&part, to).map_err(|e| e.to_string())
}

fn restore_controls(shop: &Shop, from: &Path) -> Result<(), String> {
    let mut first = Ok(());
    for (name, to) in controls_files(shop) {
        let kept = from.join(name);
        first = first.and(set_file(&to, kept.is_file().then_some(kept.as_path())));
    }
    first
}

fn keep_controls(shop: &Shop, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for (name, file) in controls_files(shop) {
        if file.is_file() {
            crate::paths::copy_file(&file, &to.join(name))?;
        }
    }
    Ok(())
}

fn put_controls(shop: &Shop, state: &mut State, item: &mut Installed, from: &Path) -> Result<(), String> {
    let id = item.entry.id.clone();
    let read = |p: &Path| crate::engine_ini::read_file(p);
    let (keys, pads) = (find_file(from, KEYS), find_file(from, PADS));
    let texts = (keys.as_deref().map(read).transpose()?, pads.as_deref().map(read).transpose()?);
    if !crate::controls::shared_ok(&shop.cfg, texts.0.as_deref(), texts.1.as_deref()) {
        return Err("There are no Leila controls in it.".into());
    }
    let had = earlier(shop, state, Kind::Controls, &controls_print(shop));
    let swap = Swap::fill(shop, &id, |new| match &had {
        Some(dir) => saves::copy_tree(dir, new),
        None => keep_controls(shop, new),
    })?;
    let aside = shop.root.join(format!("undo-{}", share::stamp()));
    let before = state.clone();
    item.on = true;
    item.print = Some(String::new());
    state.items.insert(id.clone(), item.clone());
    let done = keep_controls(shop, &aside).and_then(|_| state.save(&shop.root)).and_then(|_| {
        for ((_, to), from) in controls_files(shop).iter().zip([&keys, &pads]) {
            if let Some(from) = from {
                set_file(to, Some(from))?;
            }
        }
        Ok(())
    });
    if let Err(e) = done {
        if restore_controls(shop, &aside).is_ok() {
            let _ = std::fs::remove_dir_all(&aside);
        }
        *state = before;
        let _ = state.save(&shop.root);
        swap.back();
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&aside);
    swap.keep();
    stand_down(shop, state, &id, Kind::Controls, had.as_deref());
    if let Some(i) = state.items.get_mut(&id) {
        i.print = Some(controls_print(shop));
    }
    let _ = state.save(&shop.root);
    Ok(())
}

pub fn put(shop: &Shop, state: &mut State, mut item: Installed, choices: &dyn Choices) -> Result<(), String> {
    let from = shop.item(&item.entry.id);
    match item.entry.kind {
        Kind::Save => put_save(shop, state, &mut item, &from),
        Kind::Preset => put_preset(shop, state, &mut item, &from, choices),
        _ => put_controls(shop, state, &mut item, &from),
    }
}

fn aside(shop: &Shop, name: &str) -> Result<PathBuf, String> {
    let title = share::title_dir(&shop.data).unwrap_or_else(|_| shop.data.join("7952987A"));
    let dir = title.join("backups").join(format!("{name}-{}", share::stamp()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn give_back(shop: &Shop, item: &Installed, choices: &dyn Choices) -> Result<(), String> {
    if !item.on {
        return Ok(());
    }
    let kept = shop.replaced(&item.entry.id);
    let changed = !changed_since(shop, item, choices).is_empty();
    match item.entry.kind {
        Kind::Mod | Kind::Menu => Ok(()),
        Kind::Save => {
            let saves = share::saves_dir(&shop.data);
            share::replace_saves(&shop.data, |incoming| {
                if saves.is_dir() {
                    saves::copy_tree(&saves, incoming)?;
                }
                for s in &item.slots {
                    let (dir, old) = (incoming.join(&s.place), kept.join(&s.container));
                    if dir.exists() {
                        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
                    }
                    if old.is_dir() {
                        whole_copy(&old, &dir)?;
                    }
                }
                Ok(item.slots.len())
            })
            .map(|_| ())
        }
        Kind::Preset => {
            let now = choices.now();
            let old = stored(&kept.join(CHOICES)).ok_or("Your earlier settings could not be read, so nothing was changed.")?;
            if changed {
                share::launcher_profile(&aside(shop, "launcher-settings")?.join("settings.json"), false, now.clone())?;
            }
            choices.set(crate::presets::usable(old, &now))
        }
        Kind::Controls => {
            let now = shop.root.join(format!("undo-{}", share::stamp()));
            keep_controls(shop, &now)?;
            if changed {
                saves::copy_tree(&now, &aside(shop, "controls")?)?;
            }
            let done = restore_controls(shop, &kept);
            if done.is_err() && restore_controls(shop, &now).is_err() {
                return done;
            }
            let _ = std::fs::remove_dir_all(&now);
            done
        }
    }
}

fn stored(file: &Path) -> Option<Options> {
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    serde_json::from_value(value.get("options")?.clone()).ok()
}

pub fn keep_played(shop: &Shop, item: &Installed, choices: &dyn Choices) -> Result<(), String> {
    if item.entry.kind != Kind::Save {
        return leave(shop, item);
    }
    let saves = share::saves_dir(&shop.data);
    let (as_added, played): (Vec<Slot>, Vec<Slot>) =
        item.slots.iter().cloned().partition(|s| !s.print.is_empty() && print(&saves.join(&s.place)) == s.print);
    leave(shop, &Installed { slots: played, ..item.clone() })?;
    if as_added.is_empty() { Ok(()) } else { give_back(shop, &Installed { slots: as_added, ..item.clone() }, choices) }
}

pub fn leave(shop: &Shop, item: &Installed) -> Result<(), String> {
    if !item.on || item.entry.kind.loads() {
        return Ok(());
    }
    if item.entry.kind == Kind::Save && share::has_saves(&shop.data) {
        share::backup_saves(&shop.data)?;
    }
    let kept = shop.replaced(&item.entry.id);
    if !std::fs::read_dir(&kept).is_ok_and(|mut d| d.next().is_some()) {
        return Ok(());
    }
    if item.entry.kind != Kind::Save {
        let name = if item.entry.kind == Kind::Preset { "launcher-settings" } else { "controls" };
        return saves::copy_tree(&kept, &aside(shop, name)?);
    }
    let to = aside(shop, "replaced-saves")?;
    for s in &item.slots {
        let old = kept.join(&s.container);
        if old.is_dir() {
            whole_copy(&old, &to.join(&s.place))?;
        }
    }
    Ok(())
}
