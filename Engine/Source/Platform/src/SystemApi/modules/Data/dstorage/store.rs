use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::os::windows::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};

use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

pub(crate) fn check() -> bool {
    static CHECK: OnceLock<bool> = OnceLock::new();
    cfg!(feature = "diagnostics")
        && *CHECK.get_or_init(|| std::env::var_os("LEILA_DSTORAGE_CACHE_CHECK").is_some_and(|v| v == "1"))
}

const MAGIC: &[u8; 16] = b"leila dstorage\0\0";
const HEADER: u64 = 48;
const KEY: usize = 48;
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LDSR");
const RECORD_HEAD: usize = 4 + 4 + KEY;
const QUEUE_BYTES: u64 = 256 << 20;
const DEFAULT_CAP_GB: u64 = 256;
const SCRATCH_RETAIN_CAP: usize = 8 << 20;
const WRITE_MERGE_MAX: usize = 16 << 10;
const INDEX_CHUNK_RECORDS: usize = 910;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(OFF);
static WRITING: AtomicBool = AtomicBool::new(true);
static FULL: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicU64 = AtomicU64::new(0);

static HITS: AtomicU64 = AtomicU64::new(0);
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static BAD: AtomicU64 = AtomicU64::new(0);
static MEMORY: AtomicU64 = AtomicU64::new(0);
static UNREADY: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_FILE: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static OVER_CAP: AtomicU64 = AtomicU64::new(0);
static CHECKED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

const SHARD_BITS: u32 = 4;
const INDEX_SHARDS: usize = 1 << SHARD_BITS;
type IndexMap = HashMap<Key, Loc, BuildHasherDefault<KeyHasher>>;

struct Store {
    data: PathBuf,
    cap: u64,
    index: [RwLock<IndexMap>; INDEX_SHARDS],
    entries: AtomicU64,
    queue: Mutex<VecDeque<Entry>>,
    wake: Condvar,
}

impl Store {
    fn new(dir: &Path, cap: u64) -> Self {
        Self {
            data: dir.join("data.bin"),
            cap,
            index: std::array::from_fn(|_| RwLock::new(IndexMap::default())),
            entries: AtomicU64::new(0),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    }

    fn shard(&self, key: &Key) -> &RwLock<IndexMap> {
        &self.index[key.shard()]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        (RECORD_HEAD + self.path_len as usize + self.len as usize) as u64
    }
}

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Kept,
}

static STORE: OnceLock<Store> = OnceLock::new();

const KEEP_FREE: u64 = 2 << 30;

fn free_bytes(dir: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let _ = std::fs::create_dir_all(dir);
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    if ok == 0 { u64::MAX } else { free }
}

fn parse_cap_bytes(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CAP_GB)
        .saturating_mul(1 << 30)
}

fn stop_writing_with(store: &Store, writing: &AtomicBool) {
    let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
    writing.store(false, Release);
    queue.clear();
}

fn fail_open_with(store: &Store, state: &AtomicU8, writing: &AtomicBool) {
    state.store(FAILED, Release);
    stop_writing_with(store, writing);
}

fn enqueue_entry(store: &Store, writing: &AtomicBool, entry: Entry) -> bool {
    let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
    if !writing.load(Acquire) {
        return false;
    }
    let was_empty = queue.is_empty();
    queue.push_back(entry);
    drop(queue);
    if was_empty {
        store.wake.notify_one();
    }
    true
}

fn parse_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_enabled(std::env::var("LEILA_DSTORAGE_STORE").ok().as_deref()))
}

pub(crate) fn store_opens(slow: Option<bool>, slow_store: bool) -> bool {
    !(slow_store && slow == Some(true))
}

pub(crate) fn open(dir: PathBuf) {
    if !enabled() {
        WRITING.store(false, Release);
        tracing::info!("dstorage store: off (LEILA_DSTORAGE_STORE)");
        return;
    }
    if leila_core::switch::on("LEILA_DSTORAGE_SLOW_STORE") && !store_opens(super::path_slow(&dir), true) {
        tracing::info!(
            dir = %dir.display(),
            "dstorage store: off (LEILA_DSTORAGE_SLOW_STORE: the cache folder is on a seek-penalty or SATA drive)"
        );
        return;
    }
    let cap = parse_cap_bytes(std::env::var("LEILA_DSTORAGE_CACHE_GB").ok().as_deref());
    let held = std::fs::metadata(dir.join("data.bin")).map_or(0, |m| m.len());
    let cap = cap.min(held.saturating_add(free_bytes(&dir).saturating_sub(KEEP_FREE)));
    let store = Store::new(&dir, cap);
    if STORE.set(store).is_err() {
        return;
    }
    STATE.store(LOADING, Release);
    let started = std::thread::Builder::new()
        .name("dstorage store".into())
        .spawn(move || {
            let Some(store) = STORE.get() else { return };
            match load(store, &dir) {
                Ok(files) => {
                    STATE.store(READY, Release);
                    write(store, files);
                }
                Err(error) => {
                    fail_open_with(store, &STATE, &WRITING);
                    tracing::warn!(dir = %dir.display(), %error, "dstorage store: cannot be opened; nothing is stored or served");
                }
            }
        });
    if started.is_err() {
        if let Some(store) = STORE.get() {
            fail_open_with(store, &STATE, &WRITING);
        } else {
            STATE.store(FAILED, Release);
            WRITING.store(false, Release);
        }
    }
}

const IDENTITY: [[u8; 32]; 2] = [
    [
        0xa2, 0x99, 0x2c, 0xac, 0xb9, 0x69, 0x78, 0x03, 0xa5, 0xcc, 0x85, 0x2b, 0x69, 0xaa, 0x3a, 0x12,
        0xda, 0xf8, 0x2a, 0xfc, 0x27, 0x89, 0xc9, 0x1c, 0x64, 0xa8, 0x7a, 0xda, 0x5a, 0x56, 0xfc, 0x99,
    ],
    [
        0x55, 0x1a, 0x8a, 0xd5, 0x33, 0xb8, 0x35, 0xf0, 0x7c, 0xd3, 0x07, 0x5e, 0xe2, 0x7b, 0x9b, 0x6f,
        0x44, 0xcf, 0x78, 0x19, 0xa1, 0x69, 0x9c, 0x2f, 0xd5, 0xf7, 0x16, 0x93, 0xb0, 0x73, 0x7f, 0xe1,
    ],
];

fn identity() -> [u8; 32] {
    IDENTITY[usize::from(leila_formats::bcpack::old_bc7_reading())]
}

struct Files {
    data: std::fs::File,
    index: std::fs::File,
    data_end: u64,
    index_end: u64,
}

fn read_all_at(file: &std::fs::File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn write_all_at(file: &std::fs::File, mut bytes: &[u8], mut at: u64) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match file.seek_write(bytes, at)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => {
                bytes = &bytes[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn load(store: &Store, dir: &Path) -> std::io::Result<Files> {
    let open = |name: &str| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(name))
    };
    let (data, index) = (open("data.bin")?, open("index.bin")?);
    let mut header = [0u8; HEADER as usize];
    header[..16].copy_from_slice(MAGIC);
    header[16..].copy_from_slice(&identity());
    let ours = |file: &std::fs::File| {
        let mut found = [0u8; HEADER as usize];
        read_all_at(file, &mut found, 0).is_ok() && found == header
    };
    if !(ours(&data) && ours(&index)) {
        let had = data.metadata()?.len();
        data.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&data, &header, 0)?;
        write_all_at(&index, &header, 0)?;
        tracing::info!(
            dir = %dir.display(),
            emptied_mb = had >> 20,
            "dstorage store: new (another decoder, format or none before)"
        );
        return Ok(Files {
            data,
            index,
            data_end: HEADER,
            index_end: HEADER,
        });
    }
    let data_len = data.metadata()?.len();
    let index_len = index.metadata()?.len();
    let whole = (index_len - HEADER) as usize / INDEX_RECORD;
    let mut maps: [IndexMap; INDEX_SHARDS] = std::array::from_fn(|_| {
        IndexMap::with_capacity_and_hasher(whole / INDEX_SHARDS, Default::default())
    });
    let (mut data_end, mut bad) = (HEADER, 0u64);
    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(whole.max(1)) * INDEX_RECORD];
    let mut remaining = whole;
    let mut at = HEADER;
    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let bytes = take * INDEX_RECORD;
        read_all_at(&index, &mut chunk[..bytes], at)?;
        for record in chunk[..bytes].chunks_exact(INDEX_RECORD) {
            let word = |off: usize| u32::from_le_bytes(record[off..off + 4].try_into().unwrap_or_default());
            let own = word(INDEX_RECORD - 4);
            let loc = Loc {
                offset: u64::from_le_bytes(record[KEY..KEY + 8].try_into().unwrap_or_default()),
                path_len: word(KEY + 8),
                len: word(KEY + 12),
                crc: word(KEY + 16),
            };
            if zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]) != own
                || loc.offset < HEADER
                || loc.offset.saturating_add(loc.record_len()) > data_len
            {
                bad += 1;
                continue;
            }
            let key = Key(record[..KEY].try_into().unwrap_or([0; KEY]));
            maps[key.shard()].insert(key, loc);
            data_end = data_end.max(loc.offset + loc.record_len());
        }
        remaining -= take;
        at += bytes as u64;
    }
    let index_end = HEADER + (whole * INDEX_RECORD) as u64;
    if index_len > index_end {
        index.set_len(index_end)?;
    }
    if data_len > data_end {
        data.set_len(data_end)?;
    }
    let entries: usize = maps.iter().map(IndexMap::len).sum();
    store.entries.store(entries as u64, Relaxed);
    DATA_END.store(data_end, Relaxed);
    tracing::info!(
        dir = %dir.display(),
        entries,
        mb = data_end >> 20,
        cap_gb = store.cap >> 30,
        bad_records = bad,
        torn_index_bytes = index_len - index_end,
        unindexed_data_bytes = data_len - data_end,
        "dstorage store: read"
    );
    for (shard, map) in store.index.iter().zip(maps) {
        *shard.write().unwrap_or_else(|e| e.into_inner()) = map;
    }
    Ok(Files {
        data,
        index,
        data_end,
        index_end,
    })
}

enum WriteOutcome {
    Stored,
    Duplicate,
    OverCap,
    Oversized,
}

fn append_entry(
    store: &Store,
    files: &mut Files,
    entry: &Entry,
    write_buf: &mut Vec<u8>,
) -> std::io::Result<WriteOutcome> {
    let shard = store.shard(&entry.key);
    if shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&entry.key)
    {
        return Ok(WriteOutcome::Duplicate);
    }
    let bytes = &entry.bytes.0;
    let (Ok(path_len), Ok(len)) = (u32::try_from(entry.path.len()), u32::try_from(bytes.len())) else {
        return Ok(WriteOutcome::Oversized);
    };
    let loc = Loc {
        offset: files.data_end,
        path_len,
        len,
        crc: zlib_rs::crc32::crc32(0, bytes),
    };
    if files.data_end.saturating_add(loc.record_len()) > store.cap {
        return Ok(WriteOutcome::OverCap);
    }
    let head_len = RECORD_HEAD + entry.path.len();
    let merge = bytes.len() <= WRITE_MERGE_MAX;
    write_buf.clear();
    write_buf.reserve(if merge { head_len + bytes.len() } else { head_len });
    write_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
    write_buf.extend_from_slice(&loc.path_len.to_le_bytes());
    write_buf.extend_from_slice(&entry.key.0);
    write_buf.extend_from_slice(entry.path.as_bytes());
    if merge {
        write_buf.extend_from_slice(bytes);
    }
    let mut record = [0u8; INDEX_RECORD];
    record[..KEY].copy_from_slice(&entry.key.0);
    record[KEY..KEY + 8].copy_from_slice(&loc.offset.to_le_bytes());
    record[KEY + 8..KEY + 12].copy_from_slice(&loc.path_len.to_le_bytes());
    record[KEY + 12..KEY + 16].copy_from_slice(&loc.len.to_le_bytes());
    record[KEY + 16..KEY + 20].copy_from_slice(&loc.crc.to_le_bytes());
    let own = zlib_rs::crc32::crc32(0, &record[..INDEX_RECORD - 4]);
    record[INDEX_RECORD - 4..].copy_from_slice(&own.to_le_bytes());

    if merge {
        write_all_at(&files.data, write_buf, loc.offset)?;
    } else {
        write_all_at(&files.data, write_buf, loc.offset)?;
        write_all_at(&files.data, bytes, loc.offset + head_len as u64)?;
    }
    write_all_at(&files.index, &record, files.index_end)?;
    if write_buf.capacity() > SCRATCH_RETAIN_CAP {
        *write_buf = Vec::new();
    }
    files.data_end += loc.record_len();
    files.index_end += INDEX_RECORD as u64;
    {
        let mut index = shard.write().unwrap_or_else(|e| e.into_inner());
        if index.insert(entry.key, loc).is_none() {
            store.entries.fetch_add(1, Relaxed);
        }
    }
    STORED.fetch_add(1, Relaxed);
    STORED_BYTES.fetch_add(u64::from(loc.len), Relaxed);
    DATA_END.store(files.data_end, Relaxed);
    Ok(WriteOutcome::Stored)
}

fn write(store: &Store, mut files: Files) {
    let mut write_buf = Vec::new();
    loop {
        let entry = {
            let mut queue = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if !WRITING.load(Acquire) {
                    queue.clear();
                    return;
                }
                match queue.pop_front() {
                    Some(entry) => break entry,
                    None => queue = store.wake.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        match append_entry(store, &mut files, &entry, &mut write_buf) {
            Ok(WriteOutcome::Stored) => {}
            Ok(WriteOutcome::Duplicate) => {
                DUPLICATES.fetch_add(1, Relaxed);
            }
            Ok(WriteOutcome::OverCap) => {
                if !FULL.swap(true, Relaxed) {
                    tracing::debug!(
                        cap_gb = store.cap >> 30,
                        "dstorage store: full (LEILA_DSTORAGE_CACHE_GB); nothing more is stored"
                    );
                }
                OVER_CAP.fetch_add(1, Relaxed);
            }
            Ok(WriteOutcome::Oversized) => {
                DROPPED.fetch_add(1, Relaxed);
            }
            Err(error) => {
                tracing::warn!(%error, "dstorage store: a write failed; nothing more is stored in this run");
                stop_writing_with(store, &WRITING);
                return;
            }
        }
    }
}

pub(crate) struct FileId {
    path: Box<str>,
    path_hash: u64,
    size: u64,
    time: u64,
}

impl FileId {
    pub(crate) fn of(path: &str, file: &std::fs::File) -> Option<FileId> {
        let meta = file.metadata().ok()?;
        let path: Box<str> = path.to_lowercase().into();
        Some(FileId {
            path_hash: fnv(path.as_bytes()),
            path,
            size: meta.file_size(),
            time: meta.last_write_time(),
        })
    }

    pub(super) fn leaf(&self) -> &str {
        self.path.rsplit(['\\', '/']).next().unwrap_or_default()
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.chunks_exact(8) {
            state.write_u64(u64::from_le_bytes(chunk.try_into().unwrap_or_default()));
        }
    }
}

impl Key {
    fn shard(&self) -> usize {
        let path = u64::from_le_bytes(self.0[..8].try_into().unwrap());
        let offset = u64::from_le_bytes(self.0[24..32].try_into().unwrap());
        let hash = (path ^ offset).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (hash >> (64 - SHARD_BITS)) as usize
    }

    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }
}

pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    if request.options & BCPACK == 0 {
        return None;
    }
    match STATE.load(Acquire) {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        MEMORY.fetch_add(1, Relaxed);
        return None;
    }
    let Some(file) = file else {
        UNKNOWN_FILE.fetch_add(1, Relaxed);
        return None;
    };
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

struct Reader {
    open: Option<(PathBuf, std::fs::File)>,
    scratch: Vec<u8>,
}

impl Reader {
    const fn new() -> Self {
        Self {
            open: None,
            scratch: Vec::new(),
        }
    }

    fn file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        let matches = self.open.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
            self.open = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .open(path)
                .ok()
                .map(|file| (path.to_path_buf(), file));
        }
        self.open.as_ref().map(|(_, file)| file)
    }

    fn return_scratch(&mut self, buf: Vec<u8>) {
        if buf.capacity() <= SCRATCH_RETAIN_CAP && buf.capacity() > self.scratch.capacity() {
            self.scratch = buf;
        }
    }
}

thread_local! {
    static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
}

pub(crate) struct Stored {
    record: Vec<u8>,
    start: usize,
    end: usize,
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.record[self.start..self.end]
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.record);
        if buf.capacity() <= SCRATCH_RETAIN_CAP && !buf.is_empty() {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut() {
                    reader.return_scratch(buf);
                }
            });
        }
    }
}

enum Unread {
    NoReader,
    Bad,
}

pub(crate) struct Kept(Vec<u8>);

impl Drop for Kept {
    fn drop(&mut self) {
        PENDING.fetch_sub(self.0.len() as u64, Relaxed);
    }
}

impl Wanted<'_> {
    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Acquire) != READY {
            UNREADY.fetch_add(1, Relaxed);
            return None;
        }
        let store = STORE.get()?;
        self.get_from(store)
    }

    fn get_from(&self, store: &Store) -> Option<Stored> {
        let shard = store.shard(&self.key);
        let Some(loc) = shard
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.key)
            .copied()
        else {
            MISSES.fetch_add(1, Relaxed);
            return None;
        };
        match self.read(store, loc) {
            Ok(stored) => {
                HITS.fetch_add(1, Relaxed);
                HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
                Some(stored)
            }
            Err(Unread::NoReader) => {
                UNREADY.fetch_add(1, Relaxed);
                None
            }
            Err(Unread::Bad) => {
                BAD.fetch_add(1, Relaxed);
                let mut index = shard.write().unwrap_or_else(|e| e.into_inner());
                if index.get(&self.key) == Some(&loc) {
                    index.remove(&self.key);
                    store.entries.fetch_sub(1, Relaxed);
                }
                None
            }
        }
    }

    fn read(&self, store: &Store, loc: Loc) -> Result<Stored, Unread> {
        let need = loc.record_len() as usize;
        let (mut record, read) = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut record = std::mem::take(&mut reader.scratch);
            let Some(file) = reader.file_for(&store.data) else {
                reader.return_scratch(record);
                return (Vec::new(), None);
            };
            if record.len() < need {
                record.resize(need, 0);
            }
            let ok = read_all_at(file, &mut record[..need], loc.offset).is_ok();
            (record, Some(ok))
        });
        let Some(read) = read else {
            return Err(Unread::NoReader);
        };
        let start = RECORD_HEAD + loc.path_len as usize;
        let slice = &record[..need];
        let ok = read
            && slice[..4] == RECORD_MAGIC.to_le_bytes()
            && slice[4..8] == loc.path_len.to_le_bytes()
            && slice[8..RECORD_HEAD] == self.key.0
            && slice[RECORD_HEAD..start] == *self.file.path.as_bytes()
            && zlib_rs::crc32::crc32(0, &slice[start..]) == loc.crc;
        if ok {
            Ok(Stored { record, start, end: need })
        } else {
            READER.with(|cell| cell.borrow_mut().return_scratch(std::mem::take(&mut record)));
            Err(Unread::Bad)
        }
    }

    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !WRITING.load(Acquire) || STATE.load(Acquire) == FAILED {
            return None;
        }
        if FULL.load(Relaxed) {
            OVER_CAP.fetch_add(1, Relaxed);
            return None;
        }
        let n = bytes.len() as u64;
        if PENDING.fetch_add(n, Relaxed) + n > QUEUE_BYTES {
            PENDING.fetch_sub(n, Relaxed);
            DROPPED.fetch_add(1, Relaxed);
            return None;
        }
        Some(Kept(bytes.to_vec()))
    }

    pub(crate) fn put(self, bytes: Kept) {
        let Some(store) = STORE.get() else { return };
        let entry = Entry {
            key: self.key,
            path: self.file.path.clone(),
            bytes,
        };
        let _ = enqueue_entry(store, &WRITING, entry);
    }

    pub(crate) fn checked(&self, request: &Request, stored: &[u8], decoded: Option<&[u8]>) {
        CHECKED.fetch_add(1, Relaxed);
        if decoded == Some(stored) {
            return;
        }
        let n = DIFFERENT.fetch_add(1, Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            let first = decoded.map(|d| d.iter().zip(stored).position(|(a, b)| a != b));
            tracing::warn!(
                mismatches = n,
                path = &*self.file.path,
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                options = format_args!("{:#x}", request.options),
                stored = stored.len(),
                decoded = ?decoded.map(<[u8]>::len),
                first_difference = ?first,
                "dstorage store: a stored result differs from its decode"
            );
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let take = |a: &AtomicU64| a.swap(0, Relaxed);
    let state = match STATE.load(Acquire) {
        OFF => "off",
        LOADING => "being read",
        READY if FULL.load(Relaxed) => "full",
        READY if !WRITING.load(Acquire) => "on, not writing",
        READY => "on",
        _ => "failed",
    };
    let mb = |b: u64| b as f64 / 1e6;
    tracing::debug!(
        "dstorage store ({state}): BCPack requests served {} ({:.1} MB), not found {}, bad entries {}, \
         not looked up: memory source {}, store not read yet {}, file not known {}; stored {} ({:.1} MB), \
         already stored {}, not stored: writer's queue full {}, over the cap {}; in the store {} entries, \
         {:.2} GB; checked {}, different {}",
        take(&HITS),
        mb(take(&HIT_BYTES)),
        take(&MISSES),
        take(&BAD),
        take(&MEMORY),
        take(&UNREADY),
        take(&UNKNOWN_FILE),
        take(&STORED),
        mb(take(&STORED_BYTES)),
        take(&DUPLICATES),
        take(&DROPPED),
        take(&OVER_CAP),
        STORE.get().map_or(0, |s| s.entries.load(Relaxed)),
        DATA_END.load(Relaxed) as f64 / 1e9,
        take(&CHECKED),
        take(&DIFFERENT),
    );
}

#[cfg(test)]
#[path = "../../../../../../Shader/tests/support/code.rs"]
mod code;

#[cfg(test)]
#[test]
fn a_change_of_the_decoder_is_decided() {
    let mut hash = blake3::Hasher::new();
    for text in [
        include_str!("../../../../../../Formats/src/bcpack.rs"),
        include_str!("../../../../../../Formats/src/bcpack/avx2.rs"),
        include_str!("../../../../../../Formats/src/bcpack/avx512.rs"),
        include_str!("../../../../../../Formats/src/bcpack/bc7_fast.rs"),
    ] {
        hash.update(code::code(text).as_bytes());
    }
    hash.update(include_bytes!("../../../../../../Formats/src/bcpack-tables.bin"));
    assert_eq!(hash.finalize().to_hex().as_str(), "97e65b343faa2f34493700dfd0517e8fb7ebc9125e5f65adc4e40bdfa2ecf57b");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decoded_store_closes_only_for_a_slow_drive_with_the_switch_on() {
        assert!(!store_opens(Some(true), true));
        assert!(store_opens(Some(false), true));
        assert!(store_opens(None, true));
        assert!(store_opens(Some(true), false));
        assert!(store_opens(None, false));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "leila-dstorage-store-{label}-{}-{stamp}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = READER.try_with(|cell| {
                if let Ok(mut reader) = cell.try_borrow_mut()
                    && reader.open.as_ref().is_some_and(|(p, _)| p.starts_with(&self.0))
                {
                    reader.open = None;
                }
            });
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fake_file(path: &str) -> FileId {
        let lower: Box<str> = path.to_lowercase().into();
        FileId {
            path_hash: fnv(lower.as_bytes()),
            path: lower,
            size: 123_456,
            time: 789_012,
        }
    }

    fn fake_key(file: &FileId, offset: u64, len: u32) -> Key {
        let req = Request {
            options: BCPACK,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: len,
            source: std::ptr::null(),
            offset,
            source_size: len / 2,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        Key::of(file, &req)
    }

    fn make_entry(file: &FileId, offset: u64, payload: Vec<u8>) -> Entry {
        let key = fake_key(file, offset, payload.len() as u32);
        PENDING.fetch_add(payload.len() as u64, Relaxed);
        Entry {
            key,
            path: file.path.clone(),
            bytes: Kept(payload),
        }
    }

    #[test]
    fn cap_parsing_saturates_without_overflow() {
        assert_eq!(parse_cap_bytes(None), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("0")), 0);
        assert_eq!(parse_cap_bytes(Some(" 64 ")), 64 << 30);
        assert_eq!(parse_cap_bytes(Some("not-a-number")), DEFAULT_CAP_GB << 30);
        assert_eq!(parse_cap_bytes(Some("18446744073709551615")), u64::MAX);
    }

    #[test]
    fn store_switch_defaults_on_and_accepts_off_words() {
        for value in [None, Some(""), Some("1"), Some("on"), Some(" 64 ")] {
            assert!(parse_enabled(value), "{value:?}");
        }
        for value in ["0", "off", "OFF", "false", "No", " 0 ", "0\r"] {
            assert!(!parse_enabled(Some(value)), "{value:?}");
        }
    }

    #[test]
    fn roundtrip_write_reload_and_read_small_and_large_entries() {
        let dir = TempDir::new("roundtrip");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load new store");
        let file = fake_file("G:\\data\\textures.rpf");

        let small: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(31) & 0xff) as u8).collect();
        let large: Vec<u8> = (0..(WRITE_MERGE_MAX + 8192))
            .map(|i| ((i * 17 + 3) & 0xff) as u8)
            .collect();

        let e_small = make_entry(&file, 0x1000, small.clone());
        let e_large = make_entry(&file, 0x2000, large.clone());
        let mut write_buf = Vec::new();
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("write small"),
            WriteOutcome::Stored
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_small, &mut write_buf).expect("dup small"),
            WriteOutcome::Duplicate
        ));
        assert!(matches!(
            append_entry(&store, &mut files, &e_large, &mut write_buf).expect("write large"),
            WriteOutcome::Stored
        ));

        let w_small = Wanted { key: e_small.key, file: &file };
        let w_large = Wanted { key: e_large.key, file: &file };
        assert_eq!(w_small.get_from(&store).expect("hit small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&store).expect("hit large").bytes(), large.as_slice());

        write_all_at(&files.index, &[0xAB; 13], files.index_end).expect("torn index");
        write_all_at(&files.data, &[0xCD; 77], files.data_end).expect("unindexed data");
        let expected_index_end = files.index_end;
        let expected_data_end = files.data_end;
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let reloaded_files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded_files.index_end, expected_index_end);
        assert_eq!(reloaded_files.data_end, expected_data_end);
        assert_eq!(w_small.get_from(&reloaded).expect("reloaded small").bytes(), small.as_slice());
        assert_eq!(w_large.get_from(&reloaded).expect("reloaded large").bytes(), large.as_slice());
    }

    #[test]
    fn reader_scratch_buffer_reused_and_outlier_not_retained() {
        let dir = TempDir::new("scratch");
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\mips.rpf");

        let normal = vec![0x5Au8; 256 << 10];
        let outlier = vec![0xA5u8; SCRATCH_RETAIN_CAP + 4096];
        let e_normal = make_entry(&file, 0x100, normal.clone());
        let e_outlier = make_entry(&file, 0x200, outlier.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_normal, &mut write_buf).expect("write normal");
        append_entry(&store, &mut files, &e_outlier, &mut write_buf).expect("write outlier");

        READER.with(|c| c.borrow_mut().scratch.clear());
        READER.with(|c| c.borrow_mut().scratch.shrink_to_fit());

        let w_normal = Wanted { key: e_normal.key, file: &file };
        let first_ptr = {
            let s = w_normal.get_from(&store).expect("first read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        let second_ptr = {
            let s = w_normal.get_from(&store).expect("second read");
            assert_eq!(s.bytes(), normal.as_slice());
            s.record.as_ptr() as usize
        };
        assert_eq!(first_ptr, second_ptr, "steady-state cache hits must reuse the scratch buffer");

        let w_outlier = Wanted { key: e_outlier.key, file: &file };
        {
            let s = w_outlier.get_from(&store).expect("outlier read");
            assert_eq!(s.bytes(), outlier.as_slice());
            assert!(s.record.capacity() > SCRATCH_RETAIN_CAP);
        }
        let retained_cap = READER.with(|c| c.borrow().scratch.capacity());
        assert!(
            retained_cap <= SCRATCH_RETAIN_CAP,
            "oversized buffer ({retained_cap}) must not be retained in TLS"
        );
    }

    #[test]
    fn reader_recovers_after_transient_open_failure() {
        let dir = TempDir::new("recover");
        let store = Store::new(&dir.0, 16 << 20);
        let file = fake_file("G:\\data\\transient.rpf");
        let payload = vec![0x33u8; 4096];
        let entry = make_entry(&file, 0x400, payload.clone());
        let wanted = Wanted { key: entry.key, file: &file };

        let dummy_loc = Loc {
            offset: HEADER,
            path_len: file.path.len() as u32,
            len: payload.len() as u32,
            crc: zlib_rs::crc32::crc32(0, &payload),
        };
        assert!(matches!(wanted.read(&store, dummy_loc), Err(Unread::NoReader)));

        let mut files = load(&store, &dir.0).expect("load store");
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("write entry");
        let stored = wanted.get_from(&store).expect("reader must recover and hit");
        assert_eq!(stored.bytes(), payload.as_slice());
    }

    #[test]
    fn corrupt_record_evicted_without_affecting_other_keys() {
        let dir = TempDir::new("corrupt");
        let store = Store::new(&dir.0, 16 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\crc.rpf");

        let a = vec![0x11u8; 1024];
        let b = vec![0x22u8; 1024];
        let e_a = make_entry(&file, 0x10, a);
        let e_b = make_entry(&file, 0x20, b.clone());
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &e_a, &mut write_buf).expect("write a");
        append_entry(&store, &mut files, &e_b, &mut write_buf).expect("write b");

        let loc_a = store.shard(&e_a.key).read().unwrap()[&e_a.key];
        let payload_at = loc_a.offset + (RECORD_HEAD + loc_a.path_len as usize) as u64;
        write_all_at(&files.data, &[0xFF], payload_at).expect("corrupt a");

        let w_a = Wanted { key: e_a.key, file: &file };
        let w_b = Wanted { key: e_b.key, file: &file };
        assert!(w_a.get_from(&store).is_none());
        assert!(!store.shard(&e_a.key).read().unwrap().contains_key(&e_a.key));
        assert_eq!(store.entries.load(Relaxed), 1);
        assert_eq!(w_b.get_from(&store).expect("b intact").bytes(), b.as_slice());
    }

    #[test]
    fn streaming_index_load_spans_multiple_chunks() {
        let dir = TempDir::new("chunks");
        let count = INDEX_CHUNK_RECORDS + 37;
        let store = Store::new(&dir.0, 64 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\many.rpf");
        let mut write_buf = Vec::new();
        let mut keys = Vec::with_capacity(count);
        for i in 0..count {
            let payload = vec![(i & 0xff) as u8; 64];
            let entry = make_entry(&file, (i as u64) * 64, payload);
            keys.push(entry.key);
            append_entry(&store, &mut files, &entry, &mut write_buf).expect("write");
        }
        drop(files);
        READER.with(|c| c.borrow_mut().open = None);

        let reloaded = Store::new(&dir.0, 64 << 20);
        let _files = load(&reloaded, &dir.0).expect("reload store");
        assert_eq!(reloaded.entries.load(Relaxed), count as u64);
        {
            let first = reloaded.shard(&keys[0]);
            let _writer = first.write().unwrap();
            let other = keys
                .iter()
                .find(|key| key.shard() != keys[0].shard())
                .unwrap();
            assert!(
                reloaded
                    .shard(other)
                    .try_read()
                    .unwrap()
                    .contains_key(other)
            );
        }
        for &idx in &[0, INDEX_CHUNK_RECORDS - 1, INDEX_CHUNK_RECORDS, count - 1] {
            let w = Wanted { key: keys[idx], file: &file };
            let got = w.get_from(&reloaded).expect("entry present");
            assert_eq!(got.bytes(), vec![(idx & 0xff) as u8; 64].as_slice());
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_read_and_write_throughput() {
        use std::time::Instant;

        let dir = TempDir::new("bench");
        let store = Store::new(&dir.0, 256 << 20);
        let mut files = load(&store, &dir.0).expect("load store");
        let file = fake_file("G:\\data\\bench.rpf");

        let payload_len = 512 << 10;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 73 + 11) & 0xff) as u8).collect();
        let entry = make_entry(&file, 0x1000, payload);
        let mut write_buf = Vec::new();
        append_entry(&store, &mut files, &entry, &mut write_buf).expect("seed");
        let loc = store.shard(&entry.key).read().unwrap()[&entry.key];
        let wanted = Wanted { key: entry.key, file: &file };
        let iters = 1000usize;

        let reader_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&store.data)
            .expect("open data");
        let start = RECORD_HEAD + loc.path_len as usize;
        let need = loc.record_len() as usize;
        let t0 = Instant::now();
        let mut sink = 0u64;
        for _ in 0..iters {
            let mut record = vec![0u8; need];
            read_all_at(&reader_file, &mut record, loc.offset).unwrap();
            assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
            sink = sink.wrapping_add(u64::from(record[start]));
        }
        let old_read = t0.elapsed();

        let _ = wanted.get_from(&store).expect("warmup");
        let t1 = Instant::now();
        for _ in 0..iters {
            let s = wanted.get_from(&store).expect("hit");
            sink = sink.wrapping_add(u64::from(s.bytes()[0]));
        }
        let new_read = t1.elapsed();

        let threads = 8usize;
        let per_thread = 250usize;
        let t_mt_old = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let f = OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                        .open(&store.data)
                        .expect("open data");
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let mut record = vec![0u8; need];
                        read_all_at(&f, &mut record, loc.offset).unwrap();
                        assert_eq!(zlib_rs::crc32::crc32(0, &record[start..]), loc.crc);
                        local = local.wrapping_add(u64::from(record[start]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let old_mt_read = t_mt_old.elapsed();

        let t_mt_new = Instant::now();
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    let w = Wanted { key: entry.key, file: &file };
                    let mut local = 0u64;
                    for _ in 0..per_thread {
                        let st = w.get_from(&store).expect("hit");
                        local = local.wrapping_add(u64::from(st.bytes()[0]));
                    }
                    std::hint::black_box(local);
                });
            }
        });
        let new_mt_read = t_mt_new.elapsed();

        let run_write_bench = |label: &str, count: usize, bytes_len: usize| {
            let chunk = vec![0x42u8; bytes_len];
            let dir_old = TempDir::new(&format!("bench-old-{label}"));
            let store_old = Store::new(&dir_old.0, 256 << 20);
            let mut files_old = load(&store_old, &dir_old.0).expect("load old");
            let mut old_index: HashMap<u64, Loc> = HashMap::new();
            let t2 = Instant::now();
            for i in 0..count {
                let key = fake_key(&file, (i as u64 + 1) * 0x10000, chunk.len() as u32);
                let h = fnv(&key.0);
                let loc = Loc {
                    offset: files_old.data_end,
                    path_len: file.path.len() as u32,
                    len: chunk.len() as u32,
                    crc: zlib_rs::crc32::crc32(0, &chunk),
                };
                let mut head = Vec::with_capacity(RECORD_HEAD + file.path.len());
                head.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
                head.extend_from_slice(&loc.path_len.to_le_bytes());
                head.extend_from_slice(&key.0);
                head.extend_from_slice(file.path.as_bytes());
                let mut rec = Vec::with_capacity(INDEX_RECORD);
                rec.extend_from_slice(&key.0);
                rec.extend_from_slice(&loc.offset.to_le_bytes());
                for w in [loc.path_len, loc.len, loc.crc] {
                    rec.extend_from_slice(&w.to_le_bytes());
                }
                rec.extend_from_slice(&zlib_rs::crc32::crc32(0, &rec).to_le_bytes());
                write_all_at(&files_old.data, &head, loc.offset).unwrap();
                write_all_at(&files_old.data, &chunk, loc.offset + head.len() as u64).unwrap();
                write_all_at(&files_old.index, &rec, files_old.index_end).unwrap();
                files_old.data_end += loc.record_len();
                files_old.index_end += INDEX_RECORD as u64;
                old_index.insert(h, loc);
            }
            let old_write = t2.elapsed();

            let dir_new = TempDir::new(&format!("bench-new-{label}"));
            let store_new = Store::new(&dir_new.0, 256 << 20);
            let mut files_new = load(&store_new, &dir_new.0).expect("load new");
            let entries_new: Vec<Entry> = (0..count)
                .map(|i| make_entry(&file, (i as u64 + 1) * 0x10000, chunk.clone()))
                .collect();
            let mut wbuf = Vec::new();
            let t3 = Instant::now();
            for e in &entries_new {
                append_entry(&store_new, &mut files_new, e, &mut wbuf).unwrap();
            }
            let new_write = t3.elapsed();
            let mb = (count * bytes_len) as f64 / (1024.0 * 1024.0);
            eprintln!(
                "write {label} ({mb:.1} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
                old_write.as_secs_f64() * 1e3,
                mb / old_write.as_secs_f64(),
                new_write.as_secs_f64() * 1e3,
                mb / new_write.as_secs_f64(),
                old_write.as_secs_f64() / new_write.as_secs_f64(),
            );
        };

        let read_mb = (iters * payload_len) as f64 / (1024.0 * 1024.0);
        let mt_read_mb = (threads * per_thread * payload_len) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "sink={sink}\n\
             read 1T ({read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x\n\
             read 8T ({mt_read_mb:.0} MiB): old={:.2} ms ({:.0} MiB/s) -> new={:.2} ms ({:.0} MiB/s), speedup={:.2}x",
            old_read.as_secs_f64() * 1e3,
            read_mb / old_read.as_secs_f64(),
            new_read.as_secs_f64() * 1e3,
            read_mb / new_read.as_secs_f64(),
            old_read.as_secs_f64() / new_read.as_secs_f64(),
            old_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / old_mt_read.as_secs_f64(),
            new_mt_read.as_secs_f64() * 1e3,
            mt_read_mb / new_mt_read.as_secs_f64(),
            old_mt_read.as_secs_f64() / new_mt_read.as_secs_f64(),
        );
        run_write_bench("4K", 1000, 4 << 10);
        run_write_bench("64K", 500, 64 << 10);
    }

    #[test]
    fn failed_open_drains_queued_entries_and_rejects_late_puts() {
        let dir = TempDir::new("failed-open");
        let store = Store::new(&dir.0, 64 << 20);
        let state = AtomicU8::new(LOADING);
        let writing = AtomicBool::new(true);
        let file = fake_file("G:\\data\\stream.rpf");

        for i in 0..3u64 {
            let entry = make_entry(&file, i * 0x1000, vec![0xAB; 4096]);
            assert!(enqueue_entry(&store, &writing, entry));
        }
        assert_eq!(store.queue.lock().unwrap().len(), 3);

        fail_open_with(&store, &state, &writing);
        assert_eq!(state.load(Acquire), FAILED);
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());

        let late = make_entry(&file, 0x9000, vec![0xCD; 8192]);
        assert!(!enqueue_entry(&store, &writing, late));
        assert!(store.queue.lock().unwrap().is_empty());
    }

    #[test]
    fn concurrent_enqueue_and_fail_open_never_leaves_orphaned_entries() {
        let dir = TempDir::new("failed-open-race");
        let store = Store::new(&dir.0, 64 << 20);
        let state = AtomicU8::new(LOADING);
        let writing = AtomicBool::new(true);
        let file = fake_file("G:\\data\\race.rpf");

        std::thread::scope(|s| {
            for t in 0..4u64 {
                let store = &store;
                let writing = &writing;
                let file = &file;
                s.spawn(move || {
                    for i in 0..64u64 {
                        let entry = make_entry(file, (t << 16) + i, vec![t as u8; 512]);
                        let _ = enqueue_entry(store, writing, entry);
                    }
                });
            }
            s.spawn(|| {
                std::thread::yield_now();
                fail_open_with(&store, &state, &writing);
            });
        });

        assert_eq!(state.load(Acquire), FAILED);
        assert!(!writing.load(Acquire));
        assert!(store.queue.lock().unwrap().is_empty());
    }
}
