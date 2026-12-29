use serde::Serialize;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::share::{self, Outcome, SAVES_FILES_MAX, SAVES_MAX};

pub(crate) const XUID: &str = "0009000000000001";
const SCID: &str = "00000000-0000-0000-0000-00007952987a";
const TITLE: &str = "7952987A";
const DEPTH: usize = 12;
const ENTRIES_MAX: usize = 200_000;
const MANIFEST_MAX: u64 = 64 << 10;
const SAME: u64 = 2;

enum Place {
    Zip(usize),
    File(PathBuf),
}

struct Raw {
    parts: Vec<String>,
    place: Place,
    size: u64,
    date: u64,
    manifest: Option<Vec<u8>>,
}

struct Blob {
    name: String,
    place: Place,
    size: u64,
    date: u64,
}

struct Found {
    set: String,
    container: String,
    version: u64,
    date: u64,
    blobs: Vec<Blob>,
}

struct Source {
    zip: Option<zip::ZipArchive<std::fs::File>>,
    found: Vec<Found>,
}

fn number(v: &str) -> Option<u64> {
    let digits = v.strip_prefix('v')?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn save_file(parts: &[String]) -> bool {
    let n = parts.len();
    n >= 3 && share::container(&parts[n - 3]) && number(&parts[n - 2]).is_some() && share::blob(&parts[n - 1])
}

fn blob_count(mut rest: &[u8]) -> Option<usize> {
    let mut n = 0usize;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        rest = tail.get(u32::from_le_bytes(*len) as usize..)?;
        n += 1;
    }
    n.checked_sub(2)
}

pub(crate) fn linked(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn list_dir(root: &Path) -> Result<Vec<Raw>, String> {
    let mut out = Vec::new();
    let mut seen = 0;
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let read = match std::fs::read_dir(&dir) {
            Ok(read) => read,
            Err(_) if depth > 0 => continue,
            Err(e) => return Err(format!("Leila cannot open that folder. {e}")),
        };
        for e in read.flatten() {
            seen += 1;
            if seen > ENTRIES_MAX {
                return Err("That folder holds too many files. Pick the folder with the saves in it.".into());
            }
            let Ok(meta) = e.metadata() else { continue };
            if linked(&meta) {
                continue;
            }
            let path = e.path();
            if meta.is_dir() {
                if depth < DEPTH {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let parts: Vec<String> = path.strip_prefix(root).unwrap_or(&path).iter().map(|c| c.to_string_lossy().into_owned()).collect();
            if !meta.is_file() || !save_file(&parts) {
                continue;
            }
            if out.len() >= SAVES_FILES_MAX {
                return Err("That folder holds too many save files.".into());
            }
            let manifest = (parts[parts.len() - 1] == "manifest" && meta.len() <= MANIFEST_MAX).then(|| std::fs::read(&path).ok()).flatten();
            out.push(Raw { parts, size: meta.len(), date: share::modified(&meta), manifest, place: Place::File(path) });
        }
    }
    Ok(out)
}

fn list_zip(path: &Path) -> Result<(zip::ZipArchive<std::fs::File>, Vec<Raw>), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| "Pick a ZIP file or a folder.".to_string())?;
    if zip.len() > SAVES_FILES_MAX {
        return Err("The ZIP holds too many files.".into());
    }
    let mut out = Vec::new();
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = f.enclosed_name().ok_or("The ZIP has an unsafe path in it.")?;
        if f.is_dir() {
            continue;
        }
        let parts: Vec<String> = name.iter().map(|c| c.to_string_lossy().into_owned()).collect();
        if !save_file(&parts) {
            continue;
        }
        let size = f.size();
        let date = f.last_modified().map_or(0, share::unix);
        let manifest = if parts[parts.len() - 1] == "manifest" && size <= MANIFEST_MAX {
            let mut bytes = Vec::new();
            f.by_ref().take(MANIFEST_MAX).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            Some(bytes)
        } else {
            None
        };
        out.push(Raw { parts, place: Place::Zip(i), size, date, manifest });
    }
    Ok((zip, out))
}

fn newest(raw: Vec<Raw>) -> Vec<Found> {
    let mut groups: BTreeMap<(String, String), BTreeMap<u64, Vec<Raw>>> = BTreeMap::new();
    for r in raw {
        let n = r.parts.len();
        let key = (r.parts[..n - 3].join("/"), r.parts[n - 3].clone());
        let version = number(&r.parts[n - 2]).unwrap_or(0);
        groups.entry(key).or_default().entry(version).or_default().push(r);
    }
    let name = |r: &Raw| r.parts[r.parts.len() - 1].clone();
    let mut out = Vec::new();
    for ((set, container), versions) in groups {
        for (version, files) in versions.into_iter().rev() {
            let Some(manifest) = files.iter().find(|r| name(r) == "manifest") else { continue };
            let Some(count) = manifest.manifest.as_deref().and_then(blob_count) else { continue };
            let date = manifest.date;
            let wanted: Vec<String> = (0..count).map(|i| i.to_string()).chain(["manifest".to_string()]).collect();
            if !wanted.iter().all(|w| files.iter().any(|r| &name(r) == w)) {
                continue;
            }
            let blobs = files
                .into_iter()
                .filter(|r| wanted.contains(&name(r)))
                .map(|r| Blob { name: name(&r), size: r.size, date: r.date, place: r.place })
                .collect();
            out.push(Found { set, container, version, date, blobs });
            break;
        }
    }
    out
}

impl Source {
    fn open(from: &Path) -> Result<Source, String> {
        let meta = std::fs::metadata(from).map_err(|_| "Leila cannot find that file or folder.".to_string())?;
        let source = if meta.is_dir() {
            Source { zip: None, found: newest(list_dir(from)?) }
        } else {
            let (zip, raw) = list_zip(from)?;
            Source { zip: Some(zip), found: newest(raw) }
        };
        if source.found.is_empty() {
            return Err("No saves found there. Pick a ZIP or folder with saves.".into());
        }
        Ok(source)
    }

    fn read(&mut self, blob: &Blob, budget: &mut u64) -> Result<Vec<u8>, String> {
        *budget = budget.checked_sub(blob.size).ok_or("The saves exceed the 512 MB limit.")?;
        let mut bytes = Vec::new();
        match &blob.place {
            Place::File(p) => std::fs::File::open(p).map_err(|e| e.to_string())?.take(blob.size + 1).read_to_end(&mut bytes),
            Place::Zip(i) => {
                let zip = self.zip.as_mut().ok_or("The ZIP is closed.")?;
                zip.by_index(*i).map_err(|e| e.to_string())?.take(blob.size + 1).read_to_end(&mut bytes)
            }
        }
        .map_err(|e| e.to_string())?;
        if bytes.len() as u64 != blob.size {
            return Err("A save changed while Leila read it. Try again.".into());
        }
        Ok(bytes)
    }
}

fn user_of(set: &str) -> String {
    set.rsplit('/').next().filter(|u| share::uuid(u)).unwrap_or_default().to_string()
}

pub(crate) fn own(saves: &Path) -> (String, BTreeMap<String, u64>) {
    let found = if saves.is_dir() { list_dir(saves).map(newest).unwrap_or_default() } else { Vec::new() };
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for f in &found {
        if f.set.split_once('/').is_some_and(|(x, u)| x == XUID && share::uuid(u)) {
            *counts.entry(f.set.as_str()).or_default() += 1;
        }
    }
    let set = counts.iter().max_by_key(|(_, n)| **n).map(|(s, _)| s.to_string());
    let mine = found.iter().filter(|f| Some(&f.set) == set.as_ref()).map(|f| (f.container.to_ascii_lowercase(), f.date)).collect();
    (set.map_or_else(|| SCID.to_string(), |s| user_of(&s)), mine)
}

pub(crate) fn friendly(container: &str) -> String {
    let name = container.split('~').next().unwrap_or(container);
    match name.strip_prefix("SARC").and_then(|n| n.parse::<u32>().ok()) {
        Some(15) => "Autosave".into(),
        Some(n) => format!("Slot {}", n + 1),
        None if name == "Player" => "Profile".into(),
        None if name.starts_with("Settings") => "Settings".into(),
        None => name.into(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Slot {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) date: u64,
    pub(crate) mine: Option<u64>,
    pick: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Set {
    pub(crate) id: String,
    user: String,
    newest: u64,
    pub(crate) slots: Vec<Slot>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub(crate) sets: Vec<Set>,
    pub(crate) chosen: usize,
}

pub fn preview(data: &Path, from: &Path) -> Result<Preview, String> {
    let source = Source::open(from)?;
    let (_, mine) = own(&share::saves_dir(data));
    let mut sets: Vec<Set> = Vec::new();
    for f in &source.found {
        let mine = mine.get(&f.container.to_ascii_lowercase()).copied();
        let pick = mine.is_none_or(|m| f.date > m + SAME);
        let slot = Slot { id: f.container.clone(), name: friendly(&f.container), date: f.date, mine, pick };
        match sets.iter_mut().find(|s| s.id == f.set) {
            Some(s) => {
                s.newest = s.newest.max(f.date);
                s.slots.push(slot);
            }
            None => sets.push(Set { id: f.set.clone(), user: user_of(&f.set), newest: f.date, slots: vec![slot] }),
        }
    }
    let chosen = (0..sets.len()).max_by_key(|&i| (sets[i].slots.len(), sets[i].newest)).unwrap_or(0);
    Ok(Preview { sets, chosen })
}

pub(crate) fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    copy_tree_with(from, to, &mut |_| {})
}

pub(crate) fn copy_tree_with(from: &Path, to: &Path, copied: &mut dyn FnMut(u64)) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(from).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        let meta = e.metadata().map_err(|e| e.to_string())?;
        if linked(&meta) {
            return Err(format!("Linked save entries cannot be copied: {}", e.path().display()));
        }
        let dest = to.join(e.file_name());
        if meta.is_dir() {
            copy_tree_with(&e.path(), &dest, copied)?;
        } else {
            crate::paths::copy_file(&e.path(), &dest)?;
            copied(meta.len());
        }
    }
    Ok(())
}

const NAME_AT: usize = 296;
const HEAD: usize = 296;
const TITLE_AT: usize = 36;
const TOP: usize = 0x170;
const TOP_SUM: usize = 0x160;
const TOP_SEED: u32 = 0x4bf6_72ed;
const AUTO_AT: usize = 0x152;
const SLOT_AT: usize = 0x15c;
const BODY_SUM: usize = 8;
const HEAD_SUM: usize = 12;
const HEAD_ORDER: [std::ops::Range<usize>; 6] = [16..24, 36..292, 24..28, 28..32, 32..36, 8..12];
const PARTS: [&str; 2] = ["Save Game Data", "Save Game Header"];
pub(crate) const AUTOSAVE: u32 = 15;

pub(crate) struct Look {
    pub(crate) title: String,
    pub(crate) date: Option<u64>,
    pub(crate) moves: bool,
    pub(crate) broken: bool,
}

pub(crate) fn slot_number(container: &str) -> Option<u32> {
    let digits = container.split('~').next()?.strip_prefix("SARC").filter(|d| d.len() == 4 && d.bytes().all(|b| b.is_ascii_digit()))?;
    digits.parse().ok().filter(|n| *n <= AUTOSAVE)
}

pub(crate) fn slot_container(number: u32) -> String {
    let name = format!("SARC{number:04}");
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{name}~{hash:016x}")
}

fn slot_manifest(name: &str) -> Vec<u8> {
    [name, name, PARTS[0], PARTS[1]].iter().flat_map(|s| (s.len() as u32).to_le_bytes().into_iter().chain(s.bytes())).collect()
}

fn number_at(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0, u32::from_le_bytes)
}

fn sum(seed: u32, bytes: &[u8]) -> u32 {
    let mixed = bytes.iter().fold(seed, |h, b| {
        let h = h.wrapping_add(*b as i8 as u32);
        let h = h.wrapping_add(h << 10);
        h ^ (h >> 6)
    });
    let h = mixed.wrapping_add(mixed << 3);
    let h = h ^ (h >> 11);
    h.wrapping_add(h << 15)
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn seal(body: &mut [u8], head: &mut [u8]) {
    put(body, TOP_SUM, 0);
    let top = sum(TOP_SEED, &body[..TOP]);
    put(body, TOP_SUM, top);
    put(head, BODY_SUM, sum(0, body));
    let own = HEAD_ORDER.into_iter().fold(0, |seed, part| sum(seed, &head[part]));
    put(head, HEAD_SUM, own);
}

fn sealed(blobs: &BTreeMap<String, Vec<u8>>) -> bool {
    let (Some(body), Some(head)) = (blobs.get("0"), blobs.get("1")) else { return false };
    let (mut fresh_body, mut fresh_head) = (body.clone(), head.clone());
    seal(&mut fresh_body, &mut fresh_head);
    fresh_body == *body && fresh_head == *head
}

fn known_layout(container: &str, blobs: &BTreeMap<String, Vec<u8>>) -> bool {
    let Some(number) = slot_number(container).filter(|n| slot_container(*n).eq_ignore_ascii_case(container)) else { return false };
    let name = format!("SARC{number:04}");
    let (Some(manifest), Some(body), Some(head)) = (blobs.get("manifest"), blobs.get("0"), blobs.get("1")) else { return false };
    let mut places = body.windows(name.len()).enumerate().filter(|(_, w)| *w == name.as_bytes()).map(|(at, _)| at);
    blobs.len() == 3
        && *manifest == slot_manifest(&name)
        && head.len() == HEAD
        && number_at(head, 0) == 6
        && body.len() >= TOP
        && body.starts_with(b"ASAV\x02\0\0\0")
        && number_at(head, 4) as usize == body.len()
        && !head.windows(name.len()).any(|w| w == name.as_bytes())
        && places.next() == Some(NAME_AT)
        && places.next().is_none()
}

fn renamed(from: &str, to: &str, blobs: &mut BTreeMap<String, Vec<u8>>) -> Result<(), String> {
    let number = slot_number(to).filter(|n| slot_container(*n) == to && known_layout(from, blobs)).ok_or("This save cannot be put in another slot.")?;
    if !sealed(blobs) {
        return Err("This save is damaged.".into());
    }
    let name = format!("SARC{number:04}");
    blobs.insert("manifest".into(), slot_manifest(&name));
    let (Some(mut body), Some(mut head)) = (blobs.remove("0"), blobs.remove("1")) else { return Err("This save is damaged.".into()) };
    body[NAME_AT..NAME_AT + name.len()].copy_from_slice(name.as_bytes());
    body[AUTO_AT] = u8::from(number == AUTOSAVE);
    put(&mut body, SLOT_AT, number);
    seal(&mut body, &mut head);
    blobs.extend([("0".into(), body), ("1".into(), head)]);
    Ok(())
}

pub(crate) fn looks(from: &Path, set: &str) -> Result<BTreeMap<String, Look>, String> {
    let mut source = Source::open(from)?;
    let mut budget = SAVES_MAX;
    let mut out = BTreeMap::new();
    for f in std::mem::take(&mut source.found).into_iter().filter(|f| f.set == set) {
        let mut blobs = BTreeMap::new();
        for b in &f.blobs {
            blobs.insert(b.name.clone(), source.read(b, &mut budget)?);
        }
        let head = blobs.get("1").filter(|h| h.len() == HEAD && slot_number(&f.container).is_some());
        let title = head.map(|h| {
            let letters: Vec<u16> = h[TITLE_AT..].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|c| *c != 0).collect();
            String::from_utf16_lossy(&letters)
        });
        let date = head.map(|h| u64::from(number_at(h, 16))).filter(|d| (1_700_000_000..4_000_000_000).contains(d));
        let known = known_layout(&f.container, &blobs);
        let moves = known && sealed(&blobs);
        out.insert(f.container, Look { title: title.unwrap_or_default(), date, moves, broken: known && !moves });
    }
    Ok(out)
}

pub fn import(data: &Path, from: &Path, set: &str, picks: &[String], replace_all: bool) -> Result<Outcome, String> {
    let picks: Vec<(String, String)> = picks.iter().map(|p| (p.clone(), p.clone())).collect();
    import_to(data, from, set, &picks, replace_all)
}

pub(crate) fn import_to(data: &Path, from: &Path, set: &str, picks: &[(String, String)], replace_all: bool) -> Result<Outcome, String> {
    let mut source = Source::open(from)?;
    let saves = share::saves_dir(data);
    let (user, _) = own(&saves);
    let found: Vec<Found> = std::mem::take(&mut source.found)
        .into_iter()
        .filter(|f| f.set == set && (replace_all || picks.iter().any(|(p, _)| p == &f.container)))
        .collect();
    if found.is_empty() {
        return Err("Pick at least one save to import.".into());
    }
    if found.iter().flat_map(|f| &f.blobs).map(|b| b.size).sum::<u64>() > SAVES_MAX {
        return Err("The saves exceed the 512 MB limit.".into());
    }
    share::replace_saves(data, |incoming| {
        if !replace_all && saves.is_dir() {
            copy_tree(&saves, incoming)?;
        }
        let mut budget = SAVES_MAX;
        for f in &found {
            let to = picks.iter().find(|(p, _)| p == &f.container).map_or(&f.container, |(_, to)| to);
            let dir = incoming.join(XUID).join(&user).join(to);
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
            }
            let mut moved = BTreeMap::new();
            if *to != f.container {
                for b in &f.blobs {
                    moved.insert(b.name.clone(), source.read(b, &mut budget)?);
                }
                renamed(&f.container, to, &mut moved)?;
            }
            for b in &f.blobs {
                let rel = format!("{XUID}/{user}/{to}/v{}/{}", f.version, b.name);
                if !share::save_path_ok(&rel) {
                    return Err(format!("Not a save path: {rel}"));
                }
                let bytes = match moved.remove(&b.name) {
                    Some(bytes) => bytes,
                    None => source.read(b, &mut budget)?,
                };
                share::write_save(&incoming.join(&rel), &bytes, b.date)?;
            }
        }
        Ok(found.len())
    })
}

fn all_readable(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.into_iter().all(|e| {
            e.and_then(|e| Ok((e.metadata()?, e))).is_ok_and(|(meta, e)| {
                !linked(&meta) && if meta.is_dir() { all_readable(&e.path()) } else { e.file_name() != "manifest" || std::fs::read(e.path()).is_ok() }
            })
        })
    })
}

pub fn import_newer(data: &Path, from: &Path) -> Result<usize, String> {
    if !share::saves_dir(from).is_dir() {
        return Ok(0);
    }
    if newest(list_dir(from)?).is_empty() && all_readable(&share::saves_dir(from)) {
        return Ok(0);
    }
    let preview = preview(data, from)?;
    let Some(set) = preview.sets.get(preview.chosen) else { return Ok(0) };
    let picks: Vec<String> = set.slots.iter().filter(|s| s.pick).map(|s| s.id.clone()).collect();
    if picks.is_empty() {
        return Ok(0);
    }
    import(data, from, &set.id, &picks, false).map(|o| o.count)
}

pub fn export_folder(data: &Path, to: &Path) -> Result<Outcome, String> {
    let saves = share::saves_dir(data);
    if !saves.is_dir() {
        return Err("No saves yet: play the game once first".into());
    }
    let inside = to.canonicalize().map_err(|e| e.to_string())?.starts_with(saves.canonicalize().map_err(|e| e.to_string())?);
    if inside {
        return Err("Choose a location outside the active saves folder.".into());
    }
    let mut source = Source { zip: None, found: newest(list_dir(&saves)?) };
    source.found.retain(|f| f.set.split_once('/').is_some_and(|(x, u)| x == XUID && share::uuid(u)));
    if source.found.is_empty() {
        return Err("No saves yet: play the game once first".into());
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let (y, m, d) = share::civil((secs / 86_400) as i64);
    let rest = secs % 86_400;
    let name = format!("Leila saves {y:04}-{m:02}-{d:02} {:02}{:02}{:02}", rest / 3600, rest / 60 % 60, rest % 60);
    let (part, done) = (to.join(format!("{name}.part")), to.join(&name));
    if done.exists() {
        return Err("A folder with that name is already there. Try again in a second.".into());
    }
    std::fs::create_dir(&part).map_err(|e| e.to_string())?;
    let found = std::mem::take(&mut source.found);
    let written = (|| {
        let mut budget = SAVES_MAX;
        for f in &found {
            for b in &f.blobs {
                let rel = format!("{}/{}/v{}/{}", f.set, f.container, f.version, b.name);
                if !share::save_path_ok(&rel) {
                    return Err(format!("Not a save path: {rel}"));
                }
                let bytes = source.read(b, &mut budget)?;
                share::write_save(&part.join("data").join(TITLE).join("saves").join(&rel), &bytes, b.date)?;
            }
        }
        std::fs::rename(&part, &done).map_err(|e| e.to_string())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_dir_all(&part);
        return Err(e);
    }
    Ok(Outcome { count: found.len(), skipped: 0, backup: None, file: done.to_string_lossy().into_owned() })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    file: String,
    date: u64,
    slots: usize,
}

pub fn backups(data: &Path) -> Vec<Backup> {
    let Ok(dir) = share::title_dir(data).map(|t| t.join("backups")) else { return Vec::new() };
    let Ok(read) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<Backup> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            if !name.starts_with("saves-") || !name.ends_with(".zip") || !meta.is_file() {
                return None;
            }
            let slots = list_zip(&e.path()).map(|(_, raw)| newest(raw).len()).unwrap_or(0);
            Some(Backup { file: e.path().to_string_lossy().into_owned(), date: share::modified(&meta), slots })
        })
        .collect();
    out.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.file.cmp(&a.file)));
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Install {
    name: String,
    path: String,
    slots: usize,
    newest: u64,
}

const APPS: &[&str] = &["larp", "xeis", "chud", "fox", "leila", "ception"];
const SKIP: &[&str] = &[
    "windows", "windows.old", "programdata", "appdata", "system volume information", "recovery", "perflogs", "windowsapps",
    "node_modules", "target", "msocache", "windows kits", "microsoft visual studio", "microsoft sdks",
];
const PER_DIR: usize = 5000;

fn app_name(folder: &str) -> String {
    match folder.to_ascii_lowercase().as_str() {
        "app.zxroxies.xeisport" => "Larp-Xies".into(),
        "larp" => "larp (shared folder)".into(),
        _ => folder.into(),
    }
}

fn origin(title: &Path) -> String {
    title
        .ancestors()
        .skip(1)
        .find(|p| p.file_name().is_none_or(|n| !n.eq_ignore_ascii_case("data")))
        .and_then(|p| p.file_name())
        .map_or_else(|| "Other install".into(), |n| n.to_string_lossy().into_owned())
}

struct Scan {
    deadline: Instant,
    found: Vec<(PathBuf, String)>,
    seen: HashSet<PathBuf>,
}

impl Scan {
    fn new(limit: Duration) -> Scan {
        Scan { deadline: Instant::now() + limit, found: Vec::new(), seen: HashSet::new() }
    }

    fn add(&mut self, saves: PathBuf, name: String) {
        if saves.is_dir() && !self.found.iter().any(|(p, _)| p == &saves) {
            self.found.push((saves, name));
        }
    }

    fn probe(&mut self, dir: &Path, name: &str) {
        for rel in ["", "data", "data/data"] {
            self.add(dir.join(rel).join(TITLE).join("saves"), name.to_string());
        }
    }

    fn configs(&mut self, base: &Path) {
        let paths = regex::Regex::new(r#"[A-Za-z]:(?:\\\\|\\|/)[^"'<>|*?\r\n\t]*"#).expect("valid pattern");
        for app in std::fs::read_dir(base).into_iter().flatten().flatten() {
            let folder = app.file_name().to_string_lossy().into_owned();
            let lower = folder.to_ascii_lowercase();
            let known = APPS.iter().any(|k| lower.contains(k));
            if !(known || app.path().join("launcher-config.json").is_file()) || !app.metadata().is_ok_and(|m| m.is_dir() && !linked(&m)) {
                continue;
            }
            let name = if known { app_name(&folder) } else { "Another launcher".into() };
            self.probe(&app.path(), &name);
            for file in std::fs::read_dir(app.path()).into_iter().flatten().flatten().take(200) {
                if Instant::now() > self.deadline {
                    return;
                }
                let p = file.path();
                let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                let small = file.metadata().is_ok_and(|m| m.is_file() && m.len() <= 256 << 10);
                if !small || !["json", "ini", "txt", "toml", "cfg", "env", "ps1", "kdl"].contains(&ext.as_str()) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&p) else { continue };
                for m in paths.find_iter(&text).take(50) {
                    let path = m.as_str().replace("\\\\", "\\");
                    let path = path.trim_end_matches([' ', ',', ';', '\\', '/']);
                    for dir in Path::new(path).ancestors().take(3) {
                        self.probe(dir, &name);
                    }
                }
            }
        }
    }

    fn crawl(&mut self, roots: Vec<PathBuf>, depth: usize) {
        let mut queue: VecDeque<(PathBuf, usize)> = roots.into_iter().map(|r| (r, 0)).collect();
        while let Some((dir, d)) = queue.pop_front() {
            if Instant::now() > self.deadline {
                return;
            }
            if !self.seen.insert(PathBuf::from(dir.to_string_lossy().to_lowercase())) {
                continue;
            }
            let Ok(read) = std::fs::read_dir(&dir) else { continue };
            for e in read.flatten().take(PER_DIR) {
                let Ok(meta) = e.metadata() else { continue };
                if !meta.is_dir() || linked(&meta) {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case(TITLE) {
                    let title = e.path();
                    self.add(title.join("saves"), origin(&title));
                } else if d + 1 < depth && !name.starts_with(['$', '.']) && !SKIP.contains(&name.to_ascii_lowercase().as_str()) {
                    queue.push_back((e.path(), d + 1));
                }
            }
        }
    }

    fn installs(self, own: Option<PathBuf>) -> Vec<Install> {
        let mut keys = HashSet::new();
        let mut out = Vec::new();
        for (saves, name) in self.found {
            let Ok(key) = saves.canonicalize() else { continue };
            if Some(&key) == own.as_ref() || !keys.insert(key) {
                continue;
            }
            let found = list_dir(&saves).map(newest).unwrap_or_default();
            let slots = found.iter().filter(|f| f.container.starts_with("SARC")).count();
            if found.is_empty() {
                continue;
            }
            let newest = found.iter().map(|f| f.date).max().unwrap_or(0);
            out.push(Install { name, path: saves.to_string_lossy().into_owned(), slots, newest });
        }
        out.sort_by(|a, b| b.newest.cmp(&a.newest));
        out
    }
}

fn fixed_drives() -> Vec<PathBuf> {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|&i| mask & (1u32 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|root| {
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            unsafe { GetDriveTypeW(windows::core::PCWSTR(wide.as_ptr())) == DRIVE_FIXED }
        })
        .map(PathBuf::from)
        .collect()
}

pub fn find(data: &Path) -> Vec<Install> {
    let mut scan = Scan::new(Duration::from_secs(4));
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            scan.configs(Path::new(&base));
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        scan.crawl(["Desktop", "Downloads", "Documents", "Games"].iter().map(|d| home.join(d)).collect(), 5);
    }
    let mut roots = fixed_drives();
    for drive in roots.clone() {
        roots.extend(["Games", "Program Files", "Program Files (x86)"].iter().map(|d| drive.join(d)));
    }
    scan.crawl(roots, 5);
    scan.installs(share::saves_dir(data).canonicalize().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const A: &str = "SARC0001~a000000000000002";
    const B: &str = "SARC0002~a000000000000003";
    const C: &str = "SARC0015~a000000000000004";
    const OTHER: &str = "11111111-2222-3333-4444-555555555555";

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("leila-saves-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest(blobs: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for s in ["name", "display"].into_iter().chain(std::iter::repeat_n("blob", blobs)) {
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        out
    }

    const T: u64 = 1_700_000_000;

    fn version(user_dir: &Path, container: &str, v: u32, body: &[u8], date: u64) {
        let date = T + date;
        let dir = user_dir.join(container).join(format!("v{v}"));
        std::fs::create_dir_all(&dir).unwrap();
        share::write_save(&dir.join("0"), body, date).unwrap();
        share::write_save(&dir.join("manifest"), &manifest(1), date).unwrap();
    }

    fn data_with_saves(name: &str) -> (PathBuf, PathBuf) {
        let data = temp(name);
        let user = data.join("7952987A/saves").join(XUID).join(SCID);
        std::fs::create_dir_all(&user).unwrap();
        (data, user)
    }

    #[test]
    fn check_numbers_match_values_worked_out_elsewhere() {
        assert_eq!((sum(0, b"a"), sum(0, b"The quick brown fox jumps over the lazy dog"), sum(1, &[0x80, 0xff, 7])), (0xca2e_9442, 0x519e_91f5, 0x38b4_2dc8));
        let mut body: Vec<u8> = (0..400u32).map(|i| ((i * 7 + 3) % 256) as u8).collect();
        let mut head: Vec<u8> = (0..296u32).map(|i| ((i * 5 + 1) % 256) as u8).collect();
        seal(&mut body, &mut head);
        assert_eq!((number_at(&body, TOP_SUM), number_at(&head, BODY_SUM), number_at(&head, HEAD_SUM)), (0x9533_bc00, 0xa59c_dc67, 0xea52_3641));
        let once = (body.clone(), head.clone());
        seal(&mut body, &mut head);
        assert_eq!((body, head), once);
    }

    #[test]
    fn a_foreign_save_is_not_renamed() {
        let mut blobs = BTreeMap::from([("0".to_string(), b"theirs".to_vec()), ("manifest".to_string(), manifest(1))]);
        let before = blobs.clone();
        assert_eq!(renamed(&slot_container(1), &slot_container(4), &mut blobs), Err("This save cannot be put in another slot.".into()));
        assert_eq!(blobs, before);
    }

    #[test]
    fn saves_are_found_at_any_depth_in_folders_and_zips() {
        let root = temp("depth");
        let user = root.join("Games/My Larp/data/7952987A/saves").join(XUID).join(OTHER);
        version(&user, A, 3, b"a", 0);
        std::fs::write(root.join("Games/readme.txt"), b"not a save").unwrap();
        let source = Source::open(&root).unwrap();
        assert_eq!(source.found.len(), 1);
        assert_eq!(source.found[0].set, format!("Games/My Larp/data/7952987A/saves/{XUID}/{OTHER}"));
        assert_eq!(user_of(&source.found[0].set), OTHER);

        let zip = root.join("forks.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let o = zip::write::SimpleFileOptions::default().last_modified_time(share::zip_time(1_700_000_000));
        z.start_file("README.md", o).unwrap();
        z.start_file(format!("backup/saves/{XUID}/{OTHER}/{A}/v7/0"), o).unwrap();
        z.write_all(b"zip").unwrap();
        z.start_file(format!("backup/saves/{XUID}/{OTHER}/{A}/v7/manifest"), o).unwrap();
        z.write_all(&manifest(1)).unwrap();
        z.finish().unwrap();
        let mut source = Source::open(&zip).unwrap();
        assert_eq!(source.found.len(), 1);
        assert_eq!(source.found[0].date, 1_700_000_000);
        let blob = source.found[0].blobs.iter().position(|b| b.name == "0").unwrap();
        let blob = source.found[0].blobs.remove(blob);
        let mut budget = SAVES_MAX;
        assert_eq!(source.read(&blob, &mut budget).unwrap(), b"zip");

        assert!(Source::open(&root.join("Games/readme.txt")).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn real_links_are_still_refused() {
        let root = temp("links");
        let (inside, outside) = (root.join("inside"), root.join("outside"));
        std::fs::create_dir_all(&inside).unwrap();
        version(&outside.join(XUID).join(SCID), A, 1, b"x", 10);
        assert!(!linked(&std::fs::symlink_metadata(&outside).unwrap()));
        let link = inside.join("link");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&outside).output().is_ok_and(|o| o.status.success());
        if made {
            assert!(linked(&std::fs::symlink_metadata(&link).unwrap()));
            assert!(list_dir(&inside).unwrap().is_empty());
            assert!(copy_tree(&inside, &root.join("copy")).is_err());
            std::fs::remove_dir(&link).unwrap();
        }
        assert_eq!(list_dir(&outside).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn only_the_newest_complete_version_counts() {
        let root = temp("versions");
        let user = root.join(XUID).join(SCID);
        version(&user, A, 2, b"two", 10);
        version(&user, A, 3, b"three", 20);
        std::fs::create_dir_all(user.join(A).join("v4")).unwrap();
        std::fs::write(user.join(A).join("v4/0"), b"no manifest").unwrap();
        std::fs::create_dir_all(user.join(A).join("v5")).unwrap();
        std::fs::write(user.join(A).join("v5/manifest"), manifest(2)).unwrap();
        std::fs::write(user.join(A).join("v5/0"), b"blob 1 is missing").unwrap();
        std::fs::create_dir_all(user.join(A).join("v06")).unwrap();
        let found = Source::open(&root).unwrap().found;
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].version, 3);
        assert_eq!(found[0].blobs.len(), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn imports_go_under_leilas_user_id_and_merge_by_date() {
        let (data, mine) = data_with_saves("merge");
        version(&mine, A, 9, b"my old a", 100);
        version(&mine, B, 4, b"my new b", 300);
        let from = temp("merge-src");
        let theirs = from.join("data/7952987A/saves").join(XUID).join(OTHER);
        version(&theirs, A, 2, b"their a", 200);
        version(&theirs, B, 2, b"their b", 200);
        version(&theirs, C, 1, b"their c", 200);

        let p = preview(&data, &from).unwrap();
        let set = &p.sets[p.chosen];
        let pick = |id: &str| set.slots.iter().find(|s| s.id == id).unwrap();
        assert_eq!((pick(A).pick, pick(A).mine), (true, Some(T + 100)));
        assert_eq!((pick(B).pick, pick(B).mine), (false, Some(T + 300)));
        assert_eq!((pick(C).pick, pick(C).mine, pick(C).name.as_str()), (true, None, "Autosave"));
        assert_eq!(pick(A).name, "Slot 2");

        let picks: Vec<String> = set.slots.iter().filter(|s| s.pick).map(|s| s.id.clone()).collect();
        let out = import(&data, &from, &set.id, &picks, false).unwrap();
        assert_eq!(out.count, 2);
        assert!(out.backup.is_some());
        assert_eq!(std::fs::read(mine.join(A).join("v2/0")).unwrap(), b"their a");
        assert!(!mine.join(A).join("v9").exists(), "older versions would hide the import");
        assert_eq!(std::fs::read(mine.join(B).join("v4/0")).unwrap(), b"my new b");
        assert_eq!(std::fs::read(mine.join(C).join("v1/0")).unwrap(), b"their c");
        assert!(!data.join("7952987A/saves").join(XUID).join(OTHER).exists());
        let again = preview(&data, &from).unwrap();
        assert!(again.sets[again.chosen].slots.iter().all(|s| !s.pick));

        let out = import(&data, &from, &set.id, &[], true).unwrap();
        assert_eq!(out.count, 3);
        assert_eq!(std::fs::read(mine.join(B).join("v2/0")).unwrap(), b"their b");
        assert!(import(&data, &from, &set.id, &[], false).is_err());
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(from);
    }

    #[test]
    fn first_run_import_copies_only_what_is_missing_or_newer() {
        let (data, mine) = data_with_saves("first-run");
        version(&mine, B, 4, b"my new b", 300);
        let (official, theirs) = data_with_saves("first-run-official");
        assert_eq!(import_newer(&data, &temp("first-run-empty")).unwrap(), 0, "no saves there, nothing to do");
        std::fs::create_dir_all(theirs.join(A).join("v1")).unwrap();
        std::fs::write(theirs.join(A).join("v1/0"), b"half").unwrap();
        assert_eq!(import_newer(&data, &official).unwrap(), 0, "a save that was never finished is not an error");
        assert!(all_readable(&theirs) && !all_readable(&theirs.join("gone")));
        version(&theirs, A, 2, b"their a", 200);
        version(&theirs, B, 2, b"their b", 200);
        assert_eq!(import_newer(&data, &official).unwrap(), 1);
        assert_eq!(std::fs::read(mine.join(A).join("v2/0")).unwrap(), b"their a");
        assert_eq!(std::fs::read(mine.join(B).join("v4/0")).unwrap(), b"my new b");
        assert_eq!(std::fs::read(theirs.join(A).join("v2/0")).unwrap(), b"their a", "the official saves stay as they were");
        assert_eq!(import_newer(&data, &official).unwrap(), 0);
        for d in [data, official, temp("first-run-empty")] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn saves_in_a_new_folder_change_only_when_asked() {
        use crate::folders::{bring_saves, Bring, InstallCheck};
        let (old, mine) = data_with_saves("bring-old");
        version(&mine, C, 3, b"new autosave", 300);
        version(&mine, A, 1, b"old slot", 100);
        let root = temp("bring-new");
        let theirs = root.join("data/7952987A/saves").join(XUID).join(SCID);
        version(&theirs, C, 2, b"real autosave", 200);
        version(&theirs, A, 2, b"real slot", 200);
        let check = |has_saves, official| InstallCheck { dir: root.clone(), official, has_data: true, cloud: false, has_saves };
        let untouched = || {
            assert_eq!(std::fs::read(theirs.join(C).join("v2/0")).unwrap(), b"real autosave");
            assert_eq!(std::fs::read(theirs.join(A).join("v2/0")).unwrap(), b"real slot");
            assert!(!theirs.join(C).join("v3").exists());
        };
        bring_saves(Bring::Use, &check(true, false), &old).unwrap();
        untouched();
        assert!(bring_saves(Bring::Copy, &check(true, false), &old).is_err());
        assert!(bring_saves(Bring::Add, &check(true, true), &old).is_err(), "the official install is never written to");
        untouched();
        let backups = || super::backups(&root.join("data")).len();
        assert_eq!(backups(), 0);
        bring_saves(Bring::Add, &check(true, false), &old).unwrap();
        assert_eq!(std::fs::read(theirs.join(C).join("v3/0")).unwrap(), b"new autosave");
        assert_eq!(std::fs::read(theirs.join(A).join("v2/0")).unwrap(), b"real slot", "newer saves already there stay");
        assert_eq!(backups(), 1);
        assert_eq!(std::fs::read(mine.join(C).join("v3/0")).unwrap(), b"new autosave");
        for d in [old, root] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn several_user_ids_default_to_the_fullest() {
        let (data, _) = data_with_saves("users");
        let from = temp("users-src");
        version(&from.join(XUID).join(OTHER), A, 1, b"x", 50);
        version(&from.join(XUID).join(SCID), A, 1, b"y", 10);
        version(&from.join(XUID).join(SCID), B, 1, b"y", 10);
        let p = preview(&data, &from).unwrap();
        assert_eq!(p.sets.len(), 2);
        assert_eq!(p.sets[p.chosen].user, SCID);
        let empty = temp("users-empty");
        import(&empty, &from, &format!("{XUID}/{OTHER}"), &[A.into()], false).unwrap();
        assert!(empty.join("7952987A/saves").join(XUID).join(SCID).join(A).join("v1/manifest").is_file());
        for d in [data, from, empty] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn unsafe_zips_are_refused_and_leave_saves_alone() {
        let (data, mine) = data_with_saves("slip");
        version(&mine, A, 1, b"mine", 100);
        let zip = data.join("evil.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file(format!("{XUID}/{OTHER}/{A}/v2/manifest"), o).unwrap();
        z.write_all(&manifest(1)).unwrap();
        z.start_file(format!("{XUID}/{OTHER}/{A}/v2/0"), o).unwrap();
        z.start_file(format!("../../{XUID}/{OTHER}/{B}/v2/0"), o).unwrap();
        z.write_all(b"escape").unwrap();
        z.finish().unwrap();
        assert!(preview(&data, &zip).is_err());
        assert!(import(&data, &zip, &format!("{XUID}/{OTHER}"), &[A.into()], true).is_err());
        assert_eq!(std::fs::read(mine.join(A).join("v1/0")).unwrap(), b"mine");
        assert!(!save_file(&["..".into(), "v1".into(), "0".into()]));
        assert!(!save_file(&[A.into(), "v1".into(), "0.exe".into()]));
        assert!(!save_file(&[A.into(), "v01".into(), "0".into()]));
        assert!(!share::save_path_ok(&format!("{XUID}/../{A}/v1/0")));
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn backups_are_listed_and_restore_the_old_saves() {
        let (data, mine) = data_with_saves("restore");
        version(&mine, A, 1, b"before", 100);
        version(&mine, B, 1, b"before", 100);
        assert!(share::auto_backup(&data).unwrap().is_some());
        assert!(share::auto_backup(&data).unwrap().is_none(), "unchanged saves are not backed up again");
        share::write_save(&mine.join(A).join("v1/0"), b"after!", T + 200).unwrap();
        assert!(share::auto_backup(&data).unwrap().is_some());
        let list = backups(&data);
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|b| b.slots == 2));
        let first = list.iter().min_by(|a, b| a.file.cmp(&b.file)).unwrap();
        let out = share::import_saves(&data, Path::new(&first.file)).unwrap();
        assert!(out.backup.is_some());
        assert_eq!(std::fs::read(mine.join(A).join("v1/0")).unwrap(), b"before");
        assert_eq!(backups(&data).len(), 3);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn folder_export_uses_the_plain_layout() {
        let (data, mine) = data_with_saves("export");
        version(&mine, A, 5, b"slot", 100);
        let to = temp("export-to");
        let out = export_folder(&data, &to).unwrap();
        assert_eq!(out.count, 1);
        let saved = Path::new(&out.file).join("data/7952987A/saves").join(XUID).join(SCID).join(A).join("v5/0");
        assert_eq!(std::fs::read(saved).unwrap(), b"slot");
        assert_eq!(Source::open(Path::new(&out.file)).unwrap().found[0].date, T + 100);
        assert!(export_folder(&data, &mine).is_err());
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(to);
    }

    #[test]
    fn the_install_search_is_bounded() {
        let root = temp("scan");
        let user = |p: &str| root.join(p).join("7952987A/saves").join(XUID).join(SCID);
        version(&user("Larp/data"), A, 1, b"x", 100);
        version(&user("a/b/c/d/e/f/Deep/data"), A, 1, b"x", 100);
        version(&user("Windows/Larp/data"), A, 1, b"x", 100);
        version(&user("Leila/data/data"), A, 1, b"x", 100);
        let appdata = root.join("appdata");
        let other = root.join("elsewhere/other-data");
        version(&other.join("7952987A/saves").join(XUID).join(SCID), A, 1, b"x", 300);
        std::fs::create_dir_all(appdata.join("app.other.launcher")).unwrap();
        let config = format!(r#"{{"paths": {{"dataDir": "{}"}}}}"#, other.display().to_string().replace('\\', "\\\\"));
        std::fs::write(appdata.join("app.other.launcher/launcher-config.json"), config).unwrap();

        let mut scan = Scan::new(Duration::from_secs(10));
        scan.configs(&appdata);
        scan.crawl(vec![root.clone()], 5);
        let own = user("Leila/data/data").parent().unwrap().parent().unwrap().canonicalize().ok();
        let found = scan.installs(own);
        let names: Vec<&str> = found.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Another launcher", "Larp"]);
        assert_eq!(found[1].slots, 1);

        let mut late = Scan::new(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(5));
        late.crawl(vec![root.clone()], 5);
        assert!(late.found.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn zip_times_round_trip() {
        for t in [315_532_800u64, 1_700_000_000, 1_796_000_001] {
            assert_eq!(share::unix(share::zip_time(t)), t / 2 * 2);
        }
    }
}
