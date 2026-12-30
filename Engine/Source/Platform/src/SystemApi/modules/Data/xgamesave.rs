#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CString, c_char, c_void};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::collections::BTreeSet;
use std::sync::{Condvar, Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};
use super::{storage, xuser};
use crate::runtime;

pub const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
pub const IID_2026: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);

pub static OBJECT: Object = Object::new("game save", &VTABLE);
pub const INTERFACES: &[Interface] =
    &[(PROVIDER, PROVIDER, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

pub const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
pub const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
pub const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
pub const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
pub const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
pub const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
pub const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

const QUOTA: u64 = 256 << 20;
const MAX_UPDATE: usize = 16 << 20;
const MANIFEST: &str = "manifest";
const READABLE: usize = 100;

static SAVES: Mutex<()> = Mutex::new(());

fn saves_lock() -> std::sync::MutexGuard<'static, ()> {
    let mut order = order();
    let next = order.next;
    while order.pending.first().is_some_and(|&first| first < next) {
        order = ORDER_MOVED.wait(order).unwrap_or_else(|e| e.into_inner());
    }
    drop(order);
    its_turn()
}

fn its_turn() -> std::sync::MutexGuard<'static, ()> {
    SAVES.lock().unwrap_or_else(|e| e.into_inner())
}

struct Order {
    next: u64,
    pending: BTreeSet<u64>,
}

static ORDER: Mutex<Order> = Mutex::new(Order { next: 0, pending: BTreeSet::new() });
static ORDER_MOVED: Condvar = Condvar::new();

fn order() -> std::sync::MutexGuard<'static, Order> {
    ORDER.lock().unwrap_or_else(|e| e.into_inner())
}

struct Ticket(u64);

impl Ticket {
    fn take() -> Ticket {
        let mut order = order();
        let number = order.next;
        order.next += 1;
        order.pending.insert(number);
        Ticket(number)
    }

    fn turn(&self) {
        let mut order = order();
        while order.pending.first().is_some_and(|&first| first < self.0) {
            order = ORDER_MOVED.wait(order).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        order().pending.remove(&self.0);
        ORDER_MOVED.notify_all();
    }
}

pub fn settle() {
    settle_within(Duration::from_secs(5));
}

pub fn settle_in_time() {
    settle_within(Duration::from_secs(3));
}

fn settle_within(most: Duration) -> bool {
    let until = Instant::now() + most;
    let mut order = order();
    while !order.pending.is_empty() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            tracing::warn!(pending = order.pending.len(), "game save: still being written as the game ends");
            return false;
        }
        order = ORDER_MOVED.wait_timeout(order, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(order);
    while matches!(SAVES.try_lock(), Err(TryLockError::WouldBlock)) {
        if Instant::now() >= until {
            tracing::warn!("game save: the title's own save is still being written as the game ends");
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

fn runs_beside() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| leila_core::switch::on("LEILA_SAVE_BESIDE")) != leila_gpu::flip::on_more(leila_gpu::flip::SAVE_BESIDE)
}

fn beside(
    aside: bool,
    block: *mut AsyncBlock,
    identity: *const c_void,
    work: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    if !aside {
        let result = {
            let _saves = saves_lock();
            work()
        };
        return xasync::finished_with(block, identity, result);
    }
    leila_gpu::flip::SAVED_BESIDE.store(true, std::sync::atomic::Ordering::Relaxed);
    let ticket = Ticket::take();
    xasync::pending_with(block, identity, move || {
        ticket.turn();
        let result = {
            let _saves = its_turn();
            work()
        };
        drop(ticket);
        result
    })
}

fn outcome(hr: HRESULT) -> Result<Vec<u8>, HRESULT> {
    if hr < 0 { Err(hr) } else { Ok(Vec::new()) }
}

const PATIENCE: Duration = Duration::from_secs(2);

static REFUSED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn refusals() -> std::sync::MutexGuard<'static, BTreeSet<PathBuf>> {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner())
}

fn deadline(place: &Path) -> Instant {
    let known = {
        let refused = refusals();
        !refused.is_empty() && (refused.contains(place) || place.parent().is_some_and(|p| refused.contains(p)))
    };
    Instant::now() + patience(known)
}

const fn patience(refused: bool) -> Duration {
    if refused { Duration::ZERO } else { PATIENCE }
}

fn held(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

fn refused(place: &Path, e: std::io::Error) -> std::io::Error {
    if e.raw_os_error() == Some(5) {
        refusals().extend(place.parent().map(Path::to_owned));
    }
    refused_alone(place, e)
}

fn refused_alone(place: &Path, e: std::io::Error) -> std::io::Error {
    if held(&e) && refusals().insert(place.to_owned()) {
        tracing::warn!(place = %place.display(), %e, "game save: still held or refused; the next saves do not wait for it");
    }
    e
}

fn worked(place: &Path) {
    refusals().remove(place);
}

fn patient_read<T>(place: &Path, until: Instant, step: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let read = patient(until.min(deadline(place)), step).map_err(|e| refused_alone(place, e))?;
    worked(place);
    Ok(read)
}

fn reading(container: &Path) -> PathBuf {
    container.join("read")
}

fn patient<T>(until: Instant, mut step: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let (began, mut pause, mut tries) = (Instant::now(), Duration::from_millis(1), 0);
    loop {
        match step() {
            Err(e) if held(&e) && Instant::now() + pause < until => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
                tries += 1;
            }
            result => {
                if tries > 0 && result.is_ok() {
                    let ms = began.elapsed().as_millis() as u64;
                    tracing::info!(ms, tries, "game save: another program held a file; waited for it");
                }
                return result;
            }
        }
    }
}

fn file_name(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn decode(file: &str) -> Option<String> {
    if file.contains('.') {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = file.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

fn container_dir(root: &Path, name: &str) -> PathBuf {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = file_name(name);
    readable.truncate(READABLE);
    root.join(format!("{readable}~{hash:016x}"))
}

fn valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

struct Version {
    dir: PathBuf,
    highest: u64,
    name: String,
    display: String,
    blobs: Vec<String>,
}

impl Version {
    fn blob(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn sizes(&self) -> Vec<(String, u64)> {
        let size = |i| std::fs::metadata(self.blob(i)).map_or(0, |m| m.len());
        let blobs = self.blobs.iter().enumerate();
        blobs.map(|(i, n)| (n.clone(), size(i))).collect()
    }
}

fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, display].into_iter().chain(blobs.iter().copied()) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

fn version_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('v')?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn current(dir: &Path) -> std::io::Result<Option<Version>> {
    let mut committed = Vec::new();
    let mut highest = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if let Some(n) = version_number(&file) {
            highest = highest.max(n);
            if entry.file_type()?.is_dir() { committed.push(n); }
        } else if file.strip_suffix(".new").and_then(version_number).is_some() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    committed.sort_unstable_by(|a, b| b.cmp(a));
    for (i, number) in committed.iter().enumerate() {
        let path = dir.join(format!("v{number}"));
        let manifest = match std::fs::read(path.join(MANIFEST)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let Some(mut names) = parse_manifest(&manifest) else { continue };
        let blobs = names.split_off(2);
        let Ok([name, display]) = <[String; 2]>::try_from(names) else { continue };
        let expected = container_dir(Path::new(""), &name);
        if !dir.file_name().zip(expected.file_name()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)) {
            continue;
        }
        let complete = (0..blobs.len()).try_fold(true, |ok, b| -> std::io::Result<bool> {
            match std::fs::metadata(path.join(b.to_string())) {
                Ok(m) => Ok(ok && m.is_file()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            }
        })?;
        if !complete { continue; }
        for old in &committed[i + 1..] {
            let _ = std::fs::remove_dir_all(dir.join(format!("v{old}")));
        }
        return Ok(Some(Version { dir: path, highest, name, display, blobs }));
    }
    if highest == 0 { Ok(None) } else {
        Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "no complete committed save version"))
    }
}

fn current_named(dir: &Path, name: &str) -> std::io::Result<Option<Version>> {
    match current(dir) {
        Ok(v) => Ok(v.filter(|v| v.name == name)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

enum Source<'a> {
    Data(&'a [u8]),
    Kept(PathBuf),
}

fn commit(
    dir: &Path,
    number: u64,
    name: &str,
    display: &str,
    blobs: &[(&str, Source<'_>)],
    until: Instant,
) -> std::io::Result<()> {
    let staged = dir.join(format!("v{number}.new"));
    if staged.exists() {
        patient(until, || std::fs::remove_dir_all(&staged))?;
    }
    patient(until, || std::fs::create_dir_all(&staged))?;
    let write = |path: PathBuf, data: &[u8]| -> std::io::Result<()> {
        let mut file = patient(until, || std::fs::File::create(&path))?;
        file.write_all(data)?;
        file.sync_all()
    };
    for (i, (_, source)) in blobs.iter().enumerate() {
        let path = staged.join(i.to_string());
        match source {
            Source::Data(data) => write(path, data)?,
            Source::Kept(from) => patient(until, || {
                std::fs::hard_link(from, &path).or_else(|_| std::fs::copy(from, &path).map(drop))
            })?,
        }
    }
    let names: Vec<&str> = blobs.iter().map(|(n, _)| *n).collect();
    write(staged.join(MANIFEST), &manifest(name, display, &names))?;
    let committed = dir.join(format!("v{number}"));
    patient(until, || std::fs::rename(&staged, &committed))?;
    Ok(())
}

fn containers(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let file = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() {
            continue;
        }
        if file.ends_with(".gone") {
            let _ = std::fs::remove_dir_all(&path);
        } else if file.contains('~') {
            if let Ok(Some(v)) = current(&path) {
                out.push((v.name, path));
            }
        } else if let Some(name) = decode(&file)
            && let Some(dir) = migrate(root, &name, &path)
        {
            out.push((name, dir));
        }
    }
    out.sort();
    out.dedup();
    out
}

fn migrate(root: &Path, name: &str, old: &Path) -> Option<PathBuf> {
    let dir = container_dir(root, name);
    let done = current_named(&dir, name).ok()?.is_some();
    if !done {
        let refused = |what: &Path, e: std::io::Error| -> Option<PathBuf> {
            tracing::warn!(
                container = name,
                file = %what.display(),
                %e,
                "game save: not moved to the versioned layout yet"
            );
            None
        };
        let display = match std::fs::read_to_string(old.join(".display")) {
            Ok(display) => display,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return refused(&old.join(".display"), e),
        };
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in std::fs::read_dir(old).ok()? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => return refused(old, e),
            };
            let Some(blob) = entry.file_name().to_str().and_then(decode) else { continue };
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            match std::fs::read(entry.path()) {
                Ok(data) => blobs.push((blob, data)),
                Err(e) => return refused(&entry.path(), e),
            }
        }
        blobs.sort();
        let sources: Vec<_> = blobs
            .iter()
            .map(|(n, d)| (n.as_str(), Source::Data(d)))
            .collect();
        commit(&dir, 1, name, &display, &sources, deadline(&dir)).map_err(|e| refused(&dir, e)).ok()?;
        worked(&dir);
    }
    std::fs::remove_dir_all(old).ok()?;
    tracing::debug!(container = name, "game save: moved to the versioned layout");
    Some(dir)
}

fn used_bytes(root: &Path) -> u64 {
    containers(root)
        .iter()
        .filter_map(|(name, dir)| current_named(dir, name).ok().flatten())
        .map(|v| v.sizes().iter().map(|(_, size)| size).sum::<u64>())
        .sum()
}

struct Provider {
    root: PathBuf,
}
struct Container {
    name: String,
    dir: PathBuf,
}
#[derive(Clone)]
struct Update {
    name: String,
    dir: PathBuf,
    display: Option<String>,
    changes: Vec<(String, Option<Vec<u8>>)>,
}

fn get<'a, T>(handle: *const T) -> Option<&'a T> {
    unsafe { handle.as_ref() }
}
fn give<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}
fn take<T>(handle: *mut T) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

impl Provider {
    fn open(saves: &Path, config: Option<&str>) -> Result<Provider, HRESULT> {
        let config = config.filter(|c| !c.is_empty()).unwrap_or("default");
        let root = saves
            .join(format!("{:016X}", xuser::XUID))
            .join(file_name(config));
        std::fs::create_dir_all(&root).map_err(|_| NO_ACCESS)?;
        let _saves = saves_lock();
        containers(&root);
        Ok(Provider { root })
    }

    fn container(&self, name: &str) -> Container {
        Container {
            name: name.to_owned(),
            dir: container_dir(&self.root, name),
        }
    }
}

fn remaining(root: &Path) -> u64 {
    QUOTA
        .saturating_sub(used_bytes(root))
        .min(storage::disk_free(root))
}

fn no_room(written: u64, replaced: u64, used: u64, free: u64) -> Option<HRESULT> {
    if written > QUOTA.saturating_sub(used) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if written > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

fn io_error(dir: &Path, e: &std::io::Error) -> HRESULT {
    tracing::warn!(dir = %dir.display(), %e, "game save: failed");
    if e.kind() == std::io::ErrorKind::StorageFull {
        OUT_OF_LOCAL_STORAGE
    } else {
        NO_ACCESS
    }
}

impl Update {
    #[cfg(test)]
    fn submit(&self) -> HRESULT {
        let _saves = saves_lock();
        self.apply()
    }

    fn save(&self, aside: bool) -> HRESULT {
        let began = Instant::now();
        let hr = self.apply();
        let took = began.elapsed();
        let place = if aside { "beside the title" } else { "inside the title's call" };
        leila_gpu::hitch::note(format!("the title's save written {place}"), Some(took));
        if hr >= 0 {
            tracing::info!(container = %self.name, ms = took.as_millis() as u64, "game save: written {place}");
        }
        hr
    }

    fn apply(&self) -> HRESULT {
        let until = deadline(&self.dir);
        let current = match patient(until, || current(&self.dir)) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return io_error(&self.dir, &refused(&self.dir, e)),
        };
        if current.as_ref().is_some_and(|v| v.name != self.name) {
            return NO_ACCESS;
        }
        let mut blobs: Vec<(&str, Source<'_>)> = current
            .iter()
            .flat_map(|v| {
                let kept = v.blobs.iter().enumerate();
                kept.map(|(i, n)| (n.as_str(), Source::Kept(v.blob(i))))
            })
            .collect();
        for (name, data) in &self.changes {
            blobs.retain(|(n, _)| n != name);
            if let Some(data) = data {
                blobs.push((name, Source::Data(data)));
            }
        }
        blobs.sort_by(|a, b| a.0.cmp(b.0));
        let written: usize = blobs
            .iter()
            .map(|(_, s)| match s {
                Source::Data(d) => d.len(),
                Source::Kept(_) => 0,
            })
            .sum();
        if written > MAX_UPDATE {
            return UPDATE_TOO_BIG;
        }
        let replaced: u64 = current.as_ref().map_or(0, |v| {
            let sizes = v.sizes();
            let changed = sizes.iter().filter(|(n, _)| self.changes.iter().any(|(c, _)| c == n));
            changed.map(|(_, size)| size).sum()
        });
        let root = self.dir.parent().unwrap_or(&self.dir);
        let free = storage::disk_free(root);
        if let Some(hr) = no_room(written as u64, replaced, used_bytes(root), free) {
            return hr;
        }
        let display = self.display.as_deref();
        let display = display.or(current.as_ref().map(|v| v.display.as_str()));
        let Some(number) = current.as_ref().map_or(Some(1), |v| v.highest.checked_add(1)) else { return NO_ACCESS };
        if let Err(e) = commit(&self.dir, number, &self.name, display.unwrap_or(""), &blobs, until) {
            return io_error(&self.dir, &refused(&self.dir, e));
        }
        worked(&self.dir);
        worked(root);
        if let Some(old) = &current {
            let _ = std::fs::remove_dir_all(&old.dir);
        }
        S_OK
    }
}

#[cfg(test)]
#[test]
fn a_bad_newer_version_does_not_displace_the_last_complete_save() {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("leila-recover-{}-{unique}", std::process::id()));
    let dir = container_dir(&root, "test");
    commit(&dir, 1, "test", "", &[("checkpoint", Source::Data(b"last good"))], deadline(&dir)).unwrap();
    std::fs::create_dir(dir.join("v2")).unwrap();
    std::fs::write(dir.join("v2/manifest"), b"torn").unwrap();
    std::fs::create_dir(dir.join("v3")).unwrap();
    std::fs::write(dir.join("v3/manifest"), manifest("test", "", &["missing"])).unwrap();
    commit(&dir, 4, "another slot", "", &[("checkpoint", Source::Data(b"wrong slot"))], deadline(&dir)).unwrap();
    std::fs::create_dir(dir.join("v09")).unwrap();
    let c = Container { dir: dir.clone(), name: "test".into() };
    assert_eq!(read(&c, None).unwrap()[0].1, b"last good");
    let update = Update { dir: dir.clone(), name: "test".into(), display: None,
        changes: vec![("checkpoint".into(), Some(b"next".to_vec()))] };
    assert_eq!(update.submit(), S_OK);
    assert!(dir.join("v5/manifest").is_file());
    assert_eq!(read(&c, None).unwrap()[0].1, b"next");
    assert!(dir.join("v09").is_dir());
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(all(test, windows))]
#[test]
fn a_blob_that_cannot_be_read_is_not_lost_when_the_old_layout_is_moved() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("leila-migrate-{}-{unique}", std::process::id()));
    let old = root.join(file_name("slot"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"first").unwrap();
    std::fs::write(old.join(file_name("b")), b"second").unwrap();
    std::fs::write(old.join(".display"), b"Slot").unwrap();
    {
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(old.join(file_name("b")));
        let _held = held.unwrap();
        let _ = migrate(&root, "slot", &old);
    }
    let found = containers(&root);
    let c = Container { dir: container_dir(&root, "slot"), name: "slot".into() };
    let blobs = read(&c, None);
    let _ = std::fs::remove_dir_all(&root);
    let blobs = blobs.expect("the container is there");
    let names: Vec<&str> = blobs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(blobs[1].1, b"second");
    assert_eq!(found.len(), 1, "{found:?}");
}

#[cfg(test)]
#[test]
fn crash_after_migration_commit_does_not_duplicate_container() {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("leila-mig-dedup-{}-{unique}", std::process::id()));
    let old = root.join(file_name("slot"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"data").unwrap();
    let dir = container_dir(&root, "slot");
    commit(&dir, 1, "slot", "", &[("a", Source::Data(b"data"))], deadline(&dir)).unwrap();

    let found = containers(&root);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0], ("slot".to_owned(), dir.clone()));
    assert!(!old.exists(), "old folder should be removed during recovery");

    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"data").unwrap();
    let used = used_bytes(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(used, 4);
}

fn delete(root: &Path, name: &str) -> HRESULT {
    let dir = container_dir(root, name);
    let until = deadline(&dir);
    match patient(until, || current_named(&dir, name)) {
        Ok(Some(_)) => {}
        Ok(None) => return S_OK,
        Err(e) => return io_error(&dir, &refused(&dir, e)),
    }
    let gone = dir.with_extension("gone");
    let _ = std::fs::remove_dir_all(&gone);
    if let Err(e) = patient(until, || std::fs::rename(&dir, &gone)) {
        return io_error(&dir, &refused(&dir, e));
    }
    worked(&dir);
    worked(root);
    let _ = std::fs::remove_dir_all(&gone);
    S_OK
}

struct BlobFile {
    name: String,
    file: std::fs::File,
    len: u32,
}

fn open_blobs(c: &Container, names: Option<Vec<String>>) -> Result<Vec<BlobFile>, HRESULT> {
    let until = Instant::now() + PATIENCE;
    let version = patient_read(&reading(&c.dir), until, || current_named(&c.dir, &c.name))
        .map_err(|e| io_error(&c.dir, &e))?
        .ok_or(BLOB_NOT_FOUND)?;
    let names = names.unwrap_or_else(|| version.blobs.clone());
    names
        .into_iter()
        .map(|name| {
            let i = version.blobs.iter().position(|b| *b == name).ok_or(BLOB_NOT_FOUND)?;
            let path = version.blob(i);
            let file = patient_read(&path, until, || std::fs::File::open(&path)).map_err(|e| io_error(&c.dir, &e))?;
            let len = file.metadata().map_err(|e| io_error(&c.dir, &e))?.len();
            let Some(len) = reportable_size(len) else {
                tracing::warn!(
                    dir = %c.dir.display(),
                    blob = name,
                    len,
                    "game save: blob too large to read"
                );
                return Err(NO_ACCESS);
            };
            Ok(BlobFile { name, file, len })
        })
        .collect()
}

const BLOB: usize = 24;

fn layout_size(blobs: &[BlobFile]) -> Result<usize, HRESULT> {
    let mut total = blobs.len().checked_mul(BLOB).ok_or(NO_ACCESS)?;
    for blob in blobs {
        total = total
            .checked_add(blob.name.len() + 1)
            .and_then(|total| total.checked_add(blob.len as usize))
            .ok_or(NO_ACCESS)?;
    }
    Ok(total)
}

fn write_layout(
    blobs: &mut [BlobFile],
    out: &mut [u8],
    base: usize,
    dir: &Path,
) -> Result<(), HRESULT> {
    let total = layout_size(blobs)?;
    if out.len() != total {
        return Err(BUFFER_TOO_SMALL);
    }
    let mut at = blobs.len() * BLOB;
    for (i, blob) in blobs.iter_mut().enumerate() {
        let name_at = base.checked_add(at).ok_or(NO_ACCESS)?;
        out[at..at + blob.name.len()].copy_from_slice(blob.name.as_bytes());
        at += blob.name.len();
        out[at] = 0;
        at += 1;
        let data_at = base.checked_add(at).ok_or(NO_ACCESS)?;
        let mut entry = [0u8; BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&blob.len.to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
        out[i * BLOB..(i + 1) * BLOB].copy_from_slice(&entry);
        let len = blob.len as usize;
        std::io::Read::read_exact(&mut blob.file, &mut out[at..at + len])
            .map_err(|e| io_error(dir, &e))?;
        at += len;
    }
    Ok(())
}

fn read_layout(c: &Container, names: Option<Vec<String>>) -> Result<Vec<u8>, HRESULT> {
    let _saves = saves_lock();
    let mut blobs = open_blobs(c, names)?;
    let total = layout_size(&blobs)?;
    let mut out = vec![0u8; total];
    write_layout(&mut blobs, &mut out, 0, &c.dir)?;
    Ok(out)
}

#[cfg(test)]
fn read(c: &Container, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _saves = saves_lock();
    let version = current_named(&c.dir, &c.name)
        .map_err(|e| io_error(&c.dir, &e))?
        .ok_or(BLOB_NOT_FOUND)?;
    let names = names.unwrap_or_else(|| version.blobs.clone());
    names
        .into_iter()
        .map(|name| {
            let i = version.blobs.iter().position(|b| *b == name).ok_or(BLOB_NOT_FOUND)?;
            let data = read_blob(&c.dir, &version.blob(i), &name)?;
            Ok((name, data))
        })
        .collect()
}

#[cfg(test)]
fn read_blob(dir: &Path, file: &Path, name: &str) -> Result<Vec<u8>, HRESULT> {
    let mut file = std::fs::File::open(file).map_err(|e| io_error(dir, &e))?;
    let len = file.metadata().map_err(|e| io_error(dir, &e))?.len();
    if reportable_size(len).is_none() {
        tracing::warn!(
            dir = %dir.display(),
            blob = name,
            len,
            "game save: blob too large to read"
        );
        return Err(NO_ACCESS);
    }
    let mut data = Vec::with_capacity(len as usize);
    std::io::Read::read_to_end(&mut file, &mut data).map_err(|e| io_error(dir, &e))?;
    Ok(data)
}

#[cfg(test)]
fn layout(blobs: &[(String, Vec<u8>)], base: usize) -> Result<Vec<u8>, HRESULT> {
    let mut out = vec![0u8; blobs.len() * BLOB];
    for (i, (name, data)) in blobs.iter().enumerate() {
        let name_at = base + out.len();
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        let data_at = base + out.len();
        out.extend_from_slice(data);
        let size = reportable_size(data.len() as u64).ok_or(NO_ACCESS)?;
        let entry = &mut out[i * BLOB..(i + 1) * BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&size.to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    Ok(out)
}

fn names(names: *const *const c_char, count: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    let names = unsafe { std::slice::from_raw_parts(names, count as usize) };
    Some(names.iter().map(|&n| text(n).unwrap_or_default()).collect())
}

type This = *const Object;
type ContainerCallback = extern "system" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = extern "system" fn(*const BlobInfo, *mut c_void) -> bool;

#[repr(C)]
pub struct ContainerInfo {
    pub name: *const c_char,
    pub display_name: *const c_char,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified: i64,
    pub needs_sync: bool,
}

#[repr(C)]
pub struct BlobInfo {
    pub name: *const c_char,
    pub size: u32,
}

fn report(root: &Path, keep: impl Fn(&str) -> bool, context: *mut c_void, callback: ContainerCallback) {
    let infos: Vec<(CString, CString, u32, u64, i64)> = {
        let _saves = saves_lock();
        containers(root)
            .into_iter()
            .filter(|(name, _)| keep(name))
            .filter_map(|(name, dir)| current_named(&dir, &name).ok().flatten())
            .map(|v| {
                let modified = std::fs::metadata(v.dir.join(MANIFEST))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                let size = v.sizes().iter().map(|(_, s)| s).sum();
                let count = v.blobs.len() as u32;
                (cstring(&v.name), cstring(&v.display), count, size, modified)
            })
            .collect()
    };
    for (name, display, blob_count, total_size, last_modified) in &infos {
        let info = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: *blob_count,
            total_size: *total_size,
            last_modified: *last_modified,
            needs_sync: false,
        };
        if !callback(&info, context) {
            break;
        }
    }
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

static INIT: u8 = 0;
static QUOTA_CALL: u8 = 0;
static DELETE: u8 = 0;
static READ: u8 = 0;
static SUBMIT: u8 = 0;

extern "system" fn initialize_async(
    _: This,
    _user: *const c_void,
    config: *const c_char,
    _sync_on_demand: bool,
    block: *mut AsyncBlock,
) -> HRESULT {
    let saves = runtime::title().saves();
    let result = if saves.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        Err(NO_ACCESS)
    } else {
        Provider::open(&saves, text(config).as_deref()).map(|p| xasync::bytes(give(p)))
    };
    xasync::finished_with(block, (&raw const INIT).cast(), result)
}
extern "system" fn initialize_result(
    _: This,
    block: *mut AsyncBlock,
    out: *mut *mut Provider,
) -> HRESULT {
    xasync::result(block, (&raw const INIT).cast(), out)
}
extern "system" fn close_provider(_: This, provider: *mut Provider) {
    take(provider);
}

extern "system" fn quota_async(
    _: This,
    provider: *const Provider,
    block: *mut AsyncBlock,
) -> HRESULT {
    let identity = (&raw const QUOTA_CALL).cast();
    let Some(root) = get(provider).map(|p| p.root.clone()) else {
        return xasync::finished(block, identity, E_INVALIDARG);
    };
    beside(runs_beside(), block, identity, move || Ok(xasync::bytes(remaining(&root) as i64)))
}
extern "system" fn quota_result(_: This, block: *mut AsyncBlock, out: *mut i64) -> HRESULT {
    xasync::result(block, (&raw const QUOTA_CALL).cast(), out)
}

extern "system" fn delete_async(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    block: *mut AsyncBlock,
) -> HRESULT {
    let identity = (&raw const DELETE).cast();
    let hr = match (get(provider), text(name)) {
        (Some(p), Some(name)) if valid_container(&name) => {
            let root = p.root.clone();
            return beside(runs_beside(), block, identity, move || outcome(delete(&root, &name)));
        }
        (Some(_), Some(_)) => INVALID_CONTAINER_NAME,
        _ => E_INVALIDARG,
    };
    xasync::finished(block, identity, hr)
}
extern "system" fn delete_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const DELETE).cast(), 0, none, none.cast())
}

extern "system" fn container_info(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(name), Some(callback)) = (get(provider), text(name), callback) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    report(&p.root, |n| n == name, context, callback);
    S_OK
}

extern "system" fn enumerate_containers(
    _: This,
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(callback)) = (get(provider), callback) else {
        return E_INVALIDARG;
    };
    report(&p.root, |_| true, context, callback);
    S_OK
}

extern "system" fn create_container(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    out: *mut *mut Container,
) -> HRESULT {
    let (Some(p), Some(name)) = (get(provider), text(name)) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    put(out, give(p.container(&name)))
}
extern "system" fn close_container(_: This, container: *mut Container) {
    take(container);
}

fn reportable_size(size: u64) -> Option<u32> {
    u32::try_from(size).ok()
}

extern "system" fn enumerate_blobs(
    _: This,
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let (Some(c), Some(callback)) = (get(container), callback) else {
        return E_INVALIDARG;
    };
    let prefix = text(prefix).unwrap_or_default();
    let blobs = {
        let _saves = saves_lock();
        let version = current_named(&c.dir, &c.name).ok().flatten();
        version.map(|v| v.sizes()).unwrap_or_default()
    };
    for (name, size) in blobs.into_iter().filter(|(n, _)| n.starts_with(&prefix)) {
        let Some(size) = reportable_size(size) else {
            tracing::warn!(
                container = &c.name,
                blob = &name,
                size,
                "game save: blob too large to report, skipped"
            );
            continue;
        };
        let name = cstring(&name);
        let info = BlobInfo {
            name: name.as_ptr(),
            size,
        };
        if !callback(&info, context) {
            break;
        }
    }
    S_OK
}

extern "system" fn read_blobs(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: *mut u32,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    let wanted = unsafe { count.as_ref() }.copied().unwrap_or(0);
    let requested = names(blob_names, wanted);
    let _saves = saves_lock();
    let mut blobs = match open_blobs(c, requested) {
        Ok(blobs) => blobs,
        Err(hr) => return hr,
    };
    let total = match layout_size(&blobs) {
        Ok(total) => total,
        Err(hr) => return hr,
    };
    if out.is_null() || size < total {
        return BUFFER_TOO_SMALL;
    }
    let bytes = unsafe { std::slice::from_raw_parts_mut(out, total) };
    if let Err(hr) = write_layout(&mut blobs, bytes, out as usize, &c.dir) {
        return hr;
    }
    put(count, blobs.len() as u32)
}

extern "system" fn read_async(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: u32,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = match get(container) {
        Some(c) => read_layout(c, names(blob_names, count)),
        None => Err(E_INVALIDARG),
    };
    xasync::finished_with(block, (&raw const READ).cast(), result)
}
extern "system" fn read_result(
    _: This,
    block: *mut AsyncBlock,
    size: usize,
    out: *mut u8,
    count: *mut u32,
) -> HRESULT {
    let mut used = 0;
    let hr = xasync::XAsyncGetResult(block, (&raw const READ).cast(), size, out.cast(), &mut used);
    if hr == xasync::E_NOT_SUFFICIENT_BUFFER {
        return BUFFER_TOO_SMALL;
    }
    if hr < 0 {
        return hr;
    }
    let blobs = if used == 0 {
        0
    } else {
        unsafe { out.cast::<usize>().read_unaligned() / BLOB }
    };
    for i in 0..blobs {
        for field in [0, 16] {
            unsafe {
                let p = out.add(i * BLOB + field).cast::<usize>();
                p.write_unaligned(p.read_unaligned() + out as usize);
            }
        }
    }
    put(count, blobs as u32)
}

extern "system" fn create_update(
    _: This,
    container: *const Container,
    display: *const c_char,
    out: *mut *mut Update,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    put(
        out,
        give(Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: text(display),
            changes: Vec::new(),
        }),
    )
}
extern "system" fn close_update(_: This, update: *mut Update) {
    take(update);
}

extern "system" fn write_blob(
    _: This,
    update: *mut Update,
    name: *const c_char,
    data: *const u8,
    size: usize,
) -> HRESULT {
    let (Some(update), Some(name)) = (unsafe { update.as_mut() }, text(name)) else {
        return E_INVALIDARG;
    };
    if name.is_empty() || (data.is_null() && size > 0) {
        return E_INVALIDARG;
    }
    if size > MAX_UPDATE {
        return UPDATE_TOO_BIG;
    }
    let data = if size == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data, size) }.to_vec()
    };
    update.changes.push((name, Some(data)));
    S_OK
}

extern "system" fn delete_blob(_: This, update: *mut Update, name: *const c_char) -> HRESULT {
    match (unsafe { update.as_mut() }, text(name)) {
        (Some(update), Some(name)) if !name.is_empty() => {
            update.changes.push((name, None));
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

extern "system" fn submit_async(_: This, update: *const Update, block: *mut AsyncBlock) -> HRESULT {
    let identity = (&raw const SUBMIT).cast();
    let Some(update) = get(update) else {
        return xasync::finished(block, identity, E_INVALIDARG);
    };
    if !runs_beside() {
        let result = {
            let _saves = saves_lock();
            outcome(update.save(false))
        };
        return xasync::finished_with(block, identity, result);
    }
    let update = update.clone();
    beside(true, block, identity, move || outcome(update.save(true)))
}
extern "system" fn submit_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const SUBMIT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<30> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),
    initialize_async as *const (),
    initialize_result as *const (),
    close_provider as *const (),
    missing::<7> as *const (),
    quota_async as *const (),
    quota_result as *const (),
    missing::<10> as *const (),
    delete_async as *const (),
    delete_result as *const (),
    container_info as *const (),
    enumerate_containers as *const (),
    missing::<15> as *const (),
    create_container as *const (),
    close_container as *const (),
    missing::<18> as *const (),
    enumerate_blobs as *const (),
    read_blobs as *const (),
    read_async as *const (),
    read_result as *const (),
    create_update as *const (),
    close_update as *const (),
    write_blob as *const (),
    delete_blob as *const (),
    missing::<27> as *const (),
    submit_async as *const (),
    submit_result as *const (),
]);

#[cfg(test)]
#[test]
fn oversized_blob_is_refused_not_wrapped() {
    assert_eq!(reportable_size(4_294_967_297), None);
    assert_eq!(4_294_967_297_u64 as u32, 1);
    assert_eq!(reportable_size(u32::MAX as u64), Some(u32::MAX));
    assert_eq!(reportable_size(16 * 1024 * 1024), Some(16 * 1024 * 1024));
}

#[cfg(test)]
#[test]
fn oversized_blob_read_is_refused_before_allocating() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("leila-bigblob-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("0");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(u64::from(u32::MAX) + 2).unwrap();
    drop(f);
    let small = dir.join("1");
    std::fs::write(&small, b"abc").unwrap();

    let refused = read_blob(&dir, &big, "big");
    let kept = read_blob(&dir, &small, "small");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(refused, Err(NO_ACCESS));
    assert_eq!(kept, Ok(b"abc".to_vec()));
}

#[cfg(test)]
#[test]
fn layout_writes_checked_size() {
    let out = layout(&[("a".to_string(), vec![7; 5])], 0).unwrap();
    assert_eq!(&out[8..12], &5u32.to_le_bytes());
    assert_eq!(reportable_size(u64::from(u32::MAX) + 2), None);
}

#[cfg(test)]
#[test]
fn direct_read_matches_layout_and_leaves_small_buffers_alone() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("leila-direct-{}-{unique}", std::process::id()));
    let dir = container_dir(&root, "slot");
    let a = vec![b'a'; 300];
    let b: Vec<u8> = (0..=255u8).collect();
    commit(
        &dir,
        1,
        "slot",
        "Slot",
        &[("checkpoint", Source::Data(&a)), ("meta", Source::Data(&b))],
        deadline(&dir),
    )
    .unwrap();
    let c = Container { dir: dir.clone(), name: "slot".into() };
    let blobs = read(&c, None).unwrap();
    let expected = layout(&blobs, 0).unwrap();
    assert_eq!(read_layout(&c, None).unwrap(), expected);
    let mut buffer = vec![0xAAu8; expected.len()];
    let base = buffer.as_mut_ptr() as usize;
    let expected_at_base = layout(&blobs, base).unwrap();
    let mut count = 0u32;
    let hr = read_blobs(
        std::ptr::null(),
        &raw const c,
        std::ptr::null(),
        &mut count,
        buffer.len(),
        buffer.as_mut_ptr(),
    );
    assert_eq!(hr, S_OK);
    assert_eq!(count, 2);
    assert_eq!(buffer, expected_at_base);
    let mut small = vec![0x55u8; expected.len() - 1];
    let mut count = 0u32;
    let hr = read_blobs(
        std::ptr::null(),
        &raw const c,
        std::ptr::null(),
        &mut count,
        small.len(),
        small.as_mut_ptr(),
    );
    assert_eq!(hr, BUFFER_TOO_SMALL);
    assert!(small.iter().all(|&byte| byte == 0x55));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(test)]
#[test]
fn direct_read_refuses_an_oversized_blob_before_reading() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("leila-bigread-{}-{unique}", std::process::id()));
    let dir = container_dir(&root, "slot");
    std::fs::create_dir_all(dir.join("v1")).unwrap();
    std::fs::write(
        dir.join("v1").join(MANIFEST),
        manifest("slot", "", &["big"]),
    )
    .unwrap();
    let big = dir.join("v1").join("0");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(u64::from(u32::MAX) + 2).unwrap();
    drop(file);
    let c = Container { dir: dir.clone(), name: "slot".into() };
    assert_eq!(open_blobs(&c, None).err(), Some(NO_ACCESS));
    let mut count = 0u32;
    let mut small = [0u8; 8];
    let hr = read_blobs(
        std::ptr::null(),
        &raw const c,
        std::ptr::null(),
        &mut count,
        small.len(),
        small.as_mut_ptr(),
    );
    assert_eq!(hr, NO_ACCESS);
    assert_eq!(small, [0u8; 8]);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(all(test, windows))]
mod beside_tests {
    use super::*;

    fn root(what: &str) -> PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("leila-{what}-{}-{unique}", std::process::id()))
    }

    fn update(root: &Path, text: &str) -> Update {
        let changes = vec![("a".to_owned(), Some(text.as_bytes().to_vec()))];
        Update { name: "slot".into(), dir: container_dir(root, "slot"), display: None, changes }
    }

    fn slot(root: &Path) -> Container {
        Container { name: "slot".into(), dir: container_dir(root, "slot") }
    }

    fn status(block: &mut AsyncBlock, wait: bool) -> HRESULT {
        xasync::XAsyncGetStatus(block, wait)
    }

    #[test]
    fn a_file_held_for_a_moment_does_not_fail_a_save() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root = root("held");
        let dir = container_dir(&root, "slot");
        std::fs::create_dir_all(dir.join("probe")).unwrap();
        std::fs::write(dir.join("probe/0"), b"x").unwrap();
        let hold = |path: PathBuf| std::fs::OpenOptions::new().read(true).share_mode(7).open(path);
        let held = hold(dir.join("probe/0")).unwrap();
        let refused = std::fs::rename(dir.join("probe"), dir.join("moved")).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(5), "the fault this is about");
        drop(held);

        let staged = dir.join("v1.new/0");
        let scanner = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            while Instant::now() < until {
                if let Ok(held) = hold(staged.clone()) {
                    std::thread::sleep(Duration::from_millis(150));
                    drop(held);
                    return true;
                }
            }
            false
        });
        let hr = update(&root, &"x".repeat(8 << 20)).submit();
        assert!(scanner.join().unwrap(), "the file was held");
        assert_eq!(hr, S_OK);
        assert_eq!(read(&slot(&root), None).unwrap()[0].1.len(), 8 << 20);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_stays_held_costs_one_wait() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root = root("stays");
        let taken = |f: &mut dyn FnMut()| {
            let began = Instant::now();
            f();
            began.elapsed()
        };
        let short = PATIENCE / 2;
        let container = slot(&root);
        assert_eq!(update(&root, "one").submit(), S_OK);
        let hold = |share: u32| {
            let blob = current(&container.dir).unwrap().unwrap().blob(0);
            std::fs::OpenOptions::new().read(true).share_mode(share).open(blob).unwrap()
        };

        let held_file = hold(0);
        let mut reads = || assert!(open_blobs(&container, None).is_err());
        assert!(taken(&mut reads) >= short);
        assert!(taken(&mut reads) < short);
        assert!(taken(&mut reads) < short);
        drop(held_file);
        assert!(open_blobs(&container, None).is_ok());

        let held_file = hold(7);
        let mut deletes = || assert!(delete(&root, &container.name) < 0);
        assert!(taken(&mut deletes) >= short);
        assert!(taken(&mut deletes) < short);
        assert_eq!(deadline(&container_dir(&root, "another")).saturating_duration_since(Instant::now()), Duration::ZERO);
        drop(held_file);
        assert_eq!(update(&root, "two").submit(), S_OK);
        assert!(deadline(&container.dir) > Instant::now() + short);
        assert!(deadline(&container_dir(&root, "another")) > Instant::now() + short);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_denied_read_takes_no_patience_from_the_saves() {
        let root = root("denied");
        let dir = slot(&root).dir;
        let short = Instant::now() + Duration::from_millis(5);
        let denied = patient_read(&reading(&dir), short, || Err::<(), _>(std::io::Error::from_raw_os_error(5)));
        assert!(denied.is_err());
        let half = PATIENCE / 2;
        assert!(deadline(&reading(&dir)) < Instant::now() + half, "the read itself is not waited for again");
        assert!(deadline(&dir) > Instant::now() + half);
        assert!(deadline(&container_dir(&root, "another")) > Instant::now() + half);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_save_inside_the_titles_call_is_waited_for_at_the_end() {
        let writing = its_turn();
        assert!(!settle_within(Duration::from_millis(30)));
        drop(writing);
        assert!(settle_within(Duration::from_secs(5)));
    }

    #[test]
    fn a_refusal_that_does_not_end_is_waited_for_once() {
        assert_eq!((patience(false), patience(true)), (PATIENCE, Duration::ZERO));
        let mut tries = 0;
        let began = Instant::now();
        let denied = patient(began + patience(true), || -> std::io::Result<()> {
            tries += 1;
            Err(std::io::Error::from_raw_os_error(5))
        });
        assert_eq!((denied.unwrap_err().raw_os_error(), tries), (Some(5), 1));
        assert!(began.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn patience_ends_and_other_errors_are_said_at_once() {
        let mut tries = 0;
        let denied = patient(Instant::now() + Duration::from_millis(60), || -> std::io::Result<()> {
            tries += 1;
            Err(std::io::Error::from_raw_os_error(32))
        });
        assert_eq!(denied.unwrap_err().raw_os_error(), Some(32));
        assert!(tries > 2);
        let mut tries = 0;
        let full = patient(Instant::now() + PATIENCE, || -> std::io::Result<()> {
            tries += 1;
            Err(std::io::Error::from_raw_os_error(112))
        });
        assert_eq!((full.unwrap_err().raw_os_error(), tries), (Some(112), 1));
    }

    #[test]
    fn saves_beside_the_title_return_at_once_and_keep_their_order() {
        let root = root("beside");
        let busy = its_turn();
        let mut blocks: Vec<Box<AsyncBlock>> = (0..6).map(|_| Box::new(unsafe { std::mem::zeroed() })).collect();
        for (i, block) in blocks.iter_mut().enumerate() {
            let update = update(&root, &format!("save {i}"));
            let hr = beside(true, &mut **block, (&raw const SUBMIT).cast(), move || outcome(update.save(true)));
            assert_eq!(hr, S_OK);
        }
        assert_eq!(status(&mut blocks[0], false), xasync::E_PENDING);
        assert!(!settle_within(Duration::from_millis(20)), "they are still to be written");
        let reader = {
            let root = root.clone();
            std::thread::spawn(move || read(&slot(&root), None).unwrap()[0].1.clone())
        };
        std::thread::sleep(Duration::from_millis(20));
        drop(busy);
        for block in &mut blocks {
            assert_eq!(status(block, true), S_OK);
        }
        assert_eq!(reader.join().unwrap(), b"save 5");
        assert!(settle_within(Duration::from_secs(5)));
        assert!(container_dir(&root, "slot").join("v6").is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_ticket_given_up_holds_nobody() {
        let (first, second) = (Ticket::take(), Ticket::take());
        drop(first);
        second.turn();
        drop(second);
        drop(saves_lock());
    }

    #[test]
    fn a_half_written_save_is_never_taken() {
        let whole = manifest("slot", "", &["a"]);
        let cut: [&[(&str, &[u8])]; 5] =
            [&[], &[("0", b"")], &[("0", b"tw")], &[("0", b"two"), (MANIFEST, &whole[..5])], &[("0", b"two"), (MANIFEST, &whole)]];
        for (i, files) in cut.iter().enumerate() {
            let root = root("half");
            let dir = container_dir(&root, "slot");
            assert_eq!(update(&root, "one").submit(), S_OK);
            let write = |staged: &str| {
                std::fs::create_dir_all(dir.join(staged)).unwrap();
                for (file, bytes) in *files {
                    std::fs::write(dir.join(staged).join(file), bytes).unwrap();
                }
            };
            write("v2.new");
            assert_eq!(read(&slot(&root), None).unwrap()[0].1, b"one", "{i}");
            if i < 4 {
                write("v2");
                assert_eq!(read(&slot(&root), None).unwrap()[0].1, b"one", "{i}");
            }
            write("v2.new");
            assert_eq!(update(&root, "three").submit(), S_OK);
            assert_eq!(read(&slot(&root), None).unwrap()[0].1, b"three", "{i}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_end_waits_for_the_last_save() {
        let root = root("end");
        let busy = its_turn();
        let mut blocks: Vec<Box<AsyncBlock>> = (0..3).map(|_| Box::new(unsafe { std::mem::zeroed() })).collect();
        for (i, block) in blocks.iter_mut().enumerate() {
            let update = update(&root, &format!("{i}").repeat(4 << 20));
            assert_eq!(beside(true, &mut **block, (&raw const SUBMIT).cast(), move || outcome(update.save(true))), S_OK);
        }
        let last = std::thread::spawn({
            let root = root.clone();
            move || {
                let written = settle_within(Duration::from_secs(60));
                (written, container_dir(&root, "slot").join("v3").is_dir())
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!last.is_finished());
        drop(busy);
        assert_eq!(last.join().unwrap(), (true, true));
        assert_eq!(read(&slot(&root), None).unwrap()[0].1, "2".repeat(4 << 20).as_bytes());
        for block in &mut blocks {
            assert_eq!(status(block, true), S_OK);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    const CHILD: &str = "LEILA_TEST_SAVES_IN";

    #[test]
    fn saver() {
        let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else { return };
        for n in 0..10_000 {
            let update = update(&root, &char::from(b'a' + (n % 26) as u8).to_string().repeat(1 << 20));
            let mut block: Box<AsyncBlock> = Box::new(unsafe { std::mem::zeroed() });
            assert_eq!(beside(true, &mut *block, (&raw const SUBMIT).cast(), move || outcome(update.save(true))), S_OK);
            assert_eq!(status(&mut block, true), S_OK);
            if n == 0 {
                println!("saving");
            }
        }
    }

    #[test]
    fn a_game_ended_by_force_leaves_a_whole_save() {
        use std::io::BufRead as _;
        let root = root("killed");
        for turn in 0..8 {
            let mut game = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "modules::xgamesave::beside_tests::saver", "--nocapture"])
                .env(CHILD, &root)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines = std::io::BufReader::new(game.stdout.take().unwrap()).lines();
            assert!(lines.any(|line| line.unwrap().contains("saving")));
            std::thread::sleep(Duration::from_millis(17 * turn + 3));
            game.kill().unwrap();
            game.wait().unwrap();
            let blob = read(&slot(&root), None).unwrap().remove(0).1;
            assert!(blob.len() == 1 << 20 && blob.iter().all(|b| *b == blob[0]), "turn {turn}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
