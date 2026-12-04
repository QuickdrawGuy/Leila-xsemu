use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const TRACKID: u32 = 0xA6D9_3246;
const PAGE: u64 = 0x800;
const SHORTEST: u64 = 20 * 48_000;
const SHORTEST_SOUND: u64 = 10 * 48_000;
const LIST: &str = "v2";

pub(super) fn joaat(s: &str) -> u32 {
    let mut h: u32 = 0;
    for c in s.bytes().map(|c| c.to_ascii_lowercase()) {
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Song {
    pub awc: u64,
    pub data: u64,
    pub data_len: u64,
    pub block: u64,
    pub blocks: u32,
    pub channels: u32,
    pub channel: u32,
    pub opus: u32,
    pub start: u64,
    pub end: u64,
    pub track: Option<u32>,
    pub group: u32,
}

impl Song {
    pub fn key(&self) -> String {
        format!("{:x}.{}.{}", self.awc, self.channel, self.start)
    }
    pub fn seconds(&self) -> u64 {
        (self.end - self.start) / 48_000
    }
    pub fn paged(&self) -> bool {
        self.block == 0
    }
    fn line(&self) -> String {
        let t = self.track.map_or("-".to_owned(), |t| t.to_string());
        format!(
            "{} {} {} {} {} {} {} {} {} {} {} {}",
            self.awc, self.data, self.data_len, self.block, self.blocks, self.channels, self.channel, self.opus, self.start, self.end, t, self.group
        )
    }
    fn from_line(line: &str) -> Option<Song> {
        let v: Vec<&str> = line.split(' ').collect();
        if v.len() != 12 {
            return None;
        }
        let n = |i: usize| v[i].parse::<u64>().ok();
        Some(Song {
            awc: n(0)?,
            data: n(1)?,
            data_len: n(2)?,
            block: n(3)?,
            blocks: n(4)? as u32,
            channels: n(5)? as u32,
            channel: n(6)? as u32,
            opus: n(7)? as u32,
            start: n(8)?,
            end: n(9)?,
            track: v[10].parse().ok(),
            group: n(11)? as u32,
        })
    }
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Chunk {
    pub kind: u8,
    pub size: u32,
    pub at: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Streamed,
    Paged,
}

pub(super) fn header_len(first: &[u8]) -> Option<(Kind, usize)> {
    if first.get(..4)? != b"ADAT" || u16_at(first, 4)? != 1 {
        return None;
    }
    let flags = u16_at(first, 6)?;
    if flags & 0x01 == 0 || flags & 0x40 != 0 {
        return None;
    }
    let len = u32_at(first, 12)? as usize;
    let kind = if flags & 0x04 != 0 { Kind::Streamed } else { Kind::Paged };
    (16..0x10_0000).contains(&len).then_some((kind, len))
}

pub(super) fn parse_header(h: &[u8]) -> Option<Vec<Vec<Chunk>>> {
    let flags = u16_at(h, 6)?;
    let n = u32_at(h, 8)? as usize;
    let end = u32_at(h, 12)? as usize;
    if n == 0 || n > 0x4000 || h.len() < end {
        return None;
    }
    let mut p = 16 + 2 * n + 4 * n;
    if flags & 0x20 != 0 {
        p += 4 * (n + 1);
    }
    if p > end || !(end - p).is_multiple_of(8) {
        return None;
    }
    let count = (end - p) / 8;
    let chunks: Vec<Chunk> = (0..count)
        .map(|i| {
            let v = u64_at(h, p + 8 * i).unwrap_or(0);
            Chunk { kind: (v >> 56) as u8, size: ((v >> 28) & 0x0FFF_FFFF) as u32, at: (v & 0x0FFF_FFFF) as u32 }
        })
        .collect();
    let first: Vec<usize> = (0..n).map(|k| usize::from(u16_at(h, 16 + 2 * k).unwrap_or(0))).collect();
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        let (a, b) = (first[k], first.get(k + 1).copied().unwrap_or(count));
        if a > b || b > count {
            return None;
        }
        out.push(chunks[a..b].to_vec());
    }
    Some(out)
}

fn chunk(streams: &[Vec<Chunk>], kind: u8) -> Option<Chunk> {
    streams.iter().flatten().find(|c| c.kind == kind).copied()
}

pub(super) fn parse_format(c: &[u8]) -> Option<(u32, u64, Vec<(u32, u16)>)> {
    let (blocks, block, n) = (u32_at(c, 0)?, u32_at(c, 4)?, u32_at(c, 8)? as usize);
    if n == 0 || n > 16 || block < PAGE as u32 {
        return None;
    }
    let chans = (0..n).map(|k| Some((u32_at(c, 12 + 16 * k + 4)?, u16_at(c, 12 + 16 * k + 10)?))).collect::<Option<Vec<_>>>()?;
    Some((blocks, u64::from(block), chans))
}

pub(super) fn parse_sound_format(c: &[u8]) -> Option<u32> {
    let (samples, rate) = (u32_at(c, 0)?, u16_at(c, 8)?);
    (rate == 48_000 && c.get(0x1C).is_none_or(|&codec| codec == 0x0B)).then_some(samples)
}

pub(super) fn parse_markers(c: &[u8]) -> Vec<(u32, u64)> {
    c.chunks_exact(16)
        .filter(|m| u32_at(m, 0) == Some(TRACKID))
        .map(|m| (f32::from_le_bytes(m[4..8].try_into().unwrap()) as u32, u64::from(u32_at(m, 8).unwrap())))
        .collect()
}

pub(super) fn parse_block(b: &[u8], channels: usize) -> Option<(Vec<(u32, u32)>, u64)> {
    let per = (0..channels).map(|c| Some((u32_at(b, 0x18 * c + 4)?, u32_at(b, 0x18 * c + 12)?))).collect::<Option<Vec<_>>>()?;
    let pages: u64 = per.iter().map(|&(p, _)| u64::from(p)).sum();
    let len = 0x18 * channels as u64 + 4 * pages;
    Some((per, len.div_ceil(PAGE) * PAGE))
}

pub(super) fn packets(page: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let len = usize::from(u16_at(page, at)?);
        let packet = page.get(at + 2..at + 2 + len).filter(|_| len > 0)?;
        at += 2 + len;
        Some(packet)
    })
}

pub(super) fn songs_of(awc: u64, data: Chunk, format: (u32, u64, Vec<(u32, u16)>), opus: &[u32], marks: &[(u32, u64)], group: u32) -> Vec<Song> {
    let (blocks, block, chans) = format;
    let mut marks = marks.to_vec();
    marks.sort_by_key(|m| m.1);
    marks.dedup_by_key(|m| m.1);
    let mut out = Vec::new();
    for (c, &(samples, rate)) in chans.iter().enumerate() {
        let o = opus.get(c).copied().unwrap_or(1).max(1);
        if rate != 48_000 {
            continue;
        }
        let total = u64::from(samples) / u64::from(o);
        let mut cuts: Vec<(Option<u32>, u64)> = marks.iter().filter(|m| m.1 < total).map(|&(t, f)| (Some(t), f)).collect();
        if cuts.first().is_none_or(|f| f.1 > 0) {
            cuts.insert(0, (None, 0));
        }
        for (i, &(track, start)) in cuts.iter().enumerate() {
            let end = cuts.get(i + 1).map_or(total, |n| n.1);
            if end - start >= SHORTEST {
                out.push(Song {
                    awc,
                    data: awc + u64::from(data.at),
                    data_len: u64::from(data.size),
                    block,
                    blocks,
                    channels: chans.len() as u32,
                    channel: c as u32,
                    opus: o,
                    start,
                    end,
                    track,
                    group,
                });
            }
        }
    }
    out
}

fn read_at(f: &mut File, at: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut b = vec![0; len];
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

fn opus_channels(f: &mut File, page: u64) -> Option<u32> {
    let toc = read_at(f, page + 2, 1).ok()?[0];
    Some(if toc & 0x04 != 0 { 2 } else { 1 })
}

fn read_songs(f: &mut File, awc: u64, group: u32) -> Option<Vec<Song>> {
    let first = read_at(f, awc, 16).ok()?;
    let (kind, len) = header_len(&first)?;
    let streams = parse_header(&read_at(f, awc, len).ok()?)?;
    match kind {
        Kind::Streamed => {
            let (format, data) = (chunk(&streams, 0x48)?, chunk(&streams, 0x55)?);
            let format = parse_format(&read_at(f, awc + u64::from(format.at), format.size as usize).ok()?)?;
            let mut marks = Vec::new();
            for c in streams.iter().flatten().filter(|c| c.kind == 0xBD) {
                marks.extend(parse_markers(&read_at(f, awc + u64::from(c.at), c.size as usize).ok()?));
            }
            let start = awc + u64::from(data.at);
            let head = read_at(f, start, 0x18 * format.2.len()).ok()?;
            let (per, pages_at) = parse_block(&head, format.2.len())?;
            let mut opus = Vec::new();
            let mut page = 0;
            for &(pages, _) in &per {
                opus.push(opus_channels(f, start + pages_at + page * PAGE)?);
                page += u64::from(pages);
            }
            Some(songs_of(awc, data, format, &opus, &marks, group))
        }
        Kind::Paged => {
            let mut out = Vec::new();
            for (k, s) in streams.iter().enumerate() {
                let (Some(format), Some(data)) = (s.iter().find(|c| c.kind == 0x76), s.iter().find(|c| c.kind == 0x55)) else { continue };
                let Some(samples) = read_at(f, awc + u64::from(format.at), format.size as usize).ok().and_then(|c| parse_sound_format(&c)) else { continue };
                if u64::from(samples) < SHORTEST_SOUND || data.size < 3 {
                    continue;
                }
                let at = awc + u64::from(data.at);
                let Some(opus) = opus_channels(f, at) else { continue };
                let end = u64::from(samples) / u64::from(opus);
                if end >= SHORTEST_SOUND {
                    out.push(Song { awc, data: at, data_len: u64::from(data.size), block: 0, blocks: 0, channels: 1, channel: k as u32, opus, start: 0, end, track: None, group });
                }
            }
            Some(out)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GroupKind {
    Radio,
    Music,
    Sounds,
}

#[derive(Clone, Debug)]
pub(super) struct Group {
    pub kind: GroupKind,
    pub number: usize,
    pub songs: Vec<Song>,
}

impl Group {
    pub fn title(&self) -> String {
        match self.kind {
            GroupKind::Radio => format!("Radio station {}", self.number),
            GroupKind::Music => format!("Music, not sorted {}", self.number),
            GroupKind::Sounds => format!("Sounds, not sorted {}", self.number),
        }
    }
    pub fn file(&self) -> String {
        match self.kind {
            GroupKind::Radio => format!("radio-{:02}.txt", self.number),
            GroupKind::Music => format!("music-{:02}.txt", self.number),
            GroupKind::Sounds => format!("sounds-{:02}.txt", self.number),
        }
    }
}

pub(super) fn groups(songs: &[Song]) -> Vec<Group> {
    let mut by: std::collections::BTreeMap<(u32, bool), Vec<Song>> = Default::default();
    for s in songs {
        by.entry((s.group, s.paged())).or_default().push(s.clone());
    }
    let mut out: Vec<Group> = by
        .into_values()
        .map(|songs| {
            let kind = if songs[0].paged() {
                GroupKind::Sounds
            } else if songs.iter().any(|s| s.track.is_some()) {
                GroupKind::Radio
            } else {
                GroupKind::Music
            };
            Group { kind, number: 0, songs }
        })
        .collect();
    out.sort_by_key(|g| g.kind as u8);
    let mut counts = [0usize; 3];
    for g in &mut out {
        counts[g.kind as usize] += 1;
        g.number = counts[g.kind as usize];
    }
    out
}

#[derive(Clone, Debug)]
pub(super) enum Catalog {
    Idle,
    Looking(u64, u64),
    Ready(Arc<Vec<Group>>),
    Failed(String),
}

struct Shared {
    catalog: Catalog,
    names: HashMap<String, HashMap<String, String>>,
    titles: HashMap<u32, (String, String)>,
}

fn shared() -> &'static Mutex<Shared> {
    static S: OnceLock<Mutex<Shared>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Shared { catalog: Catalog::Idle, names: HashMap::new(), titles: HashMap::new() }))
}
fn lock() -> std::sync::MutexGuard<'static, Shared> {
    shared().lock().unwrap_or_else(|e| e.into_inner())
}

static GAME_DIR: OnceLock<PathBuf> = OnceLock::new();
static IMAGE: AtomicUsize = AtomicUsize::new(0);
static LOOKED: AtomicU64 = AtomicU64::new(0);

pub fn set_game_dir(dir: &Path, image: usize) {
    let _ = GAME_DIR.set(dir.to_owned());
    IMAGE.store(image, Ordering::Relaxed);
}

fn store() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("leila-music-test-{}", std::process::id()));
    }
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("victory").join("leila-music")
}

pub(super) fn catalog() -> Catalog {
    let mut s = lock();
    if let Catalog::Idle = s.catalog {
        s.catalog = Catalog::Looking(0, 1);
        drop(s);
        let _ = std::thread::Builder::new().name("leila music catalog".into()).spawn(|| {
            let result = find_songs();
            let (names, titles) = (load_names(), load_titles());
            let mut s = lock();
            s.names = names;
            s.titles = titles;
            s.catalog = match result {
                Ok(songs) => Catalog::Ready(Arc::new(groups(&songs))),
                Err(why) => Catalog::Failed(why),
            };
        });
        return Catalog::Looking(0, 1);
    }
    if let Catalog::Looking(_, all) = s.catalog {
        s.catalog = Catalog::Looking(LOOKED.load(Ordering::Relaxed), all);
    }
    s.catalog.clone()
}

#[cfg(test)]
pub(super) fn set_songs_for_test(songs: Vec<Song>) {
    lock().catalog = Catalog::Ready(Arc::new(groups(&songs)));
}

fn find_songs() -> Result<Vec<Song>, String> {
    let dir = GAME_DIR.get().ok_or("the game's folder is not known")?;
    let path = dir.join("audio.rpf");
    let meta = std::fs::metadata(&path).map_err(|e| format!("audio.rpf: {e}"))?;
    let stamp = format!("{LIST} {} {}", meta.len(), meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()));
    let kept = store().join("songs.txt");
    if let Ok(text) = std::fs::read_to_string(&kept) {
        let mut lines = text.lines();
        if lines.next() == Some(stamp.as_str()) {
            let songs: Vec<Song> = lines.filter_map(Song::from_line).collect();
            if !songs.is_empty() {
                return Ok(songs);
            }
        }
    }
    lock().catalog = Catalog::Looking(0, meta.len());
    let songs = scan(&path).map_err(|e| format!("reading audio.rpf: {e}"))?;
    let _ = std::fs::create_dir_all(store());
    let mut text = stamp + "\n";
    for s in &songs {
        text += &s.line();
        text.push('\n');
    }
    let _ = std::fs::write(&kept, text);
    Ok(songs)
}

pub(super) fn scan(path: &Path) -> std::io::Result<Vec<Song>> {
    let mut f = File::open(path)?;
    let mut headers = File::open(path)?;
    let mut buf = vec![0u8; 16 << 20];
    let mut at = 0u64;
    let mut found = Vec::new();
    let mut group = 0u32;
    loop {
        let mut got = 0;
        while got < buf.len() {
            let n = f.read(&mut buf[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 0 {
            break;
        }
        for o in (0..got.saturating_sub(15)).step_by(PAGE as usize) {
            let w = &buf[o..o + 16];
            if &w[..4] == b"9FPR" && at + o as u64 > 0 {
                group += 1;
            } else if header_len(w).is_some() {
                found.push((at + o as u64, group));
            }
        }
        at += got as u64;
        LOOKED.store(at, Ordering::Relaxed);
        if got < buf.len() {
            break;
        }
    }
    let mut songs = Vec::new();
    for (awc, group) in found {
        songs.extend(read_songs(&mut headers, awc, group).unwrap_or_default());
    }
    Ok(songs)
}

fn load_names() -> HashMap<String, HashMap<String, String>> {
    let mut out: HashMap<String, HashMap<String, String>> = HashMap::new();
    for entry in std::fs::read_dir(store().join("names")).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let map = out.entry(file).or_default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('\t')) {
            map.insert(k.to_owned(), v.to_owned());
        }
    }
    if let Ok(text) = std::fs::read_to_string(store().join("names.txt")) {
        let map = out.entry(String::new()).or_default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('\t')) {
            map.insert(k.to_owned(), v.to_owned());
        }
    }
    out
}

fn load_titles() -> HashMap<u32, (String, String)> {
    std::fs::read_to_string(store().join("titles.txt"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut v = l.split('\t');
            Some((v.next()?.parse().ok()?, (v.next()?.to_owned(), v.next().unwrap_or_default().to_owned())))
        })
        .collect()
}

pub(super) fn titles_known() -> usize {
    lock().titles.len()
}

pub(super) fn title(song: &Song) -> Option<String> {
    let s = lock();
    let (t, a) = s.titles.get(&song.track?)?;
    Some(if a.is_empty() { t.clone() } else { format!("{t} - {a}") })
}

pub(super) fn name(group: &Group, song: &Song, index: usize) -> String {
    {
        let s = lock();
        let key = song.key();
        if let Some(n) = s.names.get(&group.file()).and_then(|m| m.get(&key)).or_else(|| s.names.get("").and_then(|m| m.get(&key))) {
            return n.clone();
        }
    }
    title(song).unwrap_or_else(|| default_name(song, index))
}

pub(super) fn default_name(song: &Song, index: usize) -> String {
    match song.track {
        Some(t) => format!("Track {t}"),
        None if song.paged() => format!("Sound {}", index + 1),
        None => format!("Part {}", index + 1),
    }
}

pub(super) fn set_name(group: &Group, song: &Song, name: &str) {
    let mut s = lock();
    let name = name.trim();
    let key = song.key();
    if let Some(old) = s.names.get_mut("") {
        old.remove(&key);
    }
    let map = s.names.entry(group.file()).or_default();
    if name.is_empty() {
        map.remove(&key);
    } else {
        map.insert(key, name.replace(['\t', '\n', '\r'], " "));
    }
    let mut keys: Vec<_> = map.iter().collect();
    keys.sort();
    let text: String = keys.into_iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
    let dir = store().join("names");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(group.file()), text);
}

static TITLES_ASKED: AtomicBool = AtomicBool::new(false);

pub(super) fn want_titles(groups: &[Group]) {
    let numbers: Vec<u32> = groups.iter().flat_map(|g| g.songs.iter().filter_map(|s| s.track)).collect();
    {
        let s = lock();
        let known = numbers.iter().filter(|n| s.titles.contains_key(n)).count();
        if numbers.is_empty() || known * 10 >= numbers.len() * 9 {
            return;
        }
    }
    let image = IMAGE.load(Ordering::Relaxed);
    if image == 0 || TITLES_ASKED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("leila music titles".into()).spawn(move || {
        let found = find_titles(image, &numbers);
        if found.is_empty() {
            TITLES_ASKED.store(false, Ordering::Relaxed);
            return;
        }
        let mut s = lock();
        s.titles.extend(found);
        let mut all: Vec<_> = s.titles.iter().collect();
        all.sort();
        let text: String = all.into_iter().map(|(n, (t, a))| format!("{n}\t{t}\t{a}\n")).collect();
        let _ = std::fs::create_dir_all(store());
        let _ = std::fs::write(store().join("titles.txt"), text);
    });
}

const TEXT_STRING: usize = 0x0650_1A20;

#[cfg(windows)]
fn find_titles(image: usize, numbers: &[u32]) -> HashMap<u32, (String, String)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery};
    let mut wanted: HashMap<u32, (u32, bool)> = HashMap::new();
    for &n in numbers {
        wanted.insert(joaat(&format!("{n}S")), (n, true));
        wanted.insert(joaat(&format!("{n}A")), (n, false));
    }
    let class = (image + TEXT_STRING) as u64;
    let mut found: HashMap<u32, (String, String)> = HashMap::new();
    let mut at: usize = 1 << 32;
    let mut buf = vec![0u8; 4 << 20];
    while at < 1 << 40 {
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(at as *const _, &mut m, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let (base, size) = (m.BaseAddress as usize, m.RegionSize);
        if m.State == MEM_COMMIT && m.Protect == PAGE_READWRITE && size <= 256 << 20 {
            let mut o = 0;
            while o < size {
                let n = (size - o).min(buf.len());
                if read_own(base + o, &mut buf[..n]) {
                    for e in buf[..n].chunks_exact(16) {
                        if e[4..8] != [0; 4] {
                            continue;
                        }
                        let hash = u32::from_le_bytes(e[0..4].try_into().unwrap());
                        let Some(&(number, is_title)) = wanted.get(&hash) else { continue };
                        let mut obj = [0u8; 16];
                        let object = u64::from_le_bytes(e[8..16].try_into().unwrap()) as usize;
                        if !read_own(object, &mut obj) || u64::from_le_bytes(obj[0..8].try_into().unwrap()) != class {
                            continue;
                        }
                        let mut text = [0u8; 200];
                        let at = u64::from_le_bytes(obj[8..16].try_into().unwrap()) as usize;
                        let got = if read_own(at, &mut text) { 200 } else if read_own(at, &mut text[..48]) { 48 } else { continue };
                        let len = text[..got].iter().position(|&b| b == 0).unwrap_or(got);
                        let s = decode_text(&text[..len]);
                        let slot = found.entry(number).or_default();
                        if is_title { slot.0 = s } else { slot.1 = s }
                    }
                }
                o += n;
            }
        }
        at = base + size;
    }
    found.retain(|_, (t, _)| !t.is_empty());
    tracing::info!(titles = found.len(), of = numbers.len(), "leila music: radio titles found in the game's text");
    found
}

#[cfg(not(windows))]
fn find_titles(_: usize, _: &[u32]) -> HashMap<u32, (String, String)> {
    HashMap::new()
}

#[cfg(windows)]
fn read_own(at: usize, out: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut got = 0;
    unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, out.as_mut_ptr().cast(), out.len(), &mut got) != 0 && got == out.len() }
}

pub(super) fn decode_text(b: &[u8]) -> String {
    let s = match std::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(_) => b.iter().map(|&c| char::from(c)).collect(),
    };
    s.chars().filter(|&c| c != '\u{FFFD}').map(fold).collect::<String>().trim().to_owned()
}

fn fold(c: char) -> char {
    match c {
        'À'..='Å' => 'A',
        'à'..='å' => 'a',
        'Ç' => 'C',
        'ç' => 'c',
        'È'..='Ë' => 'E',
        'è'..='ë' => 'e',
        'Ì'..='Ï' => 'I',
        'ì'..='ï' => 'i',
        'Ñ' => 'N',
        'ñ' => 'n',
        'Ò'..='Ö' | 'Ø' => 'O',
        'ò'..='ö' | 'ø' => 'o',
        'Ù'..='Ü' => 'U',
        'ù'..='ü' => 'u',
        'Ý' => 'Y',
        'ý' | 'ÿ' => 'y',
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201C}' | '\u{201D}' => '"',
        '\u{2013}' | '\u{2014}' => '-',
        c => c,
    }
}

struct Playing {
    song: Song,
    stop: Arc<AtomicBool>,
    played: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
}

fn playing() -> &'static Mutex<Option<Playing>> {
    static P: OnceLock<Mutex<Option<Playing>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(None))
}

pub(super) fn now() -> Option<(Song, u64)> {
    let p = playing().lock().unwrap_or_else(|e| e.into_inner());
    p.as_ref().filter(|p| !p.done.load(Ordering::Relaxed)).map(|p| (p.song.clone(), p.played.load(Ordering::Relaxed) / 48_000))
}

pub(super) fn stop() {
    if let Some(p) = playing().lock().unwrap_or_else(|e| e.into_inner()).take() {
        p.stop.store(true, Ordering::Relaxed);
    }
}

pub(super) fn play(song: &Song) {
    stop();
    let Some(dir) = GAME_DIR.get() else { return };
    let path = dir.join("audio.rpf");
    let (stop, played, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let p = Playing { song: song.clone(), stop: stop.clone(), played: played.clone(), done: done.clone() };
    let song = song.clone();
    let _ = std::thread::Builder::new().name("leila music".into()).spawn(move || {
        let r = out::play(&path, &song, &stop, &played);
        if let Err(why) = r {
            tracing::warn!("leila music: {why}");
        }
        done.store(true, Ordering::Relaxed);
    });
    *playing().lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
}

pub(super) fn decode(path: &Path, song: &Song, mut sink: impl FnMut(&[i16]) -> bool) -> Result<(), String> {
    use opus_pure::OpusDecoder;
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut dec = OpusDecoder::new(48_000, 2).map_err(|e| format!("{e:?}"))?;
    let mut pcm = vec![0f32; 5760 * 2];
    let mut out = Vec::with_capacity(5760 * 2);
    let mut pos = 0u64;
    let mut pages = |bytes: &[u8], pos: &mut u64| -> Result<bool, String> {
        for page in bytes.chunks(PAGE as usize) {
            for packet in packets(page) {
                let n = dec.decode(packet, 5760, &mut pcm).map_err(|e| format!("{e:?}"))?;
                let (lo, hi) = (song.start.saturating_sub(*pos).min(n as u64) as usize, song.end.saturating_sub(*pos).min(n as u64) as usize);
                *pos += n as u64;
                if lo < hi {
                    out.clear();
                    out.extend(pcm[lo * 2..hi * 2].iter().map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
                    if !sink(&out) {
                        return Ok(false);
                    }
                }
                if *pos >= song.end {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    };
    if song.paged() {
        let mut at = 0;
        while at < song.data_len {
            let n = (song.data_len - at).min(0x8_0000);
            let bytes = read_at(&mut f, song.data + at, n as usize).map_err(|e| e.to_string())?;
            if !pages(&bytes, &mut pos)? {
                return Ok(());
            }
            at += n;
        }
        return Ok(());
    }
    for k in 0..u64::from(song.blocks) {
        let at = song.data + k * song.block;
        let len = song.block.min(song.data_len.saturating_sub(k * song.block));
        if len < PAGE {
            break;
        }
        let head = read_at(&mut f, at, 0x18 * song.channels as usize).map_err(|e| e.to_string())?;
        let (per, pages_at) = parse_block(&head, song.channels as usize).ok_or("a bad block")?;
        let (count, samples) = per[song.channel as usize];
        let frames = u64::from(samples) / u64::from(song.opus);
        if pos + frames <= song.start {
            pos += frames;
            continue;
        }
        let before: u64 = per[..song.channel as usize].iter().map(|&(p, _)| u64::from(p)).sum();
        let from = pages_at + before * PAGE;
        let bytes = read_at(&mut f, at + from, (u64::from(count) * PAGE).min(len.saturating_sub(from)) as usize).map_err(|e| e.to_string())?;
        if !pages(&bytes, &mut pos)? {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(windows)]
mod out {
    use super::*;
    use windows_sys::Win32::Media::Audio::*;

    const FRAMES: usize = 4800;
    const BUFFERS: usize = 4;

    pub(super) fn play(path: &Path, song: &Song, stop: &AtomicBool, played: &AtomicU64) -> Result<(), String> {
        let format = WAVEFORMATEX { wFormatTag: WAVE_FORMAT_PCM as u16, nChannels: 2, nSamplesPerSec: 48_000, nAvgBytesPerSec: 48_000 * 4, nBlockAlign: 4, wBitsPerSample: 16, cbSize: 0 };
        let mut wave: HWAVEOUT = std::ptr::null_mut();
        let r = unsafe { waveOutOpen(&mut wave, WAVE_MAPPER, &format, 0, 0, CALLBACK_NULL) };
        if r != 0 {
            return Err(format!("waveOutOpen: {r}"));
        }
        let mut data: Vec<Vec<i16>> = (0..BUFFERS).map(|_| vec![0i16; FRAMES * 2]).collect();
        let mut headers: Vec<WAVEHDR> = (0..BUFFERS).map(|_| unsafe { std::mem::zeroed() }).collect();
        let mut queued = [false; BUFFERS];
        let mut fill = Vec::with_capacity(FRAMES * 2);
        let mut next = 0;
        let size = std::mem::size_of::<WAVEHDR>() as u32;
        let mut send = |fill: &mut Vec<i16>, last: bool| -> bool {
            loop {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
                let h = &mut headers[next];
                if !queued[next] || h.dwFlags & WHDR_DONE != 0 {
                    if queued[next] {
                        unsafe { waveOutUnprepareHeader(wave, h, size) };
                        queued[next] = false;
                    }
                    if fill.is_empty() {
                        return true;
                    }
                    let buf = &mut data[next];
                    buf.clear();
                    buf.extend_from_slice(fill);
                    fill.clear();
                    *h = WAVEHDR { lpData: buf.as_mut_ptr().cast(), dwBufferLength: (buf.len() * 2) as u32, ..unsafe { std::mem::zeroed() } };
                    unsafe {
                        waveOutPrepareHeader(wave, h, size);
                        waveOutWrite(wave, h, size);
                    }
                    queued[next] = true;
                    next = (next + 1) % BUFFERS;
                    return true;
                }
                if last {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut sent = 0u64;
        let r = decode(path, song, |frames| {
            fill.extend_from_slice(frames);
            if fill.len() >= FRAMES * 2 {
                if !send(&mut fill, false) {
                    return false;
                }
                sent += FRAMES as u64;
                played.store(sent.saturating_sub((FRAMES * BUFFERS) as u64), Ordering::Relaxed);
            }
            true
        });
        if !stop.load(Ordering::Relaxed) && !fill.is_empty() {
            send(&mut fill, false);
        }
        while !stop.load(Ordering::Relaxed) && headers.iter().zip(queued).any(|(h, q)| q && h.dwFlags & WHDR_DONE == 0) {
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe {
            waveOutReset(wave);
            for (h, q) in headers.iter_mut().zip(queued) {
                if q {
                    waveOutUnprepareHeader(wave, h, size);
                }
            }
            waveOutClose(wave);
        }
        r
    }
}

#[cfg(not(windows))]
mod out {
    use super::*;
    pub(super) fn play(_: &Path, _: &Song, _: &AtomicBool, _: &AtomicU64) -> Result<(), String> {
        Err("no sound out here".into())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn tag(kind: u8, size: u32, at: u32) -> [u8; 8] {
        ((u64::from(kind) << 56) | (u64::from(size) << 28) | u64::from(at)).to_le_bytes()
    }

    fn container(flags: u16) -> Vec<u8> {
        let n = 2u32;
        let mut h = b"ADAT".to_vec();
        h.extend(1u16.to_le_bytes());
        h.extend(flags.to_le_bytes());
        h.extend(n.to_le_bytes());
        let start = 16 + 10 * 2 + 4;
        h.extend(((start + 4 * 8) as u32).to_le_bytes());
        h.extend([0u8, 0, 3, 0]);
        h.extend([1, 2, 3, 4, 0, 0, 0, 0]);
        h.extend([0u8; 12]);
        h.extend(tag(0x48, 0x1c, 0x400));
        h.extend(tag(0x55, 0x3000, 0x800));
        h.extend(tag(0xa3, 0x10, 0x48));
        h.extend(tag(0xbd, 0x30, 0x41c));
        h
    }

    #[test]
    fn headers_are_read() {
        let h = container(0xFF25);
        assert_eq!(header_len(&h[..16]), Some((Kind::Streamed, h.len())));
        let s = parse_header(&h).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].iter().map(|c| c.kind).collect::<Vec<_>>(), vec![0x48, 0x55, 0xa3]);
        assert_eq!(s[1], vec![Chunk { kind: 0xbd, size: 0x30, at: 0x41c }]);
        assert_eq!(chunk(&s, 0x55), Some(Chunk { kind: 0x55, size: 0x3000, at: 0x800 }));
        assert_eq!(header_len(&container(0xFF21)[..16]).map(|k| k.0), Some(Kind::Paged));
        assert_eq!(header_len(&container(0xFF61)[..16]), None, "the 0x40 layout");
        assert_eq!(header_len(&container(0xFF02)[..16]), None, "no chunk indices");
    }

    #[test]
    fn hashes_are_the_games() {
        assert_eq!(joaat("trackid"), TRACKID);
        assert_eq!(joaat("TrackId"), TRACKID);
        assert_eq!(joaat("1838S"), 0x1F82_5218);
    }

    #[test]
    fn format_markers_and_blocks() {
        let mut c = Vec::new();
        for v in [2u32, 0x80000, 1, 7, 9_600_000] {
            c.extend(v.to_le_bytes());
        }
        c.extend([0x88u8, 0xff, 0x80, 0xbb, 0x0b, 0x02, 0xff, 0xff]);
        assert_eq!(parse_format(&c), Some((2, 0x80000, vec![(9_600_000, 48_000)])));

        let sound = hex("a446e4020000000080bb3aff52237201000000000000000051230b4a0b020000");
        assert_eq!(parse_sound_format(&sound), Some(0x02E4_46A4));
        let mut other = sound.clone();
        other[0x1c] = 4;
        assert_eq!(parse_sound_format(&other), None, "not Opus");

        let mut m = Vec::new();
        for (h, v, at) in [(TRACKID, 1838.0f32, 624_000u32), (0xE89A_E78C, 4.0, 5), (TRACKID, 1830.0, 9_744_000)] {
            m.extend(h.to_le_bytes());
            m.extend(v.to_le_bytes());
            m.extend(at.to_le_bytes());
            m.extend(0u32.to_le_bytes());
        }
        assert_eq!(parse_markers(&m), vec![(1838, 624_000), (1830, 9_744_000)]);

        let mut b = vec![0u8; 0x18 * 3];
        for c in 0..3 {
            b[0x18 * c + 4..0x18 * c + 8].copy_from_slice(&84u32.to_le_bytes());
            b[0x18 * c + 12..0x18 * c + 16].copy_from_slice(&967_680u32.to_le_bytes());
        }
        assert_eq!(parse_block(&b, 3), Some((vec![(84, 967_680); 3], 0x800)));

        let mut page = vec![0u8; 0x800];
        page[0..2].copy_from_slice(&3u16.to_le_bytes());
        page[2..5].copy_from_slice(&[0xfc, 1, 2]);
        page[5..7].copy_from_slice(&2u16.to_le_bytes());
        page[7..9].copy_from_slice(&[0xfc, 3]);
        assert_eq!(packets(&page).collect::<Vec<_>>(), vec![&[0xfc, 1, 2][..], &[0xfc, 3][..]]);
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn a_mix_is_cut_at_its_songs() {
        let minute = 60 * 48_000u64;
        let data = Chunk { kind: 0x55, size: 0x3000, at: 0x800 };
        let songs = songs_of(0x1000, data, (2, 0x80000, vec![((10 * minute * 2) as u32, 48_000)]), &[2], &[(1838, minute / 2), (1830, 4 * minute), (6666, 4 * minute + 100)], 3);
        let parts: Vec<_> = songs.iter().map(|s| (s.track, s.start, s.end)).collect();
        assert_eq!(parts, vec![(None, 0, minute / 2), (Some(1838), minute / 2, 4 * minute), (Some(6666), 4 * minute + 100, 10 * minute)]);
        assert_eq!((songs[1].data, songs[1].group), (0x1800, 3));
        let line = songs[1].line();
        assert_eq!(Song::from_line(&line).as_ref(), Some(&songs[1]));
        assert_eq!(default_name(&songs[1], 4), "Track 1838");
        assert_eq!(default_name(&songs[0], 4), "Part 5");
    }

    pub(crate) fn song(group: u32, track: Option<u32>, paged: bool) -> Song {
        Song { awc: 0x800, data: 0x1000, data_len: 0x80000, block: if paged { 0 } else { 0x80000 }, blocks: u32::from(!paged), channels: 1, channel: 0, opus: 2, start: 0, end: 48_000 * 200, track, group }
    }

    #[test]
    fn groups_by_archive_and_kind() {
        let songs = [song(5, None, false), song(2, Some(1), false), song(2, None, false), song(2, None, true), song(7, Some(9), false), song(9, None, true)];
        let g = groups(&songs);
        let shown: Vec<_> = g.iter().map(|g| (g.title(), g.file(), g.songs.len())).collect();
        assert_eq!(
            shown,
            vec![
                ("Radio station 1".to_owned(), "radio-01.txt".to_owned(), 2),
                ("Radio station 2".to_owned(), "radio-02.txt".to_owned(), 1),
                ("Music, not sorted 1".to_owned(), "music-01.txt".to_owned(), 1),
                ("Sounds, not sorted 1".to_owned(), "sounds-01.txt".to_owned(), 1),
                ("Sounds, not sorted 2".to_owned(), "sounds-02.txt".to_owned(), 1),
            ]
        );
        assert_eq!(default_name(&songs[3], 0), "Sound 1");
    }

    #[test]
    fn text_is_made_plain() {
        assert_eq!(decode_text(b"OUMOU SANGAR\xC9"), "OUMOU SANGARE");
        assert_eq!(decode_text("R\u{d3}IS\u{cd}N MURPHY".as_bytes()), "ROISIN MURPHY");
        assert_eq!(decode_text("Livin\u{2019} On The Edge ".as_bytes()), "Livin' On The Edge");
    }

    #[test]
    #[ignore]
    fn decodes_a_real_song() {
        let path = PathBuf::from(std::env::var_os("LEILA_MUSIC_RPF").expect("LEILA_MUSIC_RPF"));
        let at: u64 = std::env::var("LEILA_MUSIC_AT").expect("LEILA_MUSIC_AT").parse().unwrap();
        let mut f = File::open(&path).unwrap();
        let songs = read_songs(&mut f, at, 0).expect("a container the player reads");
        for s in &songs {
            println!("{} {:?} {}s opus {}ch paged {}", s.key(), s.track, s.seconds(), s.opus, s.paged());
        }
        let song = songs.iter().find(|s| s.track.is_some()).unwrap_or(&songs[0]);
        let mut pcm: Vec<i16> = Vec::new();
        decode(&path, song, |f| {
            pcm.extend_from_slice(f);
            pcm.len() < 48_000 * 2 * 10
        })
        .unwrap();
        let rms = (pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>() / pcm.len() as f64).sqrt();
        println!("decoded {} frames, rms {rms:.0}", pcm.len() / 2);
        assert!(pcm.len() >= 48_000 * 2 * 10 && rms > 100.0);
        if let Some(wav) = std::env::var_os("LEILA_MUSIC_WAV") {
            let mut w = Vec::new();
            let bytes = (pcm.len() * 2) as u32;
            w.extend(b"RIFF");
            w.extend((36 + bytes).to_le_bytes());
            w.extend(b"WAVEfmt ");
            for v in [16u32, 0x0002_0001, 48_000, 192_000, 0x0010_0004] {
                w.extend(v.to_le_bytes());
            }
            w.extend(b"data");
            w.extend(bytes.to_le_bytes());
            for s in pcm {
                w.extend(s.to_le_bytes());
            }
            std::fs::write(wav, w).unwrap();
        }
    }

    #[test]
    #[ignore]
    fn finds_the_songs() {
        let path = PathBuf::from(std::env::var_os("LEILA_MUSIC_RPF").expect("LEILA_MUSIC_RPF"));
        let t = std::time::Instant::now();
        let songs = scan(&path).unwrap();
        let g = groups(&songs);
        for k in [GroupKind::Radio, GroupKind::Music, GroupKind::Sounds] {
            let of: Vec<&Group> = g.iter().filter(|g| g.kind == k).collect();
            let n: usize = of.iter().map(|g| g.songs.len()).sum();
            let hours = of.iter().flat_map(|g| &g.songs).map(Song::seconds).sum::<u64>() / 3600;
            println!("{k:?}: {} groups, {n} songs, {hours} h", of.len());
        }
        println!("{} in all, in {:?}", songs.len(), t.elapsed());
        assert!(songs.len() > 100);
    }
}
