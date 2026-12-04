use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
};
use windows::core::{HSTRING, Interface, PCWSTR};

static DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

pub(super) fn folder() -> Option<PathBuf> {
    DIR.get().cloned()
}

fn shared_library_dir() -> Option<&'static std::path::Path> {
    static SHARED: OnceLock<Option<PathBuf>> = OnceLock::new();
    SHARED
        .get_or_init(|| std::env::var_os("LEILA_LIBRARY_DIR").filter(|v| !v.is_empty()).map(PathBuf::from))
        .as_deref()
}

fn library_dir() -> Option<PathBuf> {
    shared_library_dir().map(PathBuf::from).or_else(folder)
}

fn writer(dir: &std::path::Path, wait: std::time::Duration) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE)).ok()?;
    let began = std::time::Instant::now();
    loop {
        #[allow(clippy::incompatible_msrv)]
        match file.try_lock() {
            Ok(()) => {
                remove_leftovers(dir);
                return Some(file);
            }
            Err(std::fs::TryLockError::WouldBlock) if began.elapsed() < wait => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

fn remove_leftovers(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with("host-pipelines.tmp") {
            match std::fs::remove_file(entry.path()) {
                Ok(()) => tracing::info!(file = %entry.path().display(), "a library file a run left unfinished is removed"),
                Err(e) => tracing::debug!(file = %entry.path().display(), %e, "a library file a run left unfinished stays for now"),
            }
        }
    }
}

pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);
pub(crate) static EARLY: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOAD_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static MAKE_US: AtomicU64 = AtomicU64::new(0);
pub(crate) static BLOB: AtomicU64 = AtomicU64::new(0);
pub(crate) static SAVED: AtomicU64 = AtomicU64::new(0);

fn mapped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_MAP").is_none_or(|v| v != "0"))
}

fn holds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_HANDLE").is_none_or(|v| v != "0"))
}

struct Mapped {
    at: crate::memcalls::sys::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    _file: Option<std::fs::File>,
}

impl Mapped {
    fn map(file: &std::fs::File, len: usize, write: bool) -> Option<Mapped> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use crate::memcalls::sys::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READONLY, PAGE_READWRITE,
        };
        if len == 0 {
            return None;
        }
        let at = unsafe {
            let mapping = CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                if write { PAGE_READWRITE } else { PAGE_READONLY },
                0,
                0,
                std::ptr::null(),
            );
            if mapping.is_null() {
                return None;
            }
            let at = MapViewOfFile(mapping, if write { FILE_MAP_WRITE } else { FILE_MAP_READ }, 0, 0, 0);
            CloseHandle(mapping);
            at
        };
        (!at.Value.is_null()).then_some(Mapped { at, len, _file: None })
    }

    fn open(path: &std::path::Path) -> Option<Mapped> {
        Mapped::open_holding(path, holds())
    }

    fn open_holding(path: &std::path::Path, hold: bool) -> Option<Mapped> {
        let file = std::fs::File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        let mut mapped = Mapped::map(&file, len, false)?;
        if hold {
            mapped._file = Some(file);
        }
        Some(mapped)
    }

    fn create(path: &std::path::Path, len: usize) -> Option<Mapped> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .ok()?;
        file.set_len(len as u64).ok()?;
        Mapped::map(&file, len, true)
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.at.Value.cast(), self.len) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe { crate::memcalls::sys::UnmapViewOfFile(self.at) };
    }
}

enum Blob {
    None,
    Held(Vec<u8>),
    Mapped(Mapped),
}

impl Blob {
    fn read(path: &Path) -> std::io::Result<Option<Blob>> {
        let whole_pages = std::fs::metadata(path).is_ok_and(|m| m.len() % 4096 == 0);
        if mapped()
            && !whole_pages
            && let Some(file) = Mapped::open(path)
        {
            return Ok(Some(Blob::Mapped(file)));
        }
        match std::fs::read(path) {
            Ok(mut bytes) => Ok(Some(if bytes.is_empty() {
                Blob::None
            } else {
                bytes.reserve_exact(4096);
                Blob::Held(bytes)
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Blob::None => &[],
            Blob::Held(bytes) => bytes,
            Blob::Mapped(file) => file.bytes(),
        }
    }
}

static VIEW: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
static LOADED_AT: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicBool = AtomicBool::new(false);
pub(crate) static TRIMMED_BYTES: AtomicU64 = AtomicU64::new(0);
static TRIMMED_AT: AtomicU64 = AtomicU64::new(0);
static REPLACED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static STATIC_SAMPLERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PLACES: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub(crate) fn with_static_samplers(samplers: bool, places: Option<&[u32]>) -> StaticSamplers {
    let kept = samplers && static_samplers_kept().unwrap_or(places.is_some());
    let text = match places.filter(|_| kept) {
        Some(places) => format!("static samplers at {places:?}"),
        None => String::new(),
    };
    StaticSamplers(STATIC_SAMPLERS.replace(samplers && !kept), PLACES.replace(text))
}

pub(crate) struct StaticSamplers(bool, String);

impl Drop for StaticSamplers {
    fn drop(&mut self) {
        STATIC_SAMPLERS.set(self.0);
        PLACES.replace(std::mem::take(&mut self.1));
    }
}

fn static_samplers_kept() -> Option<bool> {
    static ON: OnceLock<Option<bool>> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_LIBRARY_STATIC_SAMPLERS").ok().map(|v| v.trim() == "1")
    })
}

pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

struct Call(u32, u64);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipeline library: ");
    {
        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if calls.is_empty() {
            text.push_str("no call running");
        }
        for (i, (thread, what, name, since)) in calls.iter().enumerate() {
            let _ = write!(
                text,
                "{}{what} of {name} running for {:.1} ms on thread {thread}",
                if i == 0 { "" } else { ", " },
                now.saturating_sub(*since) as f64 / 1000.0
            );
        }
    }
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    if at == 0 {
        text.push_str("; its file is not mapped");
        return text;
    }
    let ago = |ms: u64| crate::host::now_ms().saturating_sub(ms) as f64 / 1000.0;
    let _ = write!(
        text,
        "; its file is mapped ({len} bytes), the handle {}",
        if holds() { "kept open" } else { "closed (LEILA_LIBRARY_HANDLE=0)" }
    );
    match REPLACED[0].load(Ordering::Relaxed) {
        0 => text.push_str("; this run has not replaced the file"),
        n => {
            let _ = write!(
                text,
                "; this run replaced the file under the mapping {n} times, last {:.1} s ago",
                ago(REPLACED[1].load(Ordering::Relaxed))
            );
        }
    }
    if TRIMMED_BYTES.load(Ordering::Relaxed) > 0 {
        let _ = write!(text, "; its pages were last let go {:.1} s ago", ago(TRIMMED_AT.load(Ordering::Relaxed)));
    }
    let started = std::time::Instant::now();
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
    let (mut zero, mut looked, mut first) = (0u64, 0u64, None);
    for (n, page) in bytes.chunks(4096).enumerate() {
        if n % 4096 == 0 && started.elapsed() > std::time::Duration::from_secs(2) {
            break;
        }
        looked += 1;
        if page.iter().all(|&b| b == 0) {
            zero += 1;
            if first.is_none() {
                first = Some(n);
            }
        }
    }
    let _ = write!(text, "; {zero} of the {looked} pages looked at read as zeros now");
    if let Some(first) = first {
        let _ = write!(text, " (the first is page {first}): the library's contents were lost there");
    }
    text
}

pub(crate) fn trim() {
    static ON: OnceLock<bool> = OnceLock::new();
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    if at == 0
        || TRIMMED.load(Ordering::Relaxed)
        || !*ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_TRIM").is_none_or(|v| v != "0"))
    {
        return;
    }
    let quiet_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
    if crate::host::now_ms() < LOADED_AT.load(Ordering::Relaxed) + quiet_ms
        || TRIMMED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let work = move || {
        unsafe { crate::memcalls::sys::VirtualUnlock(at as *const _, len) };
        TRIMMED_BYTES.fetch_add(len as u64, Ordering::Relaxed);
        TRIMMED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
        crate::host::trail(|| format!("pipeline library: the mapped file's pages let go from memory ({len} bytes)"));
    };
    if std::thread::Builder::new().name("leila-library-trim".into()).spawn(work).is_err() {
        TRIMMED.store(false, Ordering::Relaxed);
    }
}

struct Library {
    library: ID3D12PipelineLibrary1,
    _blob: Blob,
    cache: Option<PathBuf>,
    mapped_scoped: bool,
    added: AtomicU64,
    saving: RwLock<()>,
    warm: bool,
}

unsafe impl Send for Library {}
unsafe impl Sync for Library {}

fn same_name(name: &str) -> MutexGuard<'static, ()> {
    static LOADING: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    let at = name.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(usize::from(b)));
    LOADING[at % LOADING.len()].lock().unwrap_or_else(|e| e.into_inner())
}

static SAVING: AtomicBool = AtomicBool::new(false);

fn load_turn() -> Option<LoadTurn> {
    static MOST: OnceLock<usize> = OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var("LEILA_LIBRARY_LOADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    });
    if most == 0 {
        return None;
    }
    let mut loading = LOADING.lock().unwrap_or_else(|e| e.into_inner());
    while *loading >= most {
        loading = LOAD_DONE.wait(loading).unwrap_or_else(|e| e.into_inner());
    }
    *loading += 1;
    Some(LoadTurn)
}

static LOADING: Mutex<usize> = Mutex::new(0);
static LOAD_DONE: Condvar = Condvar::new();

struct LoadTurn;

impl Drop for LoadTurn {
    fn drop(&mut self) {
        *LOADING.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        LOAD_DONE.notify_one();
    }
}

fn hold_for_save() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_LOAD_HOLD").is_some_and(|v| v == "1"))
}

fn save_quiet_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| std::env::var("LEILA_LIBRARY_SAVE_QUIET").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

fn one_call() -> Option<MutexGuard<'static, ()>> {
    static ON: OnceLock<bool> = OnceLock::new();
    static CALLING: Mutex<()> = Mutex::new(());
    ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_LOCK").is_some_and(|v| v == "1"))
        .then(|| CALLING.lock().unwrap_or_else(|e| e.into_inner()))
}

const LIBRARY_FILE: &str = "host-pipelines.bin";
const NEXT_FILE: &str = "host-pipelines.next";
const LOCK_FILE: &str = "host-pipelines.lock";
const EARLY_FILE: &str = "early-pipelines.txt";
const EARLY_MAX: usize = 100_000;

fn device_adapter(device: &ID3D12Device) -> Option<DXGI_ADAPTER_DESC1> {
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let luid = device.GetAdapterLuid();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(luid)
            .or_else(|_| factory.EnumWarpAdapter()).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        (desc.AdapterLuid.HighPart == luid.HighPart && desc.AdapterLuid.LowPart == luid.LowPart).then_some(desc)
    }
}

fn adapter_dir(root: &Path, adapter: &DXGI_ADAPTER_DESC1) -> PathBuf {
    let kind = if adapter.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { "software" } else { "hardware" };
    root.join("adapters").join(format!(
        "{kind}-{:04x}-{:04x}-{:08x}-{:02x}",
        adapter.VendorId, adapter.DeviceId, adapter.SubSysId, adapter.Revision,
    ))
}

fn read_scoped(dir: &Path) -> std::io::Result<Option<Blob>> {
    let path = dir.join(LIBRARY_FILE);
    let next = dir.join(NEXT_FILE);
    if next.try_exists()? {
        let Some(_writer) = writer(dir, std::time::Duration::ZERO) else {
            return match Blob::read(&next)? {
                Some(blob) => Ok(Some(blob)),
                None => Blob::read(&path),
            };
        };
        if next.try_exists()? {
            std::fs::rename(&next, &path)?;
        }
    }
    Blob::read(&path)
}

fn load_cache(root: &Path, scoped: Option<PathBuf>) -> (Blob, Option<PathBuf>, bool) {
    if let Some(dir) = &scoped {
        match read_scoped(dir) {
            Ok(Some(blob)) => return (blob, scoped, true),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, path = %dir.display(), "host pipeline cache could not be read");
                let blob = Blob::read(&dir.join(LIBRARY_FILE)).ok().flatten().unwrap_or(Blob::None);
                return (blob, None, false);
            }
        }
    }
    let legacy = Blob::read(&root.join(NEXT_FILE))
        .and_then(|blob| match blob {
            Some(_) => Ok(blob),
            None => Blob::read(&root.join(LIBRARY_FILE)),
        });
    match legacy {
        Ok(blob) => (blob.unwrap_or(Blob::None), scoped, false),
        Err(error) => {
            tracing::warn!(%error, "legacy host pipeline cache could not be read");
            (Blob::None, scoped, false)
        }
    }
}

fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            let device = &crate::host::host()?.device;
            let pipeline_device = device.cast::<ID3D12Device1>().ok()?;
            let (blob, cache, loaded_scoped) = library_dir().as_deref().map_or((Blob::None, None, false), |root| {
                let scoped = device_adapter(device).map(|adapter| adapter_dir(root, &adapter));
                if scoped.is_none() {
                    tracing::warn!("host adapter could not be identified; pipeline library writes are disabled");
                }
                load_cache(root, scoped)
            });
            let library = open(&pipeline_device, blob).map(|mut library| {
                library.cache = cache;
                if library.warm {
                    LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
                }
                if let Blob::Mapped(file) = &library._blob {
                    library.mapped_scoped = loaded_scoped;
                    VIEW[1].store(file.len, Ordering::Relaxed);
                    VIEW[0].store(file.at.Value as usize, Ordering::Relaxed);
                }
                library
            });
            if library.is_none() {
                tracing::warn!("no host pipeline library: pipelines are not kept");
            }
            OPENED.store(if library.as_ref().is_some_and(|l| l.warm) { 2 } else { 1 }, Ordering::Relaxed);
            library
        })
        .as_ref()
}

fn null_when_empty(bytes: &[u8]) -> *const std::ffi::c_void {
    if bytes.is_empty() {
        return std::ptr::null();
    }
    bytes.as_ptr().cast()
}

fn make(device: &ID3D12Device1, bytes: &[u8]) -> windows::core::Result<ID3D12PipelineLibrary1> {
    let pointer = null_when_empty(bytes);
    let mut library: Option<ID3D12PipelineLibrary> = None;
    unsafe {
        (Interface::vtable(device).CreatePipelineLibrary)(
            Interface::as_raw(device),
            pointer,
            bytes.len(),
            &ID3D12PipelineLibrary::IID,
            (&raw mut library).cast(),
        )
        .ok()?;
    }
    library.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?.cast()
}

fn open(device: &ID3D12Device1, blob: Blob) -> Option<Library> {
    if !blob.bytes().is_empty() {
        match make(device, blob.bytes()) {
            Ok(library) => {
                let bytes = blob.bytes().len();
                BLOB.store(bytes as u64, Ordering::Relaxed);
                tracing::info!(bytes, mapped = matches!(blob, Blob::Mapped(_)), "host pipeline library loaded");
                return Some(Library {
                    library,
                    _blob: blob,
                    cache: None,
                    mapped_scoped: false,
                    added: AtomicU64::new(0),
                    saving: RwLock::new(()),
                    warm: true,
                });
            }
            Err(e) => tracing::info!(error = %e, "host pipeline library rejected; starting an empty one"),
        }
    } else {
        tracing::info!("no host pipeline library yet; starting an empty one");
    }
    drop(blob);
    let library = make(device, &[]).ok()?;
    Some(Library {
        library,
        _blob: Blob::None,
        cache: None,
        mapped_scoped: false,
        added: AtomicU64::new(0),
        saving: RwLock::new(()),
        warm: false,
    })
}

static OPENED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub(crate) fn warm() -> bool {
    OPENED.load(Ordering::Relaxed) == 2
}

fn shard_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("LEILA_LIBRARY_SHARDS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|n| (2..=16).contains(n))
            .unwrap_or(1)
    })
}

struct Shard(ID3D12PipelineLibrary1);
unsafe impl Send for Shard {}
unsafe impl Sync for Shard {}

static SHARDS: OnceLock<Vec<Shard>> = OnceLock::new();
static SHARD_LOADS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static SHARD_MISSES: AtomicU64 = AtomicU64::new(0);

fn shards(library: &'static Library) -> &'static [Shard] {
    SHARDS.get_or_init(|| {
        let n = shard_count();
        let bytes = library._blob.bytes();
        if n < 2 || bytes.is_empty() {
            return Vec::new();
        }
        let Some(device) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device1>().ok()) else {
            return Vec::new();
        };
        let mut all = Vec::new();
        let began = std::time::Instant::now();
        for _ in 1..n {
            match make(&device, bytes) {
                Ok(copy) => all.push(Shard(copy)),
                Err(e) => {
                    tracing::warn!(error = %e, made = all.len() + 1, "a copy of the host pipeline library was refused: fewer shards");
                    break;
                }
            }
        }
        tracing::info!(
            shards = all.len() + 1,
            bytes = bytes.len(),
            ms = began.elapsed().as_millis() as u64,
            "host pipeline library shards made (LEILA_LIBRARY_SHARDS)"
        );
        all
    })
}

fn shard_of(name: &str, n: usize) -> usize {
    name.get(..8).and_then(|h| u32::from_str_radix(h, 16).ok()).map_or(0, |h| h as usize % n)
}

fn load_sharded(
    library: &'static Library,
    name: PCWSTR,
    text: &str,
    load: impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let copies = shards(library);
    let at = shard_of(text, copies.len() + 1);
    let done = SHARD_LOADS[at].fetch_add(1, Ordering::Relaxed) + 1;
    if done.is_multiple_of(500) {
        let per: Vec<u64> = (0..=copies.len()).map(|i| SHARD_LOADS[i].load(Ordering::Relaxed)).collect();
        tracing::info!(?per, missed = SHARD_MISSES.load(Ordering::Relaxed), "host pipeline library shard loads");
    }
    if at == 0 {
        return load(&library.library, name);
    }
    load(&copies[at - 1].0, name).or_else(|_| {
        SHARD_MISSES.fetch_add(1, Ordering::Relaxed);
        load(&library.library, name)
    })
}

pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    PLACES.with(|p| {
        let p = p.borrow();
        if !p.is_empty() {
            h.update(&(p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
        }
    });
    h.finalize().to_hex()[..32].to_owned()
}

fn never_load() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_LIBRARY_LOADS").is_ok_and(|v| v.trim() == "never"))
}

thread_local! {
    static NAME_ONLY: std::cell::RefCell<Option<Option<String>>> = const { std::cell::RefCell::new(None) };
}

struct NameOnly;

impl Drop for NameOnly {
    fn drop(&mut self) {
        NAME_ONLY.with(|n| *n.borrow_mut() = None);
    }
}

pub(crate) fn name_only(f: impl FnOnce()) -> Option<String> {
    NAME_ONLY.with(|n| *n.borrow_mut() = Some(None));
    let _back = NameOnly;
    f();
    NAME_ONLY.with(|n| n.borrow_mut().take().flatten())
}

pub(crate) fn naming_only() -> bool {
    NAME_ONLY.with(|n| n.borrow().is_some())
}

pub(crate) fn pipeline(
    name: &str,
    load: impl Fn(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
    create: impl FnOnce() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let named = NAME_ONLY.with(|n| match n.borrow_mut().as_mut() {
        Some(first) => {
            first.get_or_insert_with(|| name.to_owned());
            true
        }
        None => false,
    });
    if named {
        return Err(windows::core::Error::new(windows::Win32::Foundation::E_ABORT, "named only"));
    }
    let wide = HSTRING::from(name);
    let Some(library) = library().filter(|_| !STATIC_SAMPLERS.get()) else {
        let Some(_permit) = crate::compilemem::begin(name) else {
            return Err(crate::memguard::refusal());
        };
        MADE.fetch_add(1, Ordering::Relaxed);
        return create();
    };
    let began = std::time::Instant::now();
    let (loaded, named, held, during_save) = if never_load() {
        let none = std::time::Duration::ZERO;
        (Err(windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, "LEILA_LIBRARY_LOADS=never")), none, none, false)
    } else {
        let loaded = {
            let _turn = load_turn();
            let _all = one_call();
            let _one = same_name(name);
            let named = began.elapsed();
            let _save = hold_for_save().then(|| library.saving.read().unwrap_or_else(|e| e.into_inner()));
            let held = began.elapsed();
            let during_save = SAVING.load(Ordering::Relaxed);
            let _call = call("load", name);
            let loaded = if shard_count() > 1 {
                load_sharded(library, PCWSTR(wide.as_ptr()), name, load)
            } else {
                load(&library.library, PCWSTR(wide.as_ptr()))
            };
            (loaded, named, held, during_save)
        };
        LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
        TRIMMED.store(false, Ordering::Relaxed);
        loaded
    };
    let load_took = began.elapsed();
    if load_took >= std::time::Duration::from_secs(2) {
        tracing::info!(
            name,
            ms = load_took.as_millis() as u64,
            name_wait_ms = named.as_millis() as u64,
            save_wait_ms = (held - named).as_millis() as u64,
            call_ms = (load_took - held).as_millis() as u64,
            during_save = during_save || SAVING.load(Ordering::Relaxed),
            loaded = loaded.is_ok(),
            "pipeline library: slow load"
        );
    }
    let refused = match loaded {
        Ok(pso) => {
            LOADED.fetch_add(1, Ordering::Relaxed);
            note_live(&wide, &pso);
            LOAD_US.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            crate::host::trail(|| {
                let label = LABEL.with(|l| l.borrow().clone());
                format!("pipeline library: loaded {label} in {:.1} ms", began.elapsed().as_secs_f64() * 1e3)
            });
            return Ok(pso);
        }
        Err(e) => e,
    };
    let pso = {
        let Some(_permit) = crate::compilemem::begin(name) else {
            return Err(crate::memguard::refusal());
        };
        let _call = call("make", name);
        create()?
    };
    MADE.fetch_add(1, Ordering::Relaxed);
    MAKE_US.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    crate::host::trail(|| {
        let label = LABEL.with(|l| l.borrow().clone());
        let why = if refused.code() == windows::Win32::Foundation::E_INVALIDARG {
            "not in the library yet".to_owned()
        } else {
            format!("the library did not load it: {refused}")
        };
        format!("pipeline library: made {label} in {:.1} ms ({why})", began.elapsed().as_secs_f64() * 1e3)
    });
    note_live(&wide, &pso);
    let _all = one_call();
    match library.saving.try_read() {
        Ok(_stores) => store(library, &wide, &pso),
        Err(std::sync::TryLockError::WouldBlock) if store_later() => {
            LATER.lock().unwrap_or_else(|e| e.into_inner()).push((wide, Later(pso.clone())));
        }
        Err(_) => {
            let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
            store(library, &wide, &pso);
        }
    }
    Ok(pso)
}

pub(crate) fn calls_running() -> bool {
    !CALLS.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

fn loads_running() -> bool {
    CALLS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.1 == "load")
}

fn save_after_loads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_SAVE_AFTER_LOADS").is_some_and(|v| v == "1"))
}

pub(crate) fn save_while_busy() {
    if save_after_loads() && loads_running() {
        return;
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    static EVERY: OnceLock<std::time::Duration> = OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let secs = std::env::var("LEILA_LIBRARY_SAVE_BUSY_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(180);
        std::time::Duration::from_secs(secs)
    });
    static MADE_EVERY: OnceLock<u64> = OnceLock::new();
    let made_every = *MADE_EVERY.get_or_init(|| {
        let n = std::env::var("LEILA_LIBRARY_SAVE_MADE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        if n == 0 {
            return 0;
        }
        let at_launch = library().map_or(0, |library| library._blob.bytes().len() as u64);
        if at_launch < 64 << 20 { n } else { 0 }
    });
    if made_every > 0 && library().is_some_and(|l| l.added.load(Ordering::Relaxed) >= made_every) {
        save(false);
        return;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            None => {
                *last = Some(std::time::Instant::now());
                return;
            }
            Some(t) if t.elapsed() < every => return,
            _ => *last = Some(std::time::Instant::now()),
        }
    }
    save(false);
}

fn store(library: &Library, name: &HSTRING, pso: &ID3D12PipelineState) {
    let _call = call("store", &name.to_string());
    if unsafe { library.library.StorePipeline(PCWSTR(name.as_ptr()), pso) }.is_ok() {
        library.added.fetch_add(1, Ordering::Relaxed);
    }
}

fn store_later() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_STORE_LATER").is_none_or(|v| v != "0"))
}

struct Later(ID3D12PipelineState);
unsafe impl Send for Later {}

static LATER: Mutex<Vec<(HSTRING, Later)>> = Mutex::new(Vec::new());

fn store_waiting(library: &Library) {
    let waiting = std::mem::take(&mut *LATER.lock().unwrap_or_else(|e| e.into_inner()));
    if waiting.is_empty() {
        return;
    }
    let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
    for (name, Later(pso)) in &waiting {
        store(library, name, pso);
    }
}

pub(crate) fn save(now: bool) {
    let _ = save_inner(now);
}

pub(super) fn save_preload() -> std::io::Result<()> {
    let saved = save_inner(true);
    let pending = library().map_or(0, |library| library.added.load(Ordering::Relaxed));
    check_preload_save(saved, pending)
}

fn check_preload_save(saved: std::io::Result<usize>, pending: u64) -> std::io::Result<()> {
    saved?;
    if pending > 0 {
        return Err(std::io::Error::other(format!(
            "{pending} host pipeline library entries remain unsaved"
        )));
    }
    Ok(())
}

fn save_inner(now: bool) -> std::io::Result<usize> {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    const SAVE_EVERY_PRESSURED: std::time::Duration = std::time::Duration::from_secs(600);
    let Some(dir) = DIR.get() else { return Ok(0) };
    let mut last = if now {
        LAST.lock().unwrap_or_else(|e| e.into_inner())
    } else {
        match LAST.try_lock() {
            Ok(last) => last,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(0),
        }
    };
    let every = if crate::residency::pressured() {
        SAVE_EVERY_PRESSURED
    } else {
        save_every(SAVED.load(Ordering::Relaxed).max(BLOB.load(Ordering::Relaxed)))
    };
    let quiet = save_quiet_ms();
    if !now {
        let quiet_left = (LOADED_AT.load(Ordering::Relaxed) + quiet).saturating_sub(crate::host::now_ms());
        let held = held_back(last.map(|t| t.elapsed()), every, (quiet > 0).then_some(std::time::Duration::from_millis(quiet_left)));
        if !held.is_zero() {
            if library().is_some_and(|library| library.added.load(Ordering::Relaxed) > 0) {
                follow_up(held);
            }
            return Ok(0);
        }
    }
    *last = Some(std::time::Instant::now());
    let library = library();
    if let Some(library) = library {
        store_waiting(library);
    }
    let saved = library.map_or(Ok(0), |library| save_library(library, now));
    if let Some(library) = library {
        store_waiting(library);
        if !now && library.added.load(Ordering::Relaxed) > 0 {
            follow_up(every);
        }
    }
    let bytes = match &saved {
        Ok(bytes) => *bytes,
        Err(error) => {
            tracing::warn!(%error, "host pipeline library not saved");
            0
        }
    };
    if !USED_CHANGED.swap(false, Ordering::Relaxed) && bytes == 0 {
        return saved;
    }
    let used: Vec<String> = used().iter().flatten().cloned().collect();
    let slow: Vec<String> = slow_ones().iter().flatten().map(|(key, ms)| format!("{key} {ms}")).collect();
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| write_atomically(&dir.join(SLOW_FILE), slow.join("\n").as_bytes()))
        .and_then(|()| write_atomically(&dir.join(EARLY_FILE), used.join("\n").as_bytes()));
    match written {
        Ok(()) => tracing::info!(
            bytes,
            early = used.len(),
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            load_ms_each = LOAD_US.load(Ordering::Relaxed) / LOADED.load(Ordering::Relaxed).max(1) / 1000,
            make_ms_each = MAKE_US.load(Ordering::Relaxed) / MADE.load(Ordering::Relaxed).max(1) / 1000,
            "host pipeline library saved"
        ),
        Err(error) => {
            USED_CHANGED.store(true, Ordering::Relaxed);
            tracing::warn!(%error, "shared pipeline lists not saved");
        }
    }
    saved
}

fn held_back(since: Option<std::time::Duration>, every: std::time::Duration, quiet_left: Option<std::time::Duration>) -> std::time::Duration {
    let interval = since.map_or(std::time::Duration::ZERO, |since| every.saturating_sub(since));
    interval.max(quiet_left.unwrap_or_default())
}

fn follow_up_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIBRARY_SAVE_FOLLOW").is_none_or(|v| v != "0"))
}

static FOLLOW_UP: (Mutex<Option<std::time::Instant>>, Condvar) = (Mutex::new(None), Condvar::new());

fn follow_up_at(due: Option<std::time::Instant>, at: std::time::Instant) -> std::time::Instant {
    due.map_or(at, |due| due.min(at))
}

fn follow_up(after: std::time::Duration) {
    if !follow_up_on() {
        return;
    }
    let (due, wake) = &FOLLOW_UP;
    {
        let mut due = due.lock().unwrap_or_else(|e| e.into_inner());
        *due = Some(follow_up_at(*due, std::time::Instant::now() + after));
    }
    wake.notify_all();
    static SAVER: std::sync::Once = std::sync::Once::new();
    SAVER.call_once(|| {
        let spawned = std::thread::Builder::new().name("leila-pipelines-save-due".into()).spawn(|| {
            let (due, wake) = &FOLLOW_UP;
            loop {
                {
                    let mut due = due.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        let at = *due;
                        match at {
                            None => due = wake.wait(due).unwrap_or_else(|e| e.into_inner()),
                            Some(at) => {
                                let now = std::time::Instant::now();
                                if at <= now {
                                    *due = None;
                                    break;
                                }
                                due = wake.wait_timeout(due, at - now).unwrap_or_else(|e| e.into_inner()).0;
                            }
                        }
                    }
                }
                if super::make::waiting() > 0 {
                    continue;
                }
                if loads_running() {
                    follow_up(std::time::Duration::from_secs(1));
                    continue;
                }
                tracing::info!("host pipeline library: the save its interval held back (LEILA_LIBRARY_SAVE_FOLLOW=0: not)");
                save(false);
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "no follow-up pipeline library saves");
        }
    });
}

fn save_library(library: &Library, now: bool) -> std::io::Result<usize> {
    let Some(dir) = library.cache.as_deref() else { return Ok(0) };
    let _all = one_call();
    let _alone = library.saving.write().unwrap_or_else(|e| e.into_inner());
    if COMPACTED.load(Ordering::Relaxed) || library.added.load(Ordering::Relaxed) == 0 {
        return Ok(0);
    }
    std::fs::create_dir_all(dir)?;
    let wait = std::time::Duration::from_secs(if now { 30 } else { 0 });
    let Some(_writer) = writer(dir, wait) else {
        tracing::warn!("host pipeline library not saved this time: could not acquire the writer lock");
        return Ok(0);
    };
    let tmp = dir.join(format!("host-pipelines.tmp-{}", std::process::id()));
    let size = unsafe { library.library.GetSerializedSize() };
    let serialised = {
        let _call = call("serialise", "the whole library");
        SAVING.store(true, Ordering::Relaxed);
        let result = serialise(&library.library, &tmp, size);
        SAVING.store(false, Ordering::Relaxed);
        result
    };
    let in_place = match serialised.and_then(|()| replace_library(dir, &tmp)) {
        Ok(in_place) => in_place,
        Err(error) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(error);
        }
    };
    library.added.store(0, Ordering::Relaxed);
    SAVED.store(size as u64, Ordering::Relaxed);
    if in_place && library.mapped_scoped {
        REPLACED[1].store(crate::host::now_ms(), Ordering::Relaxed);
        REPLACED[0].fetch_add(1, Ordering::Relaxed);
    }
    crate::host::trail(|| {
        format!(
            "pipeline library: saved {size} bytes, {}",
            if in_place { "renamed over the library's file" } else { "left beside the library's file for the next start" }
        )
    });
    Ok(size)
}

struct LivePipelines<T> {
    by_name: std::collections::BTreeMap<HSTRING, T>,
    again: usize,
}

impl<T> LivePipelines<T> {
    const fn new() -> Self {
        Self { by_name: std::collections::BTreeMap::new(), again: 0 }
    }

    fn record(&mut self, name: &HSTRING, make: impl FnOnce() -> T) -> bool {
        if self.by_name.contains_key(name) {
            self.again += 1;
            return false;
        }
        self.by_name.insert(name.clone(), make());
        true
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.by_name.len()
    }

    #[cfg(test)]
    fn again(&self) -> usize {
        self.again
    }

    fn take(&mut self) -> (Vec<(HSTRING, T)>, usize) {
        let entries = std::mem::take(&mut self.by_name).into_iter().collect();
        let again = std::mem::take(&mut self.again);
        (entries, again)
    }
}

static LIVE: Mutex<LivePipelines<Later>> = Mutex::new(LivePipelines::new());
static COMPACTED: AtomicBool = AtomicBool::new(false);

fn note_live(name: &HSTRING, pso: &ID3D12PipelineState) {
    if keep_bytes() != 0 {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).record(name, || Later(pso.clone()));
    }
}

fn keep_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("LEILA_LIBRARY_KEEP_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(3072) << 20
    })
}

const COMPACT_LEAST: usize = 1000;

fn keep_least_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("LEILA_LIBRARY_KEEP_MIN_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(600) * 1000
    })
}

fn compacts(bytes: u64, used: usize, keep: u64, ran_ms: u64, least_ms: u64) -> bool {
    keep != 0 && bytes > keep && used >= COMPACT_LEAST && ran_ms >= least_ms
}

#[derive(Debug, Default, PartialEq)]
struct Rebuilt {
    kept: usize,
    again: usize,
    refused: usize,
}

fn rebuild(
    device: &ID3D12Device1,
    live: &[(HSTRING, Later)],
) -> windows::core::Result<(ID3D12PipelineLibrary1, Rebuilt)> {
    let fresh: ID3D12PipelineLibrary1 = unsafe { device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(&[])?.cast()? };
    let mut seen = HashSet::new();
    let mut rebuilt = Rebuilt::default();
    for (name, Later(pso)) in live {
        if !seen.insert(name.to_string()) {
            rebuilt.again += 1;
            continue;
        }
        if unsafe { fresh.StorePipeline(PCWSTR(name.as_ptr()), pso) }.is_ok() {
            rebuilt.kept += 1;
        } else {
            rebuilt.refused += 1;
        }
    }
    Ok((fresh, rebuilt))
}

#[derive(Debug, PartialEq, Eq)]
enum CompactWrite<T> {
    Written(T),
    Locked,
}

fn compact_to_dir<T>(
    target: &std::path::Path,
    wait: std::time::Duration,
    compacted: &AtomicBool,
    write_tmp: impl FnOnce(&std::path::Path) -> std::io::Result<T>,
) -> std::io::Result<CompactWrite<T>> {
    std::fs::create_dir_all(target)?;
    let Some(_lock) = writer(target, wait) else {
        return Ok(CompactWrite::Locked);
    };
    let tmp = target.join(LIBRARY_FILE).with_extension("tmp");
    let value = match write_tmp(&tmp) {
        Ok(value) => value,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = replace_library(target, &tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    compacted.store(true, Ordering::Relaxed);
    Ok(CompactWrite::Written(value))
}

fn compact() {
    let (Some(library), Some(host)) = (library(), crate::host::host()) else {
        return;
    };
    let Some(dir) = library.cache.as_deref() else { return };
    let Ok(device) = host.device.cast::<ID3D12Device1>() else { return };
    let (live, skipped_again) = LIVE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let _all = one_call();
    let _alone = library.saving.write().unwrap_or_else(|e| e.into_inner());
    let before = unsafe { library.library.GetSerializedSize() } as u64;
    let ran_ms = crate::host::now_ms();
    if !compacts(before, live.len(), keep_bytes(), ran_ms, keep_least_ms()) {
        if keep_bytes() != 0 && before > keep_bytes() {
            tracing::info!(
                bytes = before,
                used = live.len(),
                ran_s = ran_ms / 1000,
                least_s = keep_least_ms() / 1000,
                "host pipeline library not rebuilt: this run used too few pipelines or was shorter than LEILA_LIBRARY_KEEP_MIN_S"
            );
        }
        return;
    }
    let wait = std::time::Duration::from_secs(30);
    let written = compact_to_dir(dir, wait, &COMPACTED, |tmp| {
        let _call = call("rebuild", "the whole library");
        let (fresh, rebuilt) = rebuild(&device, &live).map_err(|e| std::io::Error::other(e.to_string()))?;
        let size = unsafe { fresh.GetSerializedSize() };
        serialise(&fresh, tmp, size)?;
        Ok((rebuilt, size))
    });
    match written {
        Ok(CompactWrite::Written((Rebuilt { kept, again, refused }, size))) => {
            library.added.store(0, Ordering::Relaxed);
            SAVED.store(size as u64, Ordering::Relaxed);
            if !dir.join(NEXT_FILE).exists() && library.mapped_scoped {
                REPLACED[1].store(crate::host::now_ms(), Ordering::Relaxed);
                REPLACED[0].fetch_add(1, Ordering::Relaxed);
            }
            tracing::info!(
                before,
                after = size,
                kept,
                again = again + skipped_again,
                refused,
                "host pipeline library rebuilt with the pipelines this run used (LEILA_LIBRARY_KEEP_MB=0: never)"
            );
        }
        Ok(CompactWrite::Locked) => {
            tracing::warn!("host pipeline library not rebuilt: another run is saving it");
        }
        Err(e) => tracing::warn!(error = %e, "host pipeline library not rebuilt; saved whole"),
    }
}

pub(crate) fn finish() {
    compact();
    save(true);
}

fn save_every(bytes: u64) -> std::time::Duration {
    static ASKED: OnceLock<Option<u64>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| std::env::var("LEILA_LIBRARY_SAVE_S").ok().and_then(|v| v.trim().parse().ok()));
    save_every_for(bytes, asked)
}

fn save_every_for(bytes: u64, asked: Option<u64>) -> std::time::Duration {
    const BASE_S: u64 = 20;
    const BASE_BYTES: u64 = 256 << 20;
    std::time::Duration::from_secs(asked.unwrap_or_else(|| (BASE_S * bytes / BASE_BYTES).max(BASE_S)))
}

fn serialise(library: &ID3D12PipelineLibrary1, tmp: &std::path::Path, size: usize) -> std::io::Result<()> {
    let failed = |e: windows::core::Error| std::io::Error::other(e.to_string());
    if mapped()
        && let Some(mut file) = Mapped::create(tmp, size)
    {
        return unsafe { library.Serialize(file.bytes_mut()) }.map_err(failed);
    }
    let mut bytes = zeroed(size).ok_or_else(|| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
    unsafe { library.Serialize(&mut bytes) }.map_err(failed)?;
    std::fs::write(tmp, &bytes)
}

fn zeroed(n: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, 0);
    Some(v)
}

fn replace_library(dir: &Path, tmp: &Path) -> std::io::Result<bool> {
    let next = dir.join(NEXT_FILE);
    if !next.try_exists()? && std::fs::rename(tmp, dir.join(LIBRARY_FILE)).is_ok() {
        return Ok(true);
    }
    std::fs::rename(tmp, next).map(|()| false)
}

fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::AtomicU64;
    static WRITING: Mutex<()> = Mutex::new(());
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp-{}-{n}", std::process::id()));
    let tmp = path.with_file_name(name);
    let res = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

const SLOW_FILE: &str = "slow-pipelines.txt";
pub(crate) const SLOW_MS: u64 = 1000;
static SLOW: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

fn slow_ones() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<String, u64>>> {
    let mut slow = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    if slow.is_none() {
        let listed = DIR.get().and_then(|d| std::fs::read_to_string(d.join(SLOW_FILE)).ok()).unwrap_or_default();
        *slow = Some(
            listed
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter_map(|(key, ms)| Some((key.to_owned(), ms.parse().ok()?)))
                .collect(),
        );
    }
    slow
}

pub(crate) fn slow(key: &str) -> bool {
    slow_ones().as_ref().is_some_and(|s| s.contains_key(key))
}

pub(crate) fn slow_ms(key: &str) -> u64 {
    slow_ones().as_ref().and_then(|s| s.get(key).copied()).unwrap_or(0)
}

pub(crate) fn note_time(key: &str, ms: u64) {
    if ms < SLOW_MS {
        if slow_ones().as_mut().and_then(|s| s.remove(key)).is_some() {
            USED_CHANGED.store(true, Ordering::Relaxed);
        }
        return;
    }
    let mut slow = slow_ones();
    let known = slow.get_or_insert_default().entry(key.to_owned()).or_insert(0);
    if ms > *known {
        *known = ms;
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

static USED: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static USED_CHANGED: AtomicBool = AtomicBool::new(false);

fn used() -> std::sync::MutexGuard<'static, Option<HashSet<String>>> {
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    if used.is_none() {
        let listed = DIR
            .get()
            .and_then(|d| std::fs::read_to_string(d.join(EARLY_FILE)).ok())
            .unwrap_or_default();
        let set: HashSet<String> = listed.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
        tracing::info!(pipelines = set.len(), "title pipelines to start early");
        *used = Some(set);
    }
    used
}

pub(crate) fn wanted_early(key: &str) -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    if *ALL.get_or_init(|| std::env::var_os("LEILA_EARLY_ALL").is_some_and(|v| v == "1")) {
        return true;
    }
    used().as_ref().is_some_and(|s| s.contains(key))
}

pub(crate) fn early_keys() -> HashSet<String> {
    used().clone().unwrap_or_default()
}

pub(crate) fn note_used(key: &str) -> bool {
    let mut used = used();
    let set = used.get_or_insert_with(HashSet::new);
    if set.contains(key) {
        return false;
    }
    if set.len() < EARLY_MAX && set.insert(key.to_owned()) {
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_buffer_the_host_cannot_give_is_refused() {
        assert!(zeroed(usize::MAX / 2).is_none());
        assert_eq!(zeroed(100).as_deref(), Some(&[0u8; 100][..]));
    }

    #[test]
    fn names_spread_over_the_shards() {
        let mut seen = [0u32; 4];
        for i in 0..400u32 {
            seen[shard_of(&name("graphics", &i.to_le_bytes(), &[], ""), 4)] += 1;
        }
        assert!(seen.iter().all(|&n| n > 60), "{seen:?}");
        assert_eq!(shard_of("not hex at all", 4), 0);
        assert_eq!(shard_of("ffffffff00", 1), 0);
    }

    #[test]
    fn only_large_libraries_of_runs_that_reached_the_world_are_rebuilt() {
        let gb = 1u64 << 30;
        let (long, least) = (20 * 60_000, 600_000);
        assert!(compacts(5 * gb, 2700, gb, long, least));
        assert!(!compacts(gb / 2, 2700, gb, long, least), "small enough");
        assert!(!compacts(5 * gb, 200, gb, long, least), "a run that ended at the menu");
        assert!(!compacts(5 * gb, 2700, 0, long, least), "switched off");
        assert!(!compacts(5 * gb, 4000, gb, 90_000, least), "half a minute in the world");
        assert!(compacts(5 * gb, 4000, gb, 90_000, 0), "no least time");
    }

    #[test]
    fn a_rebuilt_library_holds_the_pipelines_it_was_given() {
        const CS: &str = "#define R \"RootFlags(0)\"\n[RootSignature(R)] [numthreads(1, 1, 1)] void main() {}";
        let Some(host) = crate::host::host() else {
            return;
        };
        let device = host.device.cast::<ID3D12Device1>().unwrap();
        let code = crate::host::compile(CS, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
        let pso: ID3D12PipelineState = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
            device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .unwrap()
        };
        let name = HSTRING::from("rebuilt");
        let live = vec![(name.clone(), Later(pso.clone())), (name.clone(), Later(pso.clone()))];
        let (fresh, rebuilt) = rebuild(&device, &live).expect("rebuilt");
        assert_eq!(rebuilt, Rebuilt { kept: 1, again: 1, refused: 0 });
        assert!(unsafe { fresh.StorePipeline(PCWSTR(name.as_ptr()), &pso) }.is_err());
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("rebuilt.bin");
        let size = unsafe { fresh.GetSerializedSize() };
        serialise(&fresh, &tmp, size).unwrap();
        let reopened = open(&device, Blob::Held(std::fs::read(&tmp).unwrap())).expect("a library");
        assert!(!matches!(reopened._blob, Blob::None), "the rebuilt library was refused");
    }

    #[test]
    fn saves_of_large_libraries_wait_longer() {
        let s = |bytes, asked| save_every_for(bytes, asked).as_secs();
        assert_eq!(s(0, None), 20);
        assert_eq!(s(256 << 20, None), 20);
        assert_eq!(s(1 << 30, None), 80);
        assert_eq!(s(4_781_301_298, None), 356);
        assert_eq!(s(4_781_301_298, Some(20)), 20);
    }

    #[test]
    fn names_change_with_what_goes_into_the_pipeline() {
        let a = name("graphics", b"root", &[b"vs", b"ps"], "state");
        assert_eq!(a, name("graphics", b"root", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps2"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps"], "state2"));
        assert_ne!(a, name("graphics", b"root2", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("mesh", b"root", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vsp", b"s"], "state"));
    }

    #[test]
    fn naming_only_makes_nothing_and_ends() {
        let asked = std::cell::Cell::new(0);
        let ask = |name: &str| {
            pipeline(
                name,
                |_, _| {
                    asked.set(asked.get() + 1);
                    Err(windows::core::Error::empty())
                },
                || {
                    asked.set(asked.get() + 1);
                    Err(windows::core::Error::empty())
                },
            )
        };
        let name = name_only(|| {
            assert!(naming_only());
            assert!(ask("first").is_err());
            assert!(ask("second").is_err());
        });
        assert_eq!(name.as_deref(), Some("first"));
        assert_eq!(asked.get(), 0, "the library or the driver was asked");
        assert!(!naming_only());
        assert_eq!(name_only(|| ()), None, "nothing asked for, no name");
        let panicked = std::panic::catch_unwind(|| name_only(|| panic!("inside")));
        assert!(panicked.is_err());
        assert!(!naming_only(), "a panic left the thread naming only");
    }

    #[test]
    fn pipelines_with_static_samplers_skip_the_library() {
        let looked = std::cell::Cell::new(false);
        {
            let _guard = with_static_samplers(true, None);
            let made = pipeline(
                "with static samplers",
                |_, _| {
                    looked.set(true);
                    Err(windows::core::Error::empty())
                },
                || Err(windows::core::Error::empty()),
            );
            assert!(made.is_err());
            assert!(!looked.get(), "the library was asked");
            {
                let _inner = with_static_samplers(false, None);
                assert!(!STATIC_SAMPLERS.get());
            }
            assert!(STATIC_SAMPLERS.get());
        }
        assert!(!STATIC_SAMPLERS.get());
    }

    #[test]
    fn a_slow_pipeline_that_comes_quickly_leaves_the_slow_list() {
        let key = "a slow pipeline that comes quickly (test)";
        note_time(key, 10);
        assert!(!slow(key));
        note_time(key, SLOW_MS + 1200);
        assert!(slow(key));
        note_time(key, SLOW_MS);
        assert!(slow(key), "as long as the limit: still slow");
        note_time(key, 3);
        assert!(!slow(key));
    }

    #[test]
    fn primed_static_samplers_keep_the_library_under_their_places() {
        if static_samplers_kept().is_some() {
            return;
        }
        let plain = name("graphics", b"root", &[b"vs", b"ps"], "state");
        {
            let _guard = with_static_samplers(true, Some(&[0, 3]));
            assert!(!STATIC_SAMPLERS.get(), "skips the library");
            let at = name("graphics", b"root", &[b"vs", b"ps"], "state");
            assert_ne!(at, plain);
            {
                let _other = with_static_samplers(true, Some(&[1, 3]));
                assert_ne!(name("graphics", b"root", &[b"vs", b"ps"], "state"), at, "other places, another name");
            }
            assert_eq!(name("graphics", b"root", &[b"vs", b"ps"], "state"), at);
            {
                let _none = with_static_samplers(false, None);
                assert_eq!(name("graphics", b"root", &[b"vs", b"ps"], "state"), plain);
            }
        }
        assert_eq!(name("graphics", b"root", &[b"vs", b"ps"], "state"), plain);
    }

    #[test]
    fn a_rejected_blob_gives_an_empty_library() {
        let Some(device) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device1>().ok()) else {
            return;
        };
        let library = open(&device, Blob::Held(b"not a pipeline library".repeat(16))).expect("an empty library");
        assert!(unsafe { library.library.GetSerializedSize() } > 0);
        assert!(matches!(library._blob, Blob::None));
    }

    #[test]
    fn switching_between_hardware_and_warp_preserves_each_cache() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;

        let (hardware, warp) = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let Ok(warp) = factory.EnumWarpAdapter::<IDXGIAdapter1>() else {
                return;
            };
            let mut hardware: Option<ID3D12Device> = None;
            let mut software: Option<ID3D12Device> = None;
            let Ok(()) = D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut hardware) else {
                return;
            };
            D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_12_0, &mut software).unwrap();
            (hardware.unwrap(), software.unwrap())
        };
        let hardware_adapter = device_adapter(&hardware).expect("identify the hardware device");
        if hardware_adapter.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            return;
        }
        let warp_adapter = device_adapter(&warp).expect("identify WARP");
        if warp_adapter.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let hardware_path = adapter_dir(root.path(), &hardware_adapter);
        let warp_path = adapter_dir(root.path(), &warp_adapter);
        assert_ne!(hardware_path, warp_path);
        let save = |device: &ID3D12Device, path: &Path| {
            let mut library = open(&device.cast().unwrap(), Blob::None).expect("D3D12 pipeline library");
            library.cache = Some(path.to_path_buf());
            library.added.store(1, Ordering::Relaxed);
            assert!(save_library(&library, false).unwrap() > 0);
            std::fs::read(path.join(LIBRARY_FILE)).unwrap()
        };
        let hardware_bytes = save(&hardware, &hardware_path);
        let warp_bytes = save(&warp, &warp_path);
        for (device, path, contents) in [
            (&hardware, &hardware_path, &hardware_bytes),
            (&warp, &warp_path, &warp_bytes),
            (&hardware, &hardware_path, &hardware_bytes),
        ] {
            let (blob, save_to, scoped) = load_cache(root.path(), Some(path.clone()));
            assert_eq!(blob.bytes(), contents.as_slice());
            assert_eq!(save_to.as_ref(), Some(path));
            assert!(scoped);
            let library = open(&device.cast().unwrap(), blob).expect("reopen adapter library");
            assert_eq!(library._blob.bytes(), contents.as_slice());
        }
        eprintln!("verified D3D12 library switching between {:?} and {:?}", hardware_path.file_name(), warp_path.file_name());
        assert!(!root.path().join(LIBRARY_FILE).exists());
    }

    #[test]
    fn legacy_cache_is_read_only_and_an_unreadable_scope_is_protected() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join(LIBRARY_FILE);
        let pending = root.path().join(NEXT_FILE);
        std::fs::write(&legacy, b"old").unwrap();
        std::fs::write(&pending, b"pending").unwrap();
        let scoped = root.path().join("adapters/hardware");
        let (blob, save_to, found) = load_cache(root.path(), Some(scoped.clone()));
        assert_eq!(blob.bytes(), b"pending");
        assert_eq!(save_to.as_ref(), Some(&scoped));
        assert!(!found);
        assert_eq!(std::fs::read(&legacy).unwrap(), b"old");
        assert_eq!(std::fs::read(&pending).unwrap(), b"pending");
        assert!(load_cache(root.path(), None).1.is_none());

        std::fs::create_dir_all(scoped.join(LIBRARY_FILE)).unwrap();
        let (blob, save_to, found) = load_cache(root.path(), Some(scoped.clone()));
        assert!(blob.bytes().is_empty());
        assert!(save_to.is_none());
        assert!(!found);

        std::fs::remove_dir(scoped.join(LIBRARY_FILE)).unwrap();
        std::fs::write(scoped.join(LIBRARY_FILE), b"").unwrap();
        let (blob, save_to, found) = load_cache(root.path(), Some(scoped.clone()));
        assert!(blob.bytes().is_empty());
        assert_eq!(save_to, Some(scoped));
        assert!(found);
    }

    #[test]
    fn a_new_save_supersedes_an_existing_pending_library() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(NEXT_FILE), b"stale pending").unwrap();
        let tmp = dir.path().join("test.tmp");
        std::fs::write(&tmp, b"new").unwrap();
        assert!(!replace_library(dir.path(), &tmp).unwrap());
        assert_eq!(read_scoped(dir.path()).unwrap().unwrap().bytes(), b"new");
        assert!(!dir.path().join(NEXT_FILE).exists());
    }

    #[test]
    fn a_library_of_whole_pages_is_held_with_room_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        let pages: Vec<u8> = (0..109 * 4096u32).map(|i| (i * 3) as u8).collect();
        std::fs::write(&path, &pages).unwrap();
        let blob = read_scoped(dir.path()).unwrap().unwrap();
        let Blob::Held(bytes) = &blob else { panic!("a file of whole pages is not mapped") };
        assert_eq!(&bytes[..], &pages[..]);
        assert!(bytes.capacity() >= pages.len() + 4096);
        let odd: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        std::fs::write(&path, &odd).unwrap();
        let blob = read_scoped(dir.path()).unwrap().unwrap();
        assert!(matches!(blob, Blob::Mapped(_)) || !mapped());
        assert_eq!(blob.bytes(), &odd[..]);
    }

    #[test]
    fn the_library_file_is_mapped_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        assert!(read_scoped(dir.path()).unwrap().is_none(), "no file yet");
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(read_scoped(dir.path()).unwrap(), Some(Blob::None)), "an empty file");
        let old: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        std::fs::write(&path, &old).unwrap();
        let blob = read_scoped(dir.path()).unwrap().unwrap();
        assert!(matches!(blob, Blob::Mapped(_)) || !mapped());
        assert_eq!(blob.bytes(), &old[..]);
        let tmp = path.with_extension("tmp");
        let new: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        {
            let mut file = Mapped::create(&tmp, new.len()).expect("a new file, mapped");
            file.bytes_mut().copy_from_slice(&new);
        }
        assert_eq!(std::fs::read(&tmp).unwrap(), new);
        replace_library(dir.path(), &tmp).unwrap();
        assert!(!tmp.exists());
        assert_eq!(blob.bytes(), &old[..]);
        drop(blob);
        assert_eq!(read_scoped(dir.path()).unwrap().unwrap().bytes(), &new[..]);
        assert!(!dir.path().join(NEXT_FILE).exists());
    }

    fn pattern(at: usize, out: &mut [u8]) {
        for (i, word) in out.chunks_exact_mut(4).enumerate() {
            let v = ((at / 4 + i) as u32).wrapping_mul(2_654_435_761).wrapping_add(1);
            word.copy_from_slice(&v.to_le_bytes());
        }
    }

    fn write_uncached(path: &std::path::Path, len: usize) -> bool {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        const UNCACHED: u32 = 0x2000_0000 | 0x8000_0000;
        const CHUNK: usize = 1 << 20;
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(UNCACHED)
            .open(path)
        else {
            return false;
        };
        let mut store = vec![0u8; CHUNK + 4096];
        let start = store.as_ptr().align_offset(4096);
        for at in (0..len).step_by(CHUNK) {
            let chunk = &mut store[start..start + CHUNK];
            pattern(at, chunk);
            if file.write_all(chunk).is_err() {
                return false;
            }
        }
        true
    }

    #[test]
    fn a_replaced_library_file_still_reads_from_the_disk() {
        const LEN: usize = 8 << 20;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        if !write_uncached(&path, LEN) {
            return;
        }
        let mapped = Mapped::open_holding(&path, true).expect("the file, mapped");
        let tmp = path.with_extension("tmp");
        {
            let mut file = Mapped::create(&tmp, LEN).expect("a new file, mapped");
            file.bytes_mut().fill(0xEE);
        }
        replace_library(dir.path(), &tmp).unwrap();
        let mut expected = vec![0u8; 4096];
        for (page, bytes) in mapped.bytes().chunks(4096).enumerate() {
            pattern(page * 4096, &mut expected);
            assert!(bytes == &expected[..], "page {page} of the replaced library no longer reads as the old file");
        }
    }

    #[test]
    fn concurrent_write_atomically_never_fails_or_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("host-pipelines.bin");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let target = target.clone();
                std::thread::spawn(move || {
                    let payload = vec![b'a' + t as u8; 4096];
                    for _ in 0..30 {
                        write_atomically(&target, &payload).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let final_bytes = std::fs::read(&target).unwrap();
        assert_eq!(final_bytes.len(), 4096);
        assert!(final_bytes.iter().all(|&b| b == final_bytes[0]));
    }

    #[test]
    fn live_pipelines_deduplicates_by_name_without_pinning_duplicates() {
        use std::sync::Arc;

        let mut live: LivePipelines<Arc<u32>> = LivePipelines::new();
        let name_a = HSTRING::from("pipeline-a");
        let name_b = HSTRING::from("pipeline-b");
        let name_c = HSTRING::from("pipeline-c");

        let pso_a1 = Arc::new(1);
        let pso_a2 = Arc::new(2);
        let pso_b = Arc::new(3);
        let pso_c = Arc::new(4);

        assert!(live.record(&name_a, || Arc::clone(&pso_a1)));
        assert!(!live.record(&name_a, || Arc::clone(&pso_a2)));
        assert!(!live.record(&name_a, || Arc::clone(&pso_a1)));
        assert_eq!(live.len(), 1);
        assert_eq!(live.again(), 2);
        assert_eq!(Arc::strong_count(&pso_a1), 2, "only one ref pinned in LIVE");
        assert_eq!(Arc::strong_count(&pso_a2), 1, "duplicate handle must not be retained");

        assert!(live.record(&name_b, || Arc::clone(&pso_b)));
        assert!(live.record(&name_c, || Arc::clone(&pso_c)));
        assert_eq!(live.len(), 3);
        assert_eq!(live.again(), 2);

        let (entries, skipped_again) = live.take();
        assert_eq!(skipped_again, 2);
        assert_eq!(entries.len(), 3);
        assert_eq!(live.len(), 0);
        assert_eq!(live.again(), 0);
        drop(entries);
        assert_eq!(Arc::strong_count(&pso_a1), 1);
        assert_eq!(Arc::strong_count(&pso_b), 1);
        assert_eq!(Arc::strong_count(&pso_c), 1);
    }

    #[test]
    fn the_writer_lock_removes_unfinished_library_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["host-pipelines.tmp-1234", "host-pipelines.tmp", LIBRARY_FILE, "early-pipelines.txt"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let _lock = writer(dir.path(), std::time::Duration::ZERO).expect("acquire writer lock");
        let mut left: Vec<String> =
            std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["early-pipelines.txt", LIBRARY_FILE, LOCK_FILE]);
    }

    #[test]
    fn preload_requires_the_final_library_entries_to_be_saved() {
        assert!(check_preload_save(Ok(0), 0).is_ok(), "an already warm library needs no write");
        assert!(check_preload_save(Ok(0), 2).is_err(), "a skipped write still has pending entries");
        assert!(check_preload_save(Ok(4096), 1).is_err(), "an entry deferred during the write still needs saving");
    }

    #[test]
    fn preload_can_retry_a_failed_library_publication() {
        let Some(device) = crate::host::host().and_then(|host| host.device.cast::<ID3D12Device1>().ok()) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let cache = blocked.join("adapter");
        let mut library = open(&device, Blob::None).expect("an empty library");
        library.cache = Some(cache.clone());
        library.added.store(1, Ordering::Relaxed);

        let failed = save_library(&library, true);
        let kind = failed.as_ref().unwrap_err().kind();
        let pending = library.added.load(Ordering::Relaxed);
        assert_eq!(pending, 1);
        assert_eq!(check_preload_save(failed, pending).unwrap_err().kind(), kind);

        std::fs::remove_file(&blocked).unwrap();
        let saved = save_library(&library, true);
        assert!(check_preload_save(saved, library.added.load(Ordering::Relaxed)).is_ok());
        assert!(cache.join(LIBRARY_FILE).is_file());
    }

    #[test]
    fn compact_skips_cleanly_when_writer_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let library_path = dir.path().join(LIBRARY_FILE);
        std::fs::write(&library_path, b"original-library").unwrap();

        let held_lock = writer(dir.path(), std::time::Duration::ZERO).expect("acquire writer lock");
        let compacted = AtomicBool::new(false);
        let write_invoked = AtomicBool::new(false);

        let outcome = compact_to_dir(dir.path(), std::time::Duration::ZERO, &compacted, |tmp| {
            write_invoked.store(true, Ordering::Relaxed);
            std::fs::write(tmp, b"clobbered")
        })
        .unwrap();

        assert_eq!(outcome, CompactWrite::Locked);
        assert!(!write_invoked.load(Ordering::Relaxed), "must not rebuild or write while locked");
        assert!(!compacted.load(Ordering::Relaxed), "COMPACTED must remain false when locked");
        assert_eq!(std::fs::read(&library_path).unwrap(), b"original-library");
        assert!(!library_path.with_extension("tmp").exists());

        drop(held_lock);
        let outcome = compact_to_dir(dir.path(), std::time::Duration::ZERO, &compacted, |tmp| {
            std::fs::write(tmp, b"rebuilt-after-unlock")
        })
        .unwrap();

        assert_eq!(outcome, CompactWrite::Written(()));
        assert!(compacted.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(&library_path).unwrap(), b"rebuilt-after-unlock");
    }

    #[test]
    fn compact_cleans_up_temp_and_keeps_uncompacted_on_write_error() {
        let dir = tempfile::tempdir().unwrap();
        let library_path = dir.path().join(LIBRARY_FILE);
        std::fs::write(&library_path, b"original-library").unwrap();

        let compacted = AtomicBool::new(false);
        let res: std::io::Result<CompactWrite<()>> =
            compact_to_dir(dir.path(), std::time::Duration::ZERO, &compacted, |tmp| {
                std::fs::write(tmp, b"partial-data")?;
                Err(std::io::Error::other("simulated serialise failure"))
            });

        assert!(res.is_err());
        assert!(!compacted.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(&library_path).unwrap(), b"original-library");
        assert!(!library_path.with_extension("tmp").exists());
    }

    #[test]
    fn a_save_is_held_back_for_the_rest_of_its_interval() {
        let s = std::time::Duration::from_secs;
        assert_eq!(held_back(None, s(20), None), s(0), "none saved yet");
        assert_eq!(held_back(Some(s(5)), s(20), None), s(15));
        assert_eq!(held_back(Some(s(25)), s(20), None), s(0));
        assert_eq!(held_back(Some(s(25)), s(20), Some(s(3))), s(3), "the quiet time");
        assert_eq!(held_back(Some(s(18)), s(20), Some(s(1))), s(2));
    }

    #[test]
    fn the_earlier_follow_up_save_wins() {
        let now = std::time::Instant::now();
        let (soon, later) = (now + std::time::Duration::from_secs(2), now + std::time::Duration::from_secs(90));
        assert_eq!(follow_up_at(None, later), later);
        assert_eq!(follow_up_at(Some(soon), later), soon);
        assert_eq!(follow_up_at(Some(later), soon), soon);
    }

    #[test]
    fn a_used_key_is_new_once() {
        assert!(note_used("a-used-key-is-new-once"));
        assert!(!note_used("a-used-key-is-new-once"));
        assert!(wanted_early("a-used-key-is-new-once"));
    }
}
