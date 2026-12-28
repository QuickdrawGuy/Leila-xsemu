use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

#[cfg(test)]
#[path = "blobs/hardware_test.rs"]
mod hardware_test;
#[cfg(test)]
#[path = "blobs/tests.rs"]
mod tests;

static DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

#[derive(Clone, Copy)]
pub(crate) struct WindowsIdentity {
    pub(crate) adapter: [u8; 32],
    pub(crate) driver: u64,
    pub(crate) pix: bool,
}

static WINDOWS_IDENTITY: OnceLock<Option<WindowsIdentity>> = OnceLock::new();

pub(crate) fn set_windows_identity(identity: Option<WindowsIdentity>) {
    let _ = WINDOWS_IDENTITY.set(identity);
}

pub(crate) fn windows_identity() -> Option<WindowsIdentity> {
    WINDOWS_IDENTITY.get().copied().flatten()
}

enum Scope<'a> {
    NativeWindows(Option<WindowsIdentity>),
    Wine { pix: bool, vkd3d: Option<&'a str> },
}

type Pending = Mutex<HashMap<String, Arc<[u8]>>>;

struct Store {
    entries: Option<PathBuf>,
    known: Option<Arc<Mutex<HashSet<String>>>>,
    pending: Arc<Pending>,
    retained: Mutex<Retained>,
    retained_cap: u64,
    held: Arc<AtomicU64>,
}

#[derive(Default)]
struct Retained {
    order: VecDeque<(String, usize)>,
    bytes: u64,
}

const RETAINED_MB_DEFAULT: u64 = 1024;

fn retained_cap(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(RETAINED_MB_DEFAULT)
        .saturating_mul(1 << 20)
}

fn retained_cap_now() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| retained_cap(std::env::var("LEILA_PIPELINE_BLOBS_MEMORY_MB").ok().as_deref()))
}

fn retain(map: &mut HashMap<String, Arc<[u8]>>, retained: &mut Retained, name: &str, blob: Arc<[u8]>, cap: u64) {
    if map.remove(name).is_some()
        && let Some(at) = retained.order.iter().position(|(n, _)| n == name)
        && let Some((_, len)) = retained.order.remove(at)
    {
        retained.bytes -= len as u64;
    }
    let len = blob.len();
    if cap == 0 || len as u64 > cap {
        return;
    }
    map.insert(name.to_owned(), blob);
    retained.order.push_back((name.to_owned(), len));
    retained.bytes += len as u64;
    while retained.bytes > cap {
        let Some((oldest, len)) = retained.order.pop_front() else { break };
        map.remove(&oldest);
        retained.bytes -= len as u64;
    }
}

fn blob_index_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_BLOB_INDEX");
        if on {
            tracing::info!("pipeline blobs: entries on disk are listed once and kept in memory (LEILA_BLOB_INDEX)");
        }
        on
    })
}

fn scan_on_disk(dir: &Path) -> HashSet<String> {
    let mut known = HashSet::new();
    let Ok(buckets) = std::fs::read_dir(dir) else { return known };
    for bucket in buckets.flatten() {
        let Ok(kind) = bucket.file_type() else { continue };
        if !kind.is_dir() {
            continue;
        }
        let bucket_name = bucket.file_name();
        let Some(bucket_str) = bucket_name.to_str() else { continue };
        if bucket_str.len() != 2
            || !bucket_str.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            continue;
        }
        let Ok(files) = std::fs::read_dir(bucket.path()) else { continue };
        for file in files.flatten() {
            let Ok(kind) = file.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let Ok(meta) = file.metadata() else { continue };
            if meta.len() <= HEADER as u64 {
                continue;
            }
            let file_name = file.file_name();
            let Some(rest) = file_name.to_str() else { continue };
            if rest.len() != 30 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let mut name = String::with_capacity(32);
            name.push_str(bucket_str);
            name.push_str(rest);
            known.insert(name);
        }
    }
    known
}

impl Store {
    fn new(root: &Path, scope: Scope<'_>, retained_cap: u64) -> Self {
        Self::new_indexed(root, scope, retained_cap, blob_index_on())
    }

    fn new_indexed(root: &Path, scope: Scope<'_>, retained_cap: u64, index: bool) -> Self {
        let entries = match scope {
            Scope::NativeWindows(Some(identity)) => {
                let adapter = blake3::Hash::from_bytes(identity.adapter);
                let mode = if identity.pix { "pix" } else { "plain" };
                Some(root.join(format!("blobs-windows-v1-{adapter}-{:016x}-{mode}", identity.driver)))
            }
            Scope::NativeWindows(None) => None,
            Scope::Wine { pix: true, .. } => Some(root.join("blobs-pix")),
            Scope::Wine { pix: false, vkd3d: Some(host) } => Some(root.join(format!("blobs-{host}"))),
            Scope::Wine { pix: false, vkd3d: None } => Some(root.join("blobs")),
        };
        let known = (index && entries.is_some())
            .then(|| Arc::new(Mutex::new(entries.as_deref().map(scan_on_disk).unwrap_or_default())));
        Self { entries, known, pending: Arc::default(), retained: Mutex::default(), retained_cap, held: Arc::default() }
    }

    fn on_disk(&self, name: &str) -> bool {
        if self.pending.lock().unwrap_or_else(|e| e.into_inner()).contains_key(name) {
            return true;
        }
        if let Some(known) = &self.known
            && known.lock().unwrap_or_else(|e| e.into_inner()).contains(name)
        {
            return true;
        }
        self.entries.as_ref().is_some_and(|dir| {
            std::fs::metadata(path_of(dir, name)).is_ok_and(|m| m.is_file() && m.len() > HEADER as u64)
        })
    }
}

fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    let dir = DIR.get()?;
    if !blobs_on() {
        return None;
    }
    let native = if crate::host::on_wine() { None } else { Some(WINDOWS_IDENTITY.get()?) };
    Some(STORE.get_or_init(|| {
        let scope = match native {
            Some(identity) => Scope::NativeWindows(*identity),
            None => {
                let pix = crate::pix::capturing();
                let vkd3d = if pix { None } else { vkd3d_host() };
                Scope::Wine { pix, vkd3d }
            }
        };
        let store = Store::new(dir, scope, retained_cap_now());
        if let Some(entries) = &store.entries {
            tracing::debug!(folder = %entries.display(), "pipeline blobs: scoped entries");
        } else {
            tracing::warn!("pipeline blobs: the native adapter or driver identity is unavailable, blobs are kept in this process");
        }
        store
    }))
}

fn blobs_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = blobs_switch(std::env::var("LEILA_PIPELINE_BLOBS").ok().as_deref());
        if !on {
            tracing::info!("pipeline blobs: off (LEILA_PIPELINE_BLOBS=0), every pipeline is made anew");
        }
        on
    })
}

fn blobs_switch(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

unsafe fn raw_blob_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

unsafe fn blob_bytes(blob: &windows::Win32::Graphics::Direct3D::ID3DBlob) -> &[u8] {
    unsafe { raw_blob_bytes(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crate::host::on_wine() {
            return None;
        }
        let Some(pso) = crate::indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        let header = unsafe { pso.GetCachedBlob() }.ok().and_then(|blob| {
            let bytes = unsafe { blob_bytes(&blob) };
            (bytes.len() >= 48).then(|| [&bytes[..12], &bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!("pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`");
            return None;
        };
        let hash = header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default());
        let host = format!("{hash:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

pub(crate) fn save_created() {
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved"),
        _ => {}
    }
    match super::manifest::flush() {
        Some(Ok(entries)) => tracing::debug!(entries, "pipeline warm manifest: saved for the next start"),
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline warm manifest: not saved"),
        None => {}
    }
}

const APP_CACHE: &str = "pipeline_library_app_cache";

pub(crate) fn prepare_host() {
    if DIR.get().is_none() || !crate::host::on_wine() {
        return;
    }
    let config = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    if config.split([',', ';']).any(|o| o.trim() == APP_CACHE) {
        return;
    }
    let config = if config.trim().is_empty() { APP_CACHE.to_owned() } else { format!("{config},{APP_CACHE}") };
    unsafe { std::env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: keeps compiled pipelines in their cached blobs, not in a cache of its own"
    );
}

pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

type Creation = (u32, &'static str, String, u64);

static CALLS: Mutex<Vec<Creation>> = Mutex::new(Vec::new());

thread_local! {
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

struct Call(u32, u64, #[allow(dead_code)] leila_tracy::Zone);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    let zone = leila_tracy::Zone::at(match what {
        "load" => leila_tracy::location!("pipeline: load"),
        _ => leila_tracy::location!("pipeline: create"),
    });
    zone.text(format_args!("{label}"));
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since, zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

fn describe_calls(calls: &[Creation], now: u64) -> String {
    use std::fmt::Write;
    let mut text = String::from("pipelines: ");
    if calls.is_empty() {
        text.push_str("no creation running");
    }
    for (i, (thread, what, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if i == 0 { "" } else { ", " },
            now.saturating_sub(*since) as f64 / 1000.0
        );
    }
    text
}

pub(crate) fn removal_note() -> String {
    let now = crate::host::now_us();
    let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    describe_calls(&calls, now)
}

pub(crate) fn running_note() -> String {
    let now = crate::host::now_us();
    match CALLS.try_lock() {
        Ok(calls) => describe_calls(&calls, now),
        Err(std::sync::TryLockError::Poisoned(e)) => describe_calls(&e.into_inner(), now),
        Err(std::sync::TryLockError::WouldBlock) => {
            "pipelines: the list of creations was being changed (try again)".to_owned()
        }
    }
}

pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

thread_local! {
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
    static IN_PLAY_NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static IN_PLAY_PHASES: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    static LAST_NAME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn take_last_name() -> Option<String> {
    LAST_NAME.with(|name| name.borrow_mut().take())
}

pub(crate) fn note_name(name: &str) {
    LAST_NAME.with(|last| *last.borrow_mut() = Some(name.to_owned()));
}

pub(crate) fn entries_dir() -> Option<&'static Path> {
    store()?.entries.as_deref()
}

pub(crate) fn folder_there() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| store().and_then(|store| store.entries.as_deref()).is_some_and(Path::is_dir))
}

pub(crate) fn on_disk(name: &str) -> bool {
    store().is_some_and(|store| store.on_disk(name))
}

pub(crate) fn writes_failed() -> bool {
    COUNTS.write_failed.load(Relaxed) > 0
}

pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    WARMING.set((warming, false));
    let made = make();
    let (_, passed) = WARMING.replace((false, false));
    (made, passed)
}

pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

pub(crate) fn in_play<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_PLAY_NOW.with(|now| now.set(self.0));
        }
    }
    let _restore = Restore(IN_PLAY_NOW.with(|now| now.replace(true)));
    IN_PLAY_PHASES.set((0, 0));
    f()
}

pub(crate) fn in_play_phases() -> (u64, u64) {
    IN_PLAY_PHASES.get()
}

fn note_in_play(from_blob: bool, driver: Duration) {
    if !IN_PLAY_NOW.with(std::cell::Cell::get) {
        return;
    }
    let (read, made) = IN_PLAY_PHASES.get();
    IN_PLAY_PHASES.set((read, made + driver.as_micros() as u64));
    let counts = if from_blob {
        &COUNTS.in_play_from_blob
    } else {
        &COUNTS.in_play_compiled
    };
    counts.add(driver);
}

enum Blob {
    Blob(Arc<[u8]>),
    Packed(super::readpack::Served),
    Disk(Vec<u8>),
}

impl Blob {
    fn bytes(&self) -> &[u8] {
        match self {
            Blob::Blob(bytes) => bytes,
            Blob::Packed(whole) => &whole[HEADER..],
            Blob::Disk(whole) => &whole[HEADER..],
        }
    }
}

fn whole_entry(bytes: &[u8]) -> bool {
    bytes.len() > HEADER
        && &bytes[..8] == TAG
        && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) == (bytes.len() - HEADER) as u64
        && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16]
}

enum Found {
    Blob(Blob),
    Absent,
    Damaged,
}

struct Ahead {
    blobs: HashMap<String, Blob>,
    order: VecDeque<String>,
    bytes: u64,
}

static AHEAD: std::sync::LazyLock<Mutex<Ahead>> =
    std::sync::LazyLock::new(|| Mutex::new(Ahead { blobs: HashMap::new(), order: VecDeque::new(), bytes: 0 }));
static AHEAD_COUNT: AtomicUsize = AtomicUsize::new(0);
const AHEAD_MOST: u64 = 192 << 20;
static AHEAD_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn prefetch(name: String) {
    static SEND: OnceLock<Option<Mutex<Sender<String>>>> = OnceLock::new();
    let send = SEND.get_or_init(|| {
        if std::env::var_os("LEILA_BLOB_PREFETCH").is_some_and(|v| v == "0") {
            return None;
        }
        let (tx, rx) = channel::<String>();
        std::thread::Builder::new()
            .name("leila-blob-ahead".into())
            .spawn(move || ahead_worker(rx))
            .ok()
            .map(|_| Mutex::new(tx))
    });
    if let Some(send) = send {
        AHEAD_COUNTS[0].fetch_add(1, Relaxed);
        let _ = send.lock().unwrap_or_else(|e| e.into_inner()).send(name);
    }
}

fn ahead_worker(rx: Receiver<String>) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    let mut said = Instant::now();
    for name in rx {
        if said.elapsed() >= Duration::from_secs(60) {
            said = Instant::now();
            let [asked, read, taken, dropped] = prefetch_counts();
            tracing::info!(asked, read, taken, dropped, "pipeline blobs read ahead of their first draw since the start");
        }
        if AHEAD.lock().unwrap_or_else(|e| e.into_inner()).blobs.contains_key(&name) {
            continue;
        }
        let Some(store) = store() else { continue };
        if store.pending.lock().unwrap_or_else(|e| e.into_inner()).get(&name).is_some() {
            continue;
        }
        let Some(dir) = &store.entries else { continue };
        let Ok(bytes) = std::fs::read(path_of(dir, &name)) else { continue };
        if !whole_entry(&bytes) {
            continue;
        }
        let blob = Blob::Disk(bytes);
        AHEAD_COUNTS[1].fetch_add(1, Relaxed);
        let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        ahead.bytes += blob.bytes().len() as u64;
        ahead.order.push_back(name.clone());
        ahead.blobs.insert(name, blob);
        while ahead.bytes > AHEAD_MOST {
            let Some(old) = ahead.order.pop_front() else { break };
            if let Some(gone) = ahead.blobs.remove(&old) {
                ahead.bytes -= gone.bytes().len() as u64;
                AHEAD_COUNTS[3].fetch_add(1, Relaxed);
            }
        }
        AHEAD_COUNT.store(ahead.blobs.len(), Release);
    }
}

fn prefetched(name: &str) -> Option<Blob> {
    if AHEAD_COUNT.load(Acquire) == 0 {
        return None;
    }
    let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    let blob = ahead.blobs.remove(name)?;
    ahead.bytes -= blob.bytes().len() as u64;
    if let Some(at) = ahead.order.iter().position(|n| n == name) {
        ahead.order.remove(at);
    }
    AHEAD_COUNT.store(ahead.blobs.len(), Release);
    AHEAD_COUNTS[2].fetch_add(1, Relaxed);
    Some(blob)
}

pub(crate) fn prefetch_counts() -> [u64; 4] {
    AHEAD_COUNTS.each_ref().map(|c| c.load(Relaxed))
}

fn read(store: &Store, name: &str) -> Found {
    let began = Instant::now();
    let found = read_entry(store, name);
    if IN_PLAY_NOW.with(std::cell::Cell::get) {
        let (read, made) = IN_PLAY_PHASES.get();
        IN_PLAY_PHASES.set((read + began.elapsed().as_micros() as u64, made));
    }
    found
}

fn read_entry(store: &Store, name: &str) -> Found {
    if let Some(blob) = store.pending.lock().unwrap_or_else(|e| e.into_inner()).get(name) {
        return Found::Blob(Blob::Blob(blob.clone()));
    }
    if let Some(blob) = prefetched(name) {
        return Found::Blob(blob);
    }
    let Some(dir) = &store.entries else { return Found::Absent };
    let _zone = leila_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    let path = path_of(dir, name);
    let found = if let Some(packed) = super::readpack::get(&path) {
        if whole_entry(&packed) {
            Found::Blob(Blob::Packed(packed))
        } else {
            Found::Damaged
        }
    } else {
        match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
            Err(_) => Found::Damaged,
            Ok(bytes) => {
                super::readpack::note(&path, &bytes);
                if whole_entry(&bytes) {
                    Found::Blob(Blob::Disk(bytes))
                } else {
                    Found::Damaged
                }
            }
        }
    };
    COUNTS.read.add(began.elapsed());
    found
}

struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    absent: AtomicU64,
    damaged: AtomicU64,
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    done: AtomicU64,
    not_kept: AtomicU64,
    queue: AtomicU64,
    queue_peak: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    with_blob: [Timed; 3],
    without: [Timed; 3],
    in_play_from_blob: Timed,
    in_play_compiled: Timed,
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    done: AtomicU64::new(0),
    not_kept: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    in_play_from_blob: Timed::new(),
    in_play_compiled: Timed::new(),
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InPlay {
    pub(crate) n: u64,
    pub(crate) total_ms: f64,
    pub(crate) longest_ms: f64,
}

pub(crate) fn in_play_counts() -> (InPlay, InPlay) {
    let one = |timed: &Timed| InPlay {
        n: timed.n(),
        total_ms: timed.0[1].load(Relaxed) as f64 / 1e3,
        longest_ms: timed.0[2].load(Relaxed) as f64 / 1e3,
    };
    (one(&COUNTS.in_play_from_blob), one(&COUNTS.in_play_compiled))
}

static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn pipeline(
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    if crate::lab::building() {
        return super::compiler_guard::guarded(|| create(None));
    }
    pipeline_in(store(), name, kind, |blob| super::compiler_guard::guarded(|| create(blob)), cached_blob)
}

fn pipeline_in<T>(
    store: Option<&Store>,
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    cached_blob: impl FnOnce(&T) -> windows::core::Result<Arc<[u8]>>,
) -> windows::core::Result<T> {
    LAST_NAME.with(|last| *last.borrow_mut() = Some(name.to_owned()));
    if WARMING.get().0 && kind != "compute" && store.is_some_and(|store| store.on_disk(name)) {
        WARMING.set((true, true));
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let kind = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    let (found, replace) = match store.map_or(Found::Absent, |store| read(store, name)) {
        Found::Blob(blob) => {
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(blob.bytes()))
            };
            match made {
                Ok(pso) => {
                    let driver = created.elapsed();
                    COUNTS.with_blob[kind].add(driver);
                    note_in_play(true, driver);
                    COUNTS.blob_bytes[kind].fetch_add(blob.bytes().len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    crate::host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(pso);
                }
                Err(e) => {
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            ("no blob".to_owned(), false)
        }
        Found::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            ("its blob damaged".to_owned(), true)
        }
    };
    let created = Instant::now();
    let pso = {
        let _call = call("make", name);
        create(None)?
    };
    let driver = created.elapsed();
    COUNTS.without[kind].add(driver);
    note_in_play(false, driver);
    MADE.fetch_add(1, Relaxed);
    crate::host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({found})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    let Some(store) = store else { return Ok(pso) };
    let asked = Instant::now();
    let getting = leila_tracy::zone!("pipeline blob: get from the host");
    let blob = cached_blob(&pso);
    drop(getting);
    COUNTS.get_blob.add(asked.elapsed());
    match blob {
        Ok(blob) if !blob.is_empty() => keep(store, name, blob, replace),
        Ok(_) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run");
            }
        }
    }
    Ok(pso)
}

fn cached_blob(pso: &ID3D12PipelineState) -> windows::core::Result<Arc<[u8]>> {
    let blob = unsafe { pso.GetCachedBlob()? };
    Ok(Arc::from(unsafe { blob_bytes(&blob) }))
}

enum Job {
    Entry {
        dir: PathBuf,
        pending: Arc<Pending>,
        held: Arc<AtomicU64>,
        known: Option<Arc<Mutex<HashSet<String>>>>,
        name: String,
        blob: Arc<[u8]>,
        replace: bool,
    },
    Created,
}

fn keep(store: &Store, name: &str, blob: Arc<[u8]>, replace: bool) {
    let configured = pending_cap();
    let cap = if blob_queue_guard() {
        effective_pending_cap(configured, true, crate::host::memory_headroom())
    } else {
        configured
    };
    keep_capped(store, name, blob, replace, cap);
}

fn pending_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("LEILA_PIPELINE_PENDING_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(2048)
            .saturating_mul(1 << 20)
    })
}

fn blob_queue_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_BLOB_QUEUE_GUARD");
        if on {
            tracing::info!(
                "pipeline blobs: the writers' queue is capped by host memory headroom (LEILA_BLOB_QUEUE_GUARD)"
            );
        }
        on
    })
}

const QUEUE_CAP: u64 = 256 << 20;
const QUEUE_FLOOR: u64 = 16 << 20;

fn queue_cap(headroom: Option<(u64, u64)>) -> u64 {
    headroom.map_or(QUEUE_CAP, |(commit, phys)| (commit.min(phys) / 8).clamp(QUEUE_FLOOR, QUEUE_CAP))
}

fn effective_pending_cap(configured: u64, guard: bool, headroom: Option<(u64, u64)>) -> u64 {
    if guard { configured.min(queue_cap(headroom)) } else { configured }
}

fn fits(held: u64, size: u64, cap: u64) -> bool {
    cap == 0 || held == 0 || held.saturating_add(size) <= cap
}

fn keep_capped(store: &Store, name: &str, blob: Arc<[u8]>, replace: bool, cap: u64) {
    let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
    let Some(dir) = &store.entries else {
        let mut retained = store.retained.lock().unwrap_or_else(|e| e.into_inner());
        retain(&mut pending, &mut retained, name, blob, store.retained_cap);
        return;
    };
    let size = blob.len() as u64;
    if !fits(store.held.load(Relaxed), size, cap) {
        if COUNTS.not_kept.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                cap_mb = cap >> 20,
                "pipeline blobs: the writers' queue is full (LEILA_PIPELINE_PENDING_MB), a blob is not kept and its                  pipeline is compiled again by the next run"
            );
        }
        if replace {
            pending.remove(name);
        }
        return;
    }
    pending.insert(name.to_owned(), blob.clone());
    store.held.fetch_add(size, Relaxed);
    COUNTS.queue_peak.fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    if !send(Job::Entry {
        dir: dir.clone(),
        pending: store.pending.clone(),
        held: store.held.clone(),
        known: store.known.clone(),
        name: name.to_owned(),
        blob,
        replace,
    }) {
        pending.remove(name);
        store.held.fetch_sub(size, Relaxed);
        COUNTS.queue.fetch_sub(1, Relaxed);
    }
}

pub(crate) fn queued_writes() -> u64 {
    COUNTS.queue.load(Relaxed)
}

pub(crate) fn queue_peak() -> u64 {
    COUNTS.queue_peak.load(Relaxed)
}

fn forget(pending: &Pending, held: &AtomicU64, name: &str, blob: &Arc<[u8]>) {
    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
    if pending.get(name).is_some_and(|entry| Arc::ptr_eq(entry, blob)) {
        pending.remove(name);
    }
    held.fetch_sub(blob.len() as u64, Relaxed);
    COUNTS.queue.fetch_sub(1, Relaxed);
    COUNTS.done.fetch_add(1, Relaxed);
}

fn writer_count(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).map_or(DEFAULT_WRITERS, |n| n.clamp(1, 8))
}

const DEFAULT_WRITERS: usize = 3;

fn run(job: Job) {
    match job {
        Job::Entry { dir, pending, held, known, name, blob, replace } => {
            if write(&dir, &name, &blob, replace)
                && let Some(known) = &known
            {
                known.lock().unwrap_or_else(|e| e.into_inner()).insert(name.clone());
            }
            forget(&pending, &held, &name, &blob);
        }
        Job::Created => {
            save_created();
            say("a save of the list");
        }
    }
}

fn send(job: Job) -> bool {
    static WRITER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, jobs) = channel::<Job>();
        let jobs: Arc<Mutex<Receiver<Job>>> = Arc::new(Mutex::new(jobs));
        let wanted = writer_count(std::env::var("LEILA_PIPELINE_WRITERS").ok().as_deref());
        let mut started = 0;
        for i in 0..wanted {
            let jobs = jobs.clone();
            let spawned = std::thread::Builder::new().name(format!("leila-pipeline-blobs-{i}")).spawn(move || {
                unsafe {
                    use windows::Win32::System::Threading::*;
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                while let Ok(job) = { let next = jobs.lock().unwrap_or_else(|e| e.into_inner()).recv(); next } {
                    run(job);
                }
            });
            match spawned {
                Ok(_) => started += 1,
                Err(e) => tracing::warn!(error = %e, "pipeline blobs: a writer thread did not start"),
            }
        }
        if started == 0 {
            tracing::warn!("pipeline blobs: no thread to write them, pipelines are not kept");
            None
        } else {
            tracing::debug!(writers = started, "pipeline blobs: writer threads");
            Some(Mutex::new(sender))
        }
    });
    writer
        .as_ref()
        .is_some_and(|sender| sender.lock().unwrap_or_else(|e| e.into_inner()).send(job).is_ok())
}

fn temp_beside(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!("{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Relaxed)))
}

fn write(dir: &Path, name: &str, blob: &[u8], replace: bool) -> bool {
    let _zone = leila_tracy::zone!("pipeline blob: write");
    let path = path_of(dir, name);
    if !replace && path.is_file() {
        return false;
    }
    super::readpack::forget(&path);
    let began = Instant::now();
    let tmp = temp_beside(&path);
    let written = {
        let create = || std::fs::File::create(&tmp);
        match create() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| create())
            }
            other => other,
        }
    }
    .and_then(|mut file| {
        use std::io::Write;
        file.write_all(&header(blob))?;
        file.write_all(blob)
    })
    .and_then(|()| std::fs::rename(&tmp, &path));
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add((HEADER + blob.len()) as u64, Relaxed);
            true
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: an entry was not written");
            }
            false
        }
    }
}

pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    if !super::created::waiting() && WRITTEN.load(Relaxed) == written {
        return;
    }
    LAST.store(now, Relaxed);
    WRITTEN.store(written, Relaxed);
    send(Job::Created);
}

fn end_wait(value: Option<&str>) -> Duration {
    Duration::from_millis(value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(15_000))
}

fn wait_for_writes(
    most: Duration,
    idle: Duration,
    poll: Duration,
    queue: impl Fn() -> u64,
    done: impl Fn() -> u64,
) -> u64 {
    let began = Instant::now();
    let (mut last, mut moved) = (done(), Instant::now());
    while queue() > 0 && began.elapsed() < most {
        let now = done();
        if now != last {
            (last, moved) = (now, Instant::now());
        } else if moved.elapsed() >= idle {
            break;
        }
        std::thread::sleep(poll);
    }
    queue()
}

pub(crate) fn end_wait_default() -> Duration {
    end_wait(std::env::var("LEILA_PIPELINE_END_WAIT_MS").ok().as_deref())
}

#[cfg(test)]
pub(crate) fn end() {
    let began = Instant::now();
    let left = end_within(end_wait_default());
    if left > 0 {
        tracing::warn!(
            left,
            waited_ms = began.elapsed().as_millis() as u64,
            "pipeline blobs: entries still queued at the end are lost, their pipelines are compiled again by the next run"
        );
    }
}

pub(crate) fn end_within(most: Duration) -> u64 {
    let left = wait_for_writes(
        most,
        Duration::from_secs(2),
        Duration::from_millis(10),
        || COUNTS.queue.load(Relaxed),
        || COUNTS.done.load(Relaxed),
    );
    say("the end");
    left
}

fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS.iter().zip(timed).map(|(kind, t)| format!("{kind} {}", t.text())).collect::<Vec<_>>().join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    let (released_asked_for, blocked_ms) = super::make::released_asked();
    tracing::info!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        not_kept = COUNTS.not_kept.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        released_asked_for,
        title_waited_ms = format_args!("{blocked_ms:.1}"),
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind; released pipelines a draw asked for, and the waits of title \
         threads for any"
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}
