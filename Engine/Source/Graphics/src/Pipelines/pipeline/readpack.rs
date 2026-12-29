use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FILE: &str = "hold-pack-v1.bin";
const MAGIC: &[u8; 8] = b"LEILAPK1";
const MAX_BYTES: usize = 768 << 20;

pub(crate) enum Served {
    #[cfg(windows)]
    Packed(Arc<MappedPack>, usize, usize),
    Owned(Arc<[u8]>),
}

impl Clone for Served {
    fn clone(&self) -> Self {
        match self {
            #[cfg(windows)]
            Self::Packed(pack, at, len) => Self::Packed(pack.clone(), *at, *len),
            Self::Owned(bytes) => Self::Owned(bytes.clone()),
        }
    }
}

impl Deref for Served {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            #[cfg(windows)]
            Self::Packed(pack, at, len) => &pack.bytes()[*at..*at + *len],
            Self::Owned(bytes) => bytes,
        }
    }
}

#[cfg(windows)]
pub(crate) struct MappedPack {
    mapping: windows_sys::Win32::Foundation::HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

#[cfg(windows)]
unsafe impl Send for MappedPack {}
#[cfg(windows)]
unsafe impl Sync for MappedPack {}

#[cfg(windows)]
impl MappedPack {
    unsafe fn new(file: &std::fs::File, len: usize) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
        };
        let max = u64::try_from(len).unwrap_or(u64::MAX);
        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle().cast(),
                std::ptr::null(),
                PAGE_READONLY,
                (max >> 32) as u32,
                max as u32,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            unsafe { CloseHandle(mapping) };
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { mapping, view, len })
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.view.Value.cast::<u8>(), self.len) }
    }
}

#[cfg(windows)]
impl Drop for MappedPack {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.mapping);
        }
    }
}

pub(crate) fn bulk() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(all(windows, target_pointer_width = "64"))
        && super::catalog::mmap_enabled()
        && std::env::var("LEILA_HOLD_PACK_FULL").as_deref() == Ok("1"))
}

fn keep_pack() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_HOLD_PACK_KEEP"))
}

struct State {
    full: bool,
    invalidated: bool,
    added: usize,
    path: PathBuf,
    served: HashMap<PathBuf, Served>,
    kept: HashMap<PathBuf, Served>,
    kept_bytes: usize,
    answered: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WRITING: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn parse_index(bytes: &[u8]) -> Option<Vec<(PathBuf, usize, usize)>> {
    if !bytes.starts_with(MAGIC) {
        return None;
    }
    let mut pos = MAGIC.len();
    let read_u32 = |pos: &mut usize| -> Option<u32> {
        let end = pos.checked_add(4)?;
        let value = u32::from_le_bytes(bytes.get(*pos..end)?.try_into().ok()?);
        *pos = end;
        Some(value)
    };
    let count = read_u32(&mut pos)? as usize;
    if count > (bytes.len() - pos) / 8 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let namelen = read_u32(&mut pos)? as usize;
        let name_end = pos.checked_add(namelen)?;
        let name = std::str::from_utf8(bytes.get(pos..name_end)?).ok()?;
        pos = name_end;
        let len = read_u32(&mut pos)? as usize;
        let at = pos;
        let end = pos.checked_add(len)?;
        bytes.get(at..end)?;
        pos = end;
        out.push((PathBuf::from(name), at, len));
    }
    Some(out)
}

fn served_from_path(path: &Path, mmap: bool) -> (HashMap<PathBuf, Served>, bool) {
    #[cfg(windows)]
    if mmap {
        if let Some(found) = served_mapped(path) {
            return found;
        }
    }
    let _ = mmap;
    let Ok(bytes) = std::fs::read(path) else {
        return (HashMap::new(), false);
    };
    let Some(index) = parse_index(&bytes) else {
        return (HashMap::new(), false);
    };
    let served = index
        .into_iter()
        .map(|(name, at, len)| (name, Served::Owned(Arc::from(&bytes[at..at + len]))))
        .collect();
    (served, false)
}

#[cfg(windows)]
fn served_mapped(path: &Path) -> Option<(HashMap<PathBuf, Served>, bool)> {
    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if len == 0 {
        return Some((HashMap::new(), false));
    }
    let pack = unsafe { MappedPack::new(&file, len) }.ok()?;
    let Some(index) = parse_index(pack.bytes()) else {
        return Some((HashMap::new(), false));
    };
    let pack = Arc::new(pack);
    let served = index
        .into_iter()
        .map(|(name, at, len)| (name, Served::Packed(pack.clone(), at, len)))
        .collect();
    Some((served, true))
}

pub(crate) fn load(dir: &Path) {
    let full = bulk();
    let path = dir.join(if full { "hold-full-v1.bin" } else { FILE });
    let began = Instant::now();
    #[cfg(windows)]
    let loaded = full.then(|| {
        let source = if path.exists() { path.clone() } else { dir.join(FILE) };
        if let Ok(mut f) = std::fs::File::open(&source) {
            use std::io::Read;
            let mut buf = vec![0u8; 2 << 20];
            while let Ok(n) = f.read(&mut buf) {
                if n == 0 { break; }
            }
        }
        served_mapped(&source).unwrap_or_default()
    });
    #[cfg(not(windows))]
    let loaded = None;
    let (served, mapped) = loaded.unwrap_or_else(|| served_from_path(&path, super::catalog::mmap_enabled()));
    let mb = served.values().map(|b| b.len()).sum::<usize>() as f64 / 1e6;
    tracing::info!(
        entries = served.len(),
        mapped,
        mb = format_args!("{mb:.0}"),
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the files the last hold read, read in one go"
    );
    *state() = Some(State { full, invalidated: false, added: 0, path, served, kept: HashMap::new(), kept_bytes: 0, answered: 0 });
}

pub(crate) fn get(path: &Path) -> Option<Served> {
    let mut guard = state();
    let s = guard.as_mut()?;
    let bytes = s.served.get(path)?.clone();
    s.answered += 1;
    keep(s, path, bytes.clone());
    Some(bytes)
}

pub(crate) fn note(path: &Path, bytes: &[u8]) {
    if let Some(s) = state().as_mut()
        && bytes.len() <= s.room() && !s.kept.contains_key(path)
    {
        s.added += 1;
        keep(s, path, Served::Owned(Arc::from(bytes)));
    }
}

impl State {
    fn room(&self) -> usize {
        let cap = if self.full { 4096u64 << 20 } else { MAX_BYTES as u64 };
        (cap as usize).saturating_sub(self.kept_bytes)
    }

    fn reusable(&self) -> bool {
        self.full && !self.invalidated && self.answered > 0 && self.added <= self.served.len() / 100
    }

    fn stands(&self) -> bool {
        let same = self.kept.len().saturating_sub(self.added);
        let changed = self.added + self.served.len().saturating_sub(same);
        !self.full && !self.invalidated && same > 0 && changed <= self.served.len() / 20
    }
}

fn keep(s: &mut State, path: &Path, bytes: Served) {
    let len = bytes.len();
    if len <= s.room() && !s.kept.contains_key(path) {
        s.kept_bytes += len;
        s.kept.insert(path.to_path_buf(), bytes);
    }
}

pub(crate) fn forget(path: &Path) {
    if let Some(s) = state().as_mut() {
        s.invalidated |= s.served.remove(path).is_some();
        if let Some(b) = s.kept.remove(path) {
            s.kept_bytes -= b.len();
        }
    }
}

fn write_pack(path: &Path, kept: &HashMap<PathBuf, Served>) -> std::io::Result<usize> {
    use std::io::Write;
    fn put(file: &mut impl Write, written: &mut usize, bytes: &[u8]) -> std::io::Result<()> {
        file.write_all(bytes)?;
        *written += bytes.len();
        Ok(())
    }
    let mut entries: Vec<_> = kept.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let file = std::fs::File::create(path)?;
    let mut file = if bulk() {
        std::io::BufWriter::with_capacity(1 << 20, file)
    } else {
        std::io::BufWriter::new(file)
    };
    let mut written = 0usize;
    put(&mut file, &mut written, MAGIC)?;
    put(&mut file, &mut written, &(entries.len() as u32).to_le_bytes())?;
    for (path, bytes) in &entries {
        let name = path.as_os_str().as_encoded_bytes();
        put(&mut file, &mut written, &(name.len() as u32).to_le_bytes())?;
        put(&mut file, &mut written, name)?;
        put(&mut file, &mut written, &(bytes.len() as u32).to_le_bytes())?;
        put(&mut file, &mut written, bytes)?;
    }
    file.flush()?;
    Ok(written)
}

fn replace_with(tmp: &Path, path: &Path) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 50 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => return Err(e),
        }
    }
}

pub(crate) fn finish() {
    let Some(s) = state().take() else { return };
    if s.reusable() {
        tracing::info!(answered_from_it = s.answered, added = s.added, "pipelines: reusing the full hold pack");
        return;
    }
    let (answered, kept_count) = (s.answered, s.kept.len());
    if keep_pack() && s.stands() {
        tracing::info!(
            answered_from_it = answered,
            added = s.added,
            unused = (s.served.len() + s.added).saturating_sub(kept_count),
            "pipelines: the pack of the last hold stands, not written again (LEILA_HOLD_PACK_KEEP)"
        );
        return;
    }
    let path = s.path.clone();
    let spawned = std::thread::Builder::new().name("leila-hold-pack".into()).spawn(move || {
        let began = Instant::now();
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let written = match write_pack(&tmp, &s.kept) {
            Ok(bytes) => {
                drop(s);
                replace_with(&tmp, &path).map(|()| bytes)
            }
            Err(e) => {
                drop(s);
                Err(e)
            }
        };
        match written {
            Ok(bytes) => tracing::info!(
                answered_from_it = answered,
                kept = kept_count,
                mb = format_args!("{:.0}", bytes as f64 / 1e6),
                ms = began.elapsed().as_millis() as u64,
                "pipelines: the files this hold read, kept in one file for the next start"
            ),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                tracing::warn!(error = %e, "pipelines: the files this hold read are not kept in one file");
            }
        }
    });
    match spawned {
        Ok(handle) => *WRITING.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle),
        Err(e) => tracing::warn!(error = %e, "pipelines: no thread to keep the hold's files"),
    }
}

pub(crate) fn wait() {
    if let Some(handle) = WRITING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = handle.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_pack(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("leila-readpack-{}-{name}", std::process::id()))
    }

    #[test]
    fn a_pack_that_hardly_changes_stands() {
        let entry = |i: usize| (PathBuf::from(i.to_string()), Served::Owned(Arc::from(&b"x"[..])));
        let state = |served: usize, used: usize, added: usize| State {
            full: false,
            invalidated: false,
            added,
            path: PathBuf::new(),
            served: (0..served).map(entry).collect(),
            kept: (0..used).chain(1_000_000..1_000_000 + added).map(entry).collect(),
            kept_bytes: 0,
            answered: used as u64,
        };
        assert!(state(1000, 1000, 0).stands() && state(1000, 980, 30).stands());
        assert!(!state(1000, 980, 31).stands() && !state(1000, 900, 0).stands());
        assert!(!state(0, 0, 0).stands() && !state(0, 0, 5).stands());
        assert!(!State { invalidated: true, ..state(1000, 1000, 0) }.stands());
        assert!(!State { full: true, ..state(1000, 1000, 0) }.stands());
    }

    #[cfg(windows)]
    #[test]
    fn hold_pack_replays_the_same_files_across_two_holds() {
        let dir = temp_pack("two-holds");
        std::fs::create_dir(&dir).unwrap();
        let one = dir.join("one/blob");
        let two = dir.join("two/blob");
        let original = dir.join(FILE);
        let seed = HashMap::from([(one.clone(), Served::Owned(Arc::from(&b"one"[..])))]);
        write_pack(&original, &seed).unwrap();
        load(&dir);
        assert_eq!(&*get(&one).unwrap(), b"one");
        assert!(get(&two).is_none());
        note(&two, b"two");
        finish();
        wait();
        if bulk() {
            assert!(dir.join("hold-full-v1.bin").is_file());
            assert_eq!(served_from_path(&original, false).0.len(), 1);
        }
        load(&dir);
        assert_eq!(&*get(&one).unwrap(), b"one");
        assert_eq!(&*get(&two).unwrap(), b"two");
        forget(&one);
        finish();
        wait();
        let output = dir.join(if bulk() { "hold-full-v1.bin" } else { FILE });
        let (files, _) = served_from_path(&output, false);
        assert!(!files.contains_key(&one));
        assert_eq!(&*files[&two], b"two");
        std::fs::remove_file(output).unwrap();
        if bulk() { std::fs::remove_file(original).unwrap(); }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn full_pack_keeps_scoped_paths_and_refreshes_on_refusal() {
        let path = PathBuf::from("scope-one/blob");
        let bytes = Served::Owned(Arc::from(&b"entry"[..]));
        let mut s = State {
            full: true, invalidated: false, added: 0, path: PathBuf::new(),
            served: HashMap::from([(path.clone(), bytes.clone())]),
            kept: HashMap::new(), kept_bytes: MAX_BYTES, answered: 1,
        };
        assert!(s.reusable());
        assert!(!s.served.contains_key(Path::new("scope-two/blob")));
        keep(&mut s, &path, bytes);
        assert_eq!(s.kept_bytes, MAX_BYTES + 5);
        s.invalidated = true;
        assert!(!s.reusable());
        s.invalidated = false;
        s.added = 1;
        assert!(!s.reusable());
        s.full = false;
        assert_eq!(s.room(), 0);
    }

    #[test]
    fn a_pack_reads_back_what_it_kept_and_a_torn_one_reads_as_none() {
        let mut kept = HashMap::new();
        kept.insert(PathBuf::from("C:/c/pipelines/blobs-x/ab/cdef"), Served::Owned(Arc::from(&b"blob bytes"[..])));
        kept.insert(PathBuf::from("C:/c/shaders/01/2345"), Served::Owned(Arc::from(&b"VSH1 shader"[..])));
        let path = temp_pack("roundtrip");
        let bytes = write_pack(&path, &kept).unwrap();
        assert_eq!(std::fs::read(&path).unwrap().len(), bytes);
        for mmap in [false, true] {
            let (served, _) = served_from_path(&path, mmap);
            assert_eq!(served.len(), 2);
            assert_eq!(&*served[&PathBuf::from("C:/c/pipelines/blobs-x/ab/cdef")], &b"blob bytes"[..]);
            assert_eq!(&*served[&PathBuf::from("C:/c/shaders/01/2345")], &b"VSH1 shader"[..]);
        }
        let all = std::fs::read(&path).unwrap();
        std::fs::write(&path, &all[..all.len() - 1]).unwrap();
        for mmap in [false, true] {
            assert!(served_from_path(&path, mmap).0.is_empty());
        }
        std::fs::write(&path, b"other").unwrap();
        for mmap in [false, true] {
            assert!(served_from_path(&path, mmap).0.is_empty());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn the_mapped_pack_serves_the_same_bytes_without_a_private_copy() {
        let mut kept = HashMap::new();
        kept.insert(PathBuf::from("C:/c/a"), Served::Owned(Arc::from(&b"first entry bytes"[..])));
        kept.insert(PathBuf::from("C:/c/b"), Served::Owned(Arc::from(&b"second entry"[..])));
        let path = temp_pack("mapped");
        write_pack(&path, &kept).unwrap();
        let (served, mapped) = served_from_path(&path, true);
        assert!(mapped, "the pack should be mapped on Windows");
        assert_eq!(served.len(), 2);
        for (name, want) in [("C:/c/a", &b"first entry bytes"[..]), ("C:/c/b", &b"second entry"[..])] {
            let entry = &served[&PathBuf::from(name)];
            assert!(matches!(entry, Served::Packed(..)));
            assert_eq!(&**entry, want);
        }
        let _ = std::fs::remove_file(&path);
    }
}
