use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use ureq::ResponseExt;

pub const BASE: &str = "https://raw.githubusercontent.com/tshadofr/Leila-Workshop/main/";
pub const RELEASES: &str = "https://github.com/tshadofr/Leila-Workshop/releases/download/";
pub const LIST: &str = "catalog.json";
pub const VISE: &str = "vise";
const PROJECTS: &str = "https://github.com/";
const NEEDS: usize = 8;
pub const LIST_MAX: u64 = 2 << 20;
pub const PICTURE_MAX: u64 = 4 << 20;
pub const ITEM_MAX: u64 = 512 << 20;
const PICTURES: usize = 12;
const GAME: &str = "1.0.2.1";
const HIDDEN: [char; 14] = [
    '\u{200b}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    '\u{2028}', '\u{feff}',
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mod,
    Menu,
    Save,
    Preset,
    Controls,
}

impl Kind {
    pub fn loads(self) -> bool {
        matches!(self, Kind::Mod | Kind::Menu)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Workshop,
    Try,
    Mine,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub about: String,
    #[serde(default, rename = "use")]
    pub how: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub pictures: Vec<String>,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    pub item_version: String,
    #[serde(default)]
    pub added: String,
    #[serde(default)]
    pub changes: Option<String>,
    #[serde(default)]
    pub game: Vec<String>,
    #[serde(default)]
    pub clashes: Vec<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub runs: Option<String>,
    #[serde(default)]
    pub licence: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

impl Entry {
    pub fn vise(&self) -> bool {
        self.runs.as_deref() == Some(VISE)
    }
}

pub fn id_ok(id: &str) -> bool {
    (2..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn line(text: &str, max: usize) -> String {
    let clean: String = text.chars().filter(|c| !HIDDEN.contains(c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    clean.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

fn long(text: &str, max: usize) -> String {
    let text = text.replace("\r\n", "\n");
    text.trim().chars().filter(|c| !HIDDEN.contains(c) && (*c == '\n' || !c.is_control())).take(max).collect()
}

fn some(text: Option<String>, clean: impl Fn(&str) -> String) -> Option<String> {
    text.map(|t| clean(&t)).filter(|t| !t.is_empty())
}

fn relative(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|p| {
            !p.is_empty() && !p.starts_with('.') && !p.ends_with('.') && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
        })
}

pub fn address(base: &str, releases: &str, file: &str) -> Option<String> {
    for prefix in [releases, base] {
        if let Some(rest) = file.strip_prefix(prefix) {
            return relative(rest).then(|| file.to_string());
        }
    }
    relative(file).then(|| format!("{base}{file}"))
}

pub fn extension(file: &str) -> String {
    file.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

fn fits(kind: Kind, file: &str) -> bool {
    match extension(file).as_str() {
        "zip" => true,
        "asi" | "dll" => kind.loads(),
        "json" => kind == Kind::Preset,
        "ini" => kind == Kind::Controls,
        _ => false,
    }
}

fn checked(mut e: Entry, base: &str, releases: &str) -> Option<Entry> {
    e.name = line(&e.name, 80);
    e.item_version = line(&e.item_version, 32);
    e.sha256 = e.sha256.to_ascii_lowercase();
    let sound = id_ok(&e.id)
        && !e.id.starts_with("mine-")
        && !e.name.is_empty()
        && !e.item_version.is_empty()
        && (1..=ITEM_MAX).contains(&e.size)
        && crate::share::hex(&e.sha256, 64)
        && address(base, releases, &e.file).is_some()
        && fits(e.kind, &e.file)
        && e.runs.as_deref().is_none_or(|r| r == VISE && e.kind.loads())
        && (e.needs.is_empty() || e.kind.loads() && e.needs.len() <= NEEDS && e.needs.iter().all(|id| id_ok(id) && *id != e.id));
    if !sound {
        return None;
    }
    e.by = line(&e.by, 60);
    e.text = line(&e.text, 240);
    e.about = long(&e.about, 6000);
    e.how = some(e.how, |t| long(t, 3000));
    e.key = some(e.key, |t| line(t, 24));
    e.changes = some(e.changes, |t| long(t, 3000));
    e.added = Some(e.added).filter(|d| d.len() == 10 && d.bytes().all(|b| b.is_ascii_digit() || b == b'-')).unwrap_or_default();
    e.pictures.retain(|p| address(base, releases, p).is_some() && ["jpg", "jpeg", "png", "webp", "gif"].contains(&extension(p).as_str()));
    e.pictures.truncate(PICTURES);
    e.clashes.retain(|id| id_ok(id) && *id != e.id);
    e.licence = some(e.licence, |t| line(t, 40));
    e.source = e.source.map(|s| s.trim_end_matches('/').to_string()).filter(|s| s.strip_prefix(PROJECTS).is_some_and(relative));
    Some(e)
}

pub fn parse(bytes: &[u8], base: &str, releases: &str) -> Result<Vec<Entry>, String> {
    let bad = "The Workshop list could not be read. Try again later.";
    let list: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| bad)?;
    match list["version"].as_u64() {
        Some(1) => {}
        Some(_) => return Err("The Workshop needs a newer Leila.".into()),
        None => return Err(bad.into()),
    }
    let mut out: Vec<Entry> = Vec::new();
    for item in list["items"].as_array().ok_or(bad)? {
        let Some(entry) = serde_json::from_value(item.clone()).ok().and_then(|e| checked(e, base, releases)) else { continue };
        if out.iter().all(|e| e.id != entry.id) {
            out.push(entry);
        }
    }
    Ok(out)
}

pub fn game_ok(e: &Entry) -> bool {
    e.game.is_empty() || e.game.iter().any(|g| g == GAME)
}

#[derive(Debug, PartialEq)]
pub enum Miss {
    Absent,
    Failed(String),
}

impl From<String> for Miss {
    fn from(text: String) -> Miss {
        Miss::Failed(text)
    }
}

impl From<Miss> for String {
    fn from(miss: Miss) -> String {
        match miss {
            Miss::Absent => "This is not in the Workshop any more. Look for new things, then try again.".into(),
            Miss::Failed(text) => text,
        }
    }
}

pub fn home(asked: &str, answered: &ureq::http::Uri) -> bool {
    if !asked.starts_with("https://") {
        return true;
    }
    let host = answered.host().unwrap_or_default().to_ascii_lowercase();
    answered.scheme_str() == Some("https") && (host == "github.com" || host.ends_with(".githubusercontent.com"))
}

fn fetch(url: &str, max: u64, out: &mut dyn Write, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<u64, Miss> {
    let mut response = match crate::download::agent().get(url).call() {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(404)) => return Err(Miss::Absent),
        Err(e) => return Err(Miss::Failed(crate::download::unreachable(e))),
    };
    if !home(url, response.get_uri()) {
        return Err(Miss::Failed("The download was sent to another website, so Leila stopped it.".into()));
    }
    let mut from = response.body_mut().as_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0;
    loop {
        let n = from.read(&mut buf).map_err(|e| Miss::Failed(crate::download::broke_off(e).to_string()))?;
        if n == 0 {
            return Ok(got);
        }
        got += n as u64;
        if got > max {
            return Err(Miss::Failed("The download is larger than it should be, so Leila stopped it.".into()));
        }
        out.write_all(&buf[..n]).map_err(|e| Miss::Failed(e.to_string()))?;
        if !report(got, max) {
            return Err(Miss::Failed(crate::download::STOPPED.into()));
        }
    }
}

pub fn small(url: &str, max: u64) -> Result<Vec<u8>, Miss> {
    let mut out = Vec::new();
    fetch(url, max, &mut out, &mut |_, _| true)?;
    Ok(out)
}

pub fn sha(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(hex(&hash.finalize()));
        }
        hash.update(&buf[..n]);
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn same(path: &Path, e: &Entry) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == e.size) && sha(path).is_ok_and(|s| s == e.sha256)
}

pub fn item(url: &str, e: &Entry, to: &Path, report: &mut dyn FnMut(u64, u64) -> bool) -> Result<(), String> {
    if same(to, e) {
        return Ok(());
    }
    let part = to.with_extension("part");
    let got = (|| -> Result<(), String> {
        let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        fetch(url, e.size, &mut out, report)?;
        out.sync_all().map_err(|e| e.to_string())
    })();
    let got = got.and_then(|_| {
        if !same(&part, e) {
            return Err("The download is not the file the Workshop lists, so Leila did not use it. Try again later.".into());
        }
        std::fs::rename(&part, to).map_err(|e| e.to_string())
    });
    if got.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    got
}

pub fn picture_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let all = part.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - part.len()));
        for i in 0..4 {
            out.push(if i <= part.len() { LETTERS[(all >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}
