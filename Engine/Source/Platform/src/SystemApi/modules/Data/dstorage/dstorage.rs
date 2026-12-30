#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use leila_formats::bcpack::{self, Tables};
use leila_gpu::mips::Destination;
use leila_gpu::pager::{Storage, storage_moved};
use leila_gpu::rank::low;

mod again;
mod destinations;
mod inflate_cache;
mod late;
mod parts;
mod stats;
mod store;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;
const WORKER_PANICKED: HRESULT = E_FAIL;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

type Factory = *const Object;

extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    let handle = super::files::open_w_as_given(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let seeks = seek_penalty(&file);
    if seeks == Some(true) {
        late::SEEKS.store(true, Ordering::Relaxed);
    }
    tracing::debug!(path = name, iid = iid_text(iid), seek_penalty = ?seeks, "dstorage: file opened");
    let id = store::FileId::of(&name, &file);
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File::new(file, seeks, id));
    put(out, file)
}

extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("LEILA_DSTORAGE_STAGING_MB")
            .or_else(|_| std::env::var("DARNER_DSTORAGE_STAGING_MB"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|mb| mb.clamp(16, 512) << 20)
    })
}

extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = staging_override().unwrap_or_else(|| u64::from(size));
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn hdd_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DSTORAGE_HDD_ORDER"))
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),
    open_file as *const (),
    create_status_array as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
    set_staging_buffer_size as *const (),
    missing::<9> as *const (),
    create_queue as *const (),
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

struct File {
    file: std::fs::File,
    readers: Mutex<Vec<std::fs::File>>,
    seeks: Option<bool>,
    no_readers: AtomicBool,
    id: Option<store::FileId>,
    len: std::sync::OnceLock<u64>,
    len_init: Mutex<()>,
    generation: u64,
}

impl File {
    fn new(file: std::fs::File, seeks: Option<bool>, id: Option<store::FileId>) -> Self {
        static OPENS: AtomicU64 = AtomicU64::new(1);
        File {
            generation: OPENS.fetch_add(1, Ordering::Relaxed),
            file,
            readers: Mutex::new(Vec::new()),
            seeks,
            no_readers: AtomicBool::new(seeks != Some(false)),
            id,
            len: std::sync::OnceLock::new(),
            len_init: Mutex::new(()),
        }
    }

    fn len(&self) -> std::io::Result<u64> {
        if let Some(&len) = self.len.get() {
            return Ok(len);
        }
        let _init = self.len_init.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&len) = self.len.get() {
            return Ok(len);
        }
        let len = self.file.metadata()?.len();
        Ok(*self.len.get_or_init(|| len))
    }

    fn reader(&self) -> Option<std::fs::File> {
        if let Some(reader) = self.readers.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Some(reader);
        }
        if self.no_readers.load(Ordering::Relaxed) {
            return None;
        }
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
        const GENERIC_READ: u32 = 0x8000_0000;
        let handle = unsafe { ReOpenFile(self.file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, 0) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            if !self.no_readers.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %std::io::Error::last_os_error(), "dstorage: reopening a file failed");
            }
            return None;
        }
        Some(unsafe { std::fs::File::from_raw_handle(handle) })
    }
}

fn volume_handle(file: &std::fs::File) -> Option<std::fs::File> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_GUID,
    };
    let mut path = vec![0u16; 512];
    loop {
        let n = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, VOLUME_NAME_GUID)
        } as usize;
        match n {
            0 => return None,
            n if n >= path.len() => path.resize(n + 1, 0),
            n => break path.truncate(n),
        }
    }
    let end = path.iter().enumerate().filter(|&(_, &c)| c == u16::from(b'\\')).nth(3)?.0;
    path.truncate(end);
    path.push(0);
    let handle = unsafe {
        CreateFileW(path.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

fn storage_query(handle: std::os::windows::io::RawHandle, property: i32, out: &mut [u8]) -> Option<u32> {
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY};
    let query = STORAGE_PROPERTY_QUERY { PropertyId: property, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let mut size = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut size,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(size)
}

fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use windows_sys::Win32::System::Ioctl::{DEVICE_SEEK_PENALTY_DESCRIPTOR, StorageDeviceSeekPenaltyProperty};
    let volume = volume_handle(file)?;
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let bytes = storage_query(
        volume.as_raw_handle(),
        StorageDeviceSeekPenaltyProperty,
        unsafe { std::slice::from_raw_parts_mut((&raw mut answer).cast::<u8>(), size_of_val(&answer)) },
    )?;
    (bytes as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

fn slow_bus(bus: Option<u32>) -> bool {
    matches!(bus, Some(3 | 7 | 11))
}

fn bus_type(file: &std::fs::File) -> Option<u32> {
    const STORAGE_DEVICE_PROPERTY: i32 = 0;
    const BUS_TYPE_AT: usize = 28;
    let volume = volume_handle(file)?;
    let mut out = [0u8; 512];
    let bytes = storage_query(volume.as_raw_handle(), STORAGE_DEVICE_PROPERTY, &mut out)? as usize;
    (bytes >= BUS_TYPE_AT + 4)
        .then(|| u32::from_le_bytes(out[BUS_TYPE_AT..BUS_TYPE_AT + 4].try_into().expect("four bytes")))
}

fn slow_drive(file: &std::fs::File) -> Option<bool> {
    let (seeks, bus) = (seek_penalty(file), bus_type(file));
    if seeks == Some(true) || slow_bus(bus) {
        return Some(true);
    }
    (seeks == Some(false) && bus.is_some()).then_some(false)
}

pub(super) fn path_slow(path: &std::path::Path) -> Option<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let dir = unsafe { std::fs::File::from_raw_handle(handle) };
    slow_drive(&dir)
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),
    status_result as *const (),
]);

struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

struct Scheduler {
    lanes: Mutex<Lanes>,
    work: Condvar,
    finished: Condvar,
    help: Condvar,
    workers_started: AtomicUsize,
}

const PRIORITY_CLASSES: usize = 4;
const COST_3: [u64; 3] = [100, 10, 1];
const COST_4: [u64; PRIORITY_CLASSES] = [1000, 100, 10, 1];

fn priority4_asked(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn priority4() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| priority4_asked(std::env::var("LEILA_DSTORAGE_PRIORITY4").ok().as_deref()))
}

fn priority_class(priority: i8, four: bool) -> usize {
    priority.clamp(-1, if four { 2 } else { 1 }).wrapping_add(1) as usize
}

fn priority_cost(class: usize, four: bool) -> u64 {
    if four {
        COST_4[class.min(PRIORITY_CLASSES - 1)]
    } else {
        COST_3[class.min(COST_3.len() - 1)]
    }
}
const STAGING: u64 = 32 << 20;
const MAX_HOL_BYPASS: usize = 4;

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

const MERGE_MAX: u64 = 4 << 20;
const MERGE_GAP: u64 = 64 << 10;

fn continues(last: &Request, next: &Request) -> bool {
    let from_file = |r: &Request| r.options & MEMORY_SOURCE == 0 && r.options & PAGE_DESTINATION == 0;
    let end = last.offset.checked_add(u64::from(last.source_size));
    let Some(end) = end else { return false };
    from_file(last)
        && from_file(next)
        && last.source == next.source
        && (end..=end.saturating_add(MERGE_GAP)).contains(&next.offset)
}

fn merges() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_DSTORAGE_MERGE").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
        });
        if on {
            tracing::info!(on, "dstorage: contiguous reads of a file merged into one disk read (LEILA_DSTORAGE_MERGE)");
        }
        on
    })
}

fn read_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_READ_ORDER");
        tracing::info!(on, "dstorage: urgent reads first, small neighbours joined under load (LEILA_READ_ORDER)");
        on
    })
}

const URGENT: usize = 2;
const URGENT_ROW: usize = 3;
const SMALL_READ: u32 = 256 << 10;
const SMALL_GAP: u64 = 16 << 10;
const SMALL_SPAN: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq)]
enum Join {
    None,
    All,
    Small,
}

fn small_neighbours(last: &Request, next: &Request) -> bool {
    let end = last.offset.saturating_add(u64::from(last.source_size));
    last.source_size.max(next.source_size) <= SMALL_READ && next.offset.saturating_sub(end) <= SMALL_GAP
}

static MERGED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
static FILE_READS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static SPAN: std::cell::RefCell<Option<(usize, u64, Vec<u8>)>> = const { std::cell::RefCell::new(None) };
}

struct Lanes {
    lanes: HashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    next_seq: u64,
    staged: u64,
    staging: u64,
    hdd_order: bool,
    starved: bool,
    blocked: Option<BlockedWinner>,
    urgent: usize,
    clock: [u64; PRIORITY_CLASSES],
    now: u64,
    lane_now: [u64; PRIORITY_CLASSES],
}

struct Lane {
    class: usize,
    capacity: usize,
    clock: u64,
    unsubmitted: Vec<Command>,
    reads: VecDeque<(u64, QueuedRequest, Stamp, Option<Destination>)>,
    statuses: VecDeque<(u64, Status, std::time::Instant)>,
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

unsafe impl Send for Lane {}

struct Job {
    lane: u64,
    seq: u64,
    request: QueuedRequest,
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
}

unsafe impl Send for Job {}

#[cfg(windows)]
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0).then_some(mem.ullTotalPhys >> 30)
}

#[cfg(not(windows))]
fn total_ram_gib() -> Option<u64> {
    None
}

fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    parallelism.max(1).min(memory_cap(ram_gib))
}

fn worker_priority(translators: i32, asked: Option<&str>) -> i32 {
    const BELOW_NORMAL: i32 = -1;
    const NORMAL: i32 = 0;
    match asked.map(str::trim) {
        Some(v) if ["normal", "0", "off"].iter().any(|w| v.eq_ignore_ascii_case(w)) => NORMAL,
        Some(v) if ["translator", "above", "level", "1", "on"].iter().any(|w| v.eq_ignore_ascii_case(w)) => {
            translators.max(NORMAL)
        }
        _ => BELOW_NORMAL,
    }
}

fn storage_worker_priority() -> i32 {
    worker_priority(
        leila_gpu::list::translator_priority(),
        std::env::var("LEILA_DSTORAGE_PRIORITY").ok().as_deref(),
    )
}

fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    destinations: Default::default(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: staging_override().unwrap_or(STAGING),
                    hdd_order: hdd_order(),
                    starved: false,
                    blocked: None,
                    urgent: 0,
                    clock: [0; PRIORITY_CLASSES],
                    now: 0,
                    lane_now: [0; PRIORITY_CLASSES],
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
                help: Condvar::new(),
                workers_started: AtomicUsize::new(0),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let default_workers = dstorage_workers_for(total_ram_gib(), parallelism);
        let workers = std::env::var("LEILA_DSTORAGE_WORKERS")
            .or_else(|_| std::env::var("DARNER_DSTORAGE_WORKERS"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 64))
            .unwrap_or(default_workers);
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(|| work(scheduler))
                    .is_ok()
            })
            .count();
        scheduler.workers_started.store(started, Ordering::Release);
        tracing::debug!(workers = started, priority = storage_worker_priority(), "dstorage: workers");
        late::STARTED.store(true, Ordering::Relaxed);
        leila_gpu::hitch::storage_with(late::state);
        #[cfg(feature = "diagnostics")]
        leila_gpu::on_report(stats::report);
    });
    available(scheduler)
}

fn available(scheduler: &'static Scheduler) -> Option<&'static Scheduler> {
    (scheduler.workers_started.load(Ordering::Acquire) > 0).then_some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

fn work(scheduler: &'static Scheduler) {
    let below = storage_worker_priority();
    leila_gpu::rank::begin(below);
    let mut lanes = scheduler.lock();
    loop {
        let Some(jobs) = lanes.start_merged(scheduler) else {
            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let late = lanes.wants_help(scheduler);
        drop(lanes);
        leila_gpu::rank::begin(below);
        if late {
            call_help(scheduler);
        }
        lanes = run_merged(scheduler, jobs, execute, leila_gpu::mips::landed);
    }
}

fn call_help(scheduler: &'static Scheduler) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let processors = std::thread::available_parallelism().map_or(4, |n| n.get());
        let started = (0..late::helpers(processors))
            .filter(|i| {
                let thread = std::thread::Builder::new().name(format!("dstorage help {i}"));
                thread.spawn(move || help(scheduler)).is_ok()
            })
            .count();
        late::HELPERS.store(started as u64, Ordering::Relaxed);
        tracing::info!(started, "dstorage: helpers for batches that wait long");
    });
    scheduler.help.notify_one();
}

fn help(scheduler: &'static Scheduler) {
    let below = storage_worker_priority();
    leila_gpu::rank::begin(below);
    let mut lanes = scheduler.lock();
    loop {
        let needed = lanes.wants_help(scheduler);
        let Some(jobs) = needed.then(|| lanes.start_merged(scheduler)).flatten() else {
            lanes = scheduler.help.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(lanes);
        leila_gpu::rank::begin(below);
        late::HELPED.fetch_add(jobs.len() as u64, Ordering::Relaxed);
        lanes = run_merged(scheduler, jobs, execute, leila_gpu::mips::landed);
    }
}

fn run_merged<'a>(
    scheduler: &'a Scheduler,
    mut jobs: Vec<Job>,
    execute: fn(&Request, Option<&Destination>) -> Result<Served, HRESULT>,
    landed: fn(Destination, bool),
) -> MutexGuard<'a, Lanes> {
    if jobs.len() > 1 {
        let (first, last) = (&jobs[0].request, &jobs[jobs.len() - 1].request);
        let start = first.offset;
        let span_len = last.offset.saturating_add(u64::from(last.source_size)).saturating_sub(start);
        if span_len <= MERGE_MAX {
            let mut span = vec![0; span_len as usize];
            let probe = Request { offset: start, source_size: span.len() as u32, ..first.request };
            if read_from(&probe, &mut span).is_ok() {
                MERGED[0].fetch_add(1, Ordering::Relaxed);
                MERGED[1].fetch_add(jobs.len() as u64, Ordering::Relaxed);
                SPAN.with(|s| *s.borrow_mut() = Some((first.source as usize, start, span)));
            }
        }
    }
    let mut lanes: Option<MutexGuard<'a, Lanes>> = None;
    for job in jobs.drain(..) {
        drop(lanes.take());
        lanes = Some(run_job(scheduler, job, execute, landed));
    }
    SPAN.with(|s| *s.borrow_mut() = None);
    say_merges();
    lanes.expect("a started run has at least one job")
}

const MERGE_REPORT_S: u64 = 60;

fn say_merges() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if last.is_some_and(|t| now.duration_since(t).as_secs() < MERGE_REPORT_S) {
        return;
    }
    let since = last.replace(now).map(|t| now.duration_since(t).as_secs_f64());
    let Some(since) = since else { return };
    let threads = scheduler().map_or(0, |s| s.workers_started.load(Ordering::Relaxed));
    late::say(since, threads);
    let (merged, served, reads) =
        (MERGED[0].load(Ordering::Relaxed), MERGED[1].load(Ordering::Relaxed), FILE_READS.load(Ordering::Relaxed));
    tracing::info!(
        disk_reads = reads,
        served_by_merged_reads = served,
        merged_disk_reads = merged,
        "dstorage: disk reads since the start, the requests merged disk reads served, and those merged reads"
    );
}

fn run_job<'a>(
    scheduler: &'a Scheduler,
    mut job: Job,
    execute: fn(&Request, Option<&Destination>) -> Result<Served, HRESULT>,
    landed: fn(Destination, bool),
) -> MutexGuard<'a, Lanes> {
    stats::started(job.queued);
    let mut result = late::timed(late::Part::Request, || execute_guarded(&job, execute));
    if result.is_ok() {
        again::served(&job.request);
    }
    if matches!(job.into, Some(Destination::Buffer(_))) && job.staging > 0 {
        let mut lanes = scheduler.lock();
        lanes.release_staging(&mut job);
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
    }
    let landed_panicked = match job.into.take() {
        Some(into) => late::timed(late::Part::Land, || landed_guarded(&job, into, result.is_ok(), landed)),
        None => false,
    };
    if landed_panicked && result.is_ok() {
        result = Err(WORKER_PANICKED);
    }
    stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
    job.request.release_file();
    let mut lanes = scheduler.lock();
    lanes.finish(&job, result.map(drop));
    if std::mem::take(&mut lanes.starved) {
        scheduler.work.notify_all();
    }
    scheduler.finished.notify_all();
    lanes
}

fn execute_guarded(
    job: &Job,
    execute: fn(&Request, Option<&Destination>) -> Result<Served, HRESULT>,
) -> Result<Served, HRESULT> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(&job.request, job.into.as_ref()))) {
        Ok(result) => result,
        Err(payload) => {
            tracing::error!(
                lane = job.lane,
                seq = job.seq,
                options = format_args!("{:#x}", job.request.options),
                offset = job.request.offset,
                source_size = job.request.source_size,
                destination_size = job.request.destination_size,
                intermediate_size = job.request.intermediate_size,
                tag = job.request.tag,
                name = text(job.request.name),
                panic = panic_text(&*payload),
                hr = format_args!("{:#010x}", WORKER_PANICKED as u32),
                "dstorage: request panicked; failing it and keeping the worker"
            );
            Err(WORKER_PANICKED)
        }
    }
}

fn landed_guarded(job: &Job, into: Destination, ok: bool, landed: fn(Destination, bool)) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| landed(into, ok))) {
        Ok(()) => false,
        Err(payload) => {
            tracing::error!(
                lane = job.lane,
                seq = job.seq,
                ok,
                destination_size = job.request.destination_size,
                name = text(job.request.name),
                panic = panic_text(&*payload),
                hr = format_args!("{:#010x}", WORKER_PANICKED as u32),
                "dstorage: landing a read panicked; failing the request and keeping the worker"
            );
            true
        }
    }
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown".to_owned()
    }
}

impl Lanes {
    fn deep(&self, workers: usize) -> bool {
        self.lanes.values().map(|l| l.reads.len()).sum::<usize>() > workers
    }

    fn wants_help(&self, scheduler: &Scheduler) -> bool {
        late::helps() && self.late(std::time::Instant::now())
            || late::loads() && self.deep(scheduler.workers_started.load(Ordering::Relaxed))
    }

    fn least(&self, of: impl Fn(&Lane) -> bool) -> Option<(u64, u64, u64)> {
        self.lanes
            .iter()
            .filter(|(_, l)| of(l))
            .filter_map(|(&id, l)| {
                let (seq, req, _, _) = l.reads.front()?;
                Some(((self.clock[l.class], l.class, l.clock, *seq), (id, *seq, staging_bytes(req))))
            })
            .min_by_key(|&(k, _)| k)
            .map(|(_, front)| front)
    }

    fn winner(&self, first: bool) -> Option<(u64, u64, u64)> {
        if first
            && self.urgent < URGENT_ROW
            && let Some(urgent) = self.least(|l| l.class >= URGENT)
        {
            return Some(urgent);
        }
        self.least(|_| true)
    }

    fn start(&mut self) -> Option<Job> {
        self.start_with(read_order())
    }

    fn start_with(&mut self, urgent_first: bool) -> Option<Job> {
        if let Some(blocked) = self.blocked {
            let still_front = self
                .lanes
                .get(&blocked.lane)
                .and_then(|l| l.reads.front())
                .is_some_and(|(seq, ..)| *seq == blocked.seq);
            if !still_front {
                self.blocked = None;
            }
        }

        let staged = self.staged;
        let staging = self.staging;
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging;

        let (winner_id, winner_seq, winner_staging) = self.winner(urgent_first)?;

        let id = if fits(winner_staging) {
            if self.blocked.is_some_and(|b| b.seq == winner_seq) {
                self.blocked = None;
            }
            winner_id
        } else {
            let bypasses = self.blocked.map_or(0, |b| b.bypasses);
            if self.blocked.is_none_or(|b| b.seq != winner_seq) {
                self.blocked = Some(BlockedWinner {
                    lane: winner_id,
                    seq: winner_seq,
                    bypasses,
                });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                stats::refused();
                return None;
            }
            let small = |l: &Lane| l.reads.front().is_some_and(|(_, req, _, _)| fits(staging_bytes(req)));
            let Some((bypass_id, ..)) = self.least(small) else {
                self.starved = true;
                stats::refused();
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            bypass_id
        };
        let lane = self.lanes.get(&id)?;
        let class = lane.class;
        self.urgent = if class >= URGENT && self.urgent < URGENT_ROW { self.urgent + 1 } else { 0 };
        let pick = if self.hdd_order { lane.hdd_pick(self.staged, self.staging) } else { 0 };
        self.take_front(id, class, pick)
    }

    fn start_merged(&mut self, scheduler: &Scheduler) -> Option<Vec<Job>> {
        let join = if merges() {
            Join::All
        } else if read_order() && self.deep(scheduler.workers_started.load(Ordering::Relaxed)) {
            Join::Small
        } else {
            Join::None
        };
        self.start_merged_impl(join)
    }

    fn start_merged_impl(&mut self, join: Join) -> Option<Vec<Job>> {
        let first = self.start()?;
        let id = first.lane;
        let class = self.lanes.get(&id)?.class;
        let mut jobs = vec![first];
        if join == Join::None {
            return Some(jobs);
        }
        loop {
            let Some((_, next, _, _)) = self.lanes.get(&id).and_then(|l| l.reads.front()) else {
                break;
            };
            let last = &jobs[jobs.len() - 1].request;
            if !continues(last, next) || join == Join::Small && !small_neighbours(last, next) {
                break;
            }
            let Some(span) = next
                .offset
                .checked_add(u64::from(next.source_size))
                .and_then(|end| end.checked_sub(jobs[0].request.offset))
            else {
                break;
            };
            let most = if join == Join::Small { SMALL_SPAN } else { MERGE_MAX };
            if span > most || self.staged + staging_bytes(next) > self.staging {
                break;
            }
            let Some(job) = self.take_front(id, class, 0) else {
                break;
            };
            jobs.push(job);
        }
        Some(jobs)
    }

    fn take_front(&mut self, id: u64, class: usize, pick: usize) -> Option<Job> {
        let lane = self.lanes.get_mut(&id)?;
        let (seq, request, queued, into) = if pick == 0 {
            lane.reads.pop_front()?
        } else {
            lane.reads.remove(pick)?
        };
        let staging = staging_bytes(&request);
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * priority_cost(class, priority4());
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            into,
            staging,
            queued,
        })
    }

    fn release_staging(&mut self, job: &mut Job) {
        self.staged -= std::mem::take(&mut job.staging);
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    fn submit(&mut self, id: u64) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let now = Stamp::now();
        let asked = std::time::Instant::now();
        for command in lane.unsubmitted.drain(..) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => lane.reads.push_back((seq, request, now, into)),
                Command::Status(mut status) => {
                    status.submitted = now;
                    lane.statuses.push_back((seq, status, asked));
                }
            }
        }
        lane.flush();
        stats::depth(self.lanes.values().map(|l| l.reads.len()).sum());
    }
}

fn lane_class(priority: i8) -> usize {
    priority_class(priority, priority4())
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: lane_class(priority),
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    fn hdd_pick(&self, staged: u64, staging: u64) -> usize {
        let Some((_, front, _, _)) = self.reads.front() else {
            return 0;
        };
        if !seeks_penalty(front) {
            return 0;
        }
        let limit = self.statuses.front().map_or(u64::MAX, |(seq, ..)| *seq);
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging;
        let mut best: Option<(usize, (usize, u64))> = None;
        for (index, (seq, request, _, _)) in self.reads.iter().enumerate() {
            if *seq >= limit || !seeks_penalty(request) || !fits(staging_bytes(request)) {
                break;
            }
            let key = (request.source as usize, request.offset);
            if best.is_none_or(|(_, b)| key < b) {
                best = Some((index, key));
            }
        }
        best.map_or(0, |(index, _)| index)
    }

    fn flush(&mut self) {
        while let Some(&(seq, ..)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status, asked)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
            late::waited(self.class, asked.elapsed());
        }
    }
}

fn staging_bytes(request: &Request) -> u64 {
    let file = request.options & MEMORY_SOURCE == 0;
    let two_stages = request.options & ZLIB != 0 && request.options & BCPACK != 0;
    u64::from(file) * u64::from(request.source_size)
        + u64::from(two_stages) * u64::from(request.intermediate_size)
}

fn drop_unrun(command: Command) {
    if let Command::Read(_, Some(into)) = command {
        leila_gpu::mips::landed(into, false);
    }
}

fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut dropped = Vec::new();
    let mut dropped_requests = Vec::new();
    let mut lanes = scheduler.lock();
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, into) = command {
            destinations.remove(r.address_destination());
            dropped_requests.push(r);
            if let Some(into) = into {
                dropped.push(into);
            }
        }
    }
    for (_, r, _, into) in lane.reads.drain(..) {
        destinations.remove(r.address_destination());
        dropped_requests.push(r);
        if let Some(into) = into {
            dropped.push(into);
        }
    }
    lane.statuses.clear();
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
    drop(lanes);
    drop(dropped_requests);
    for into in dropped {
        leila_gpu::mips::landed(into, false);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    destination: *mut c_void,
    _page_offset: u64,
    destination_size: u32,
    source: *const c_void,
    offset: u64,
    source_size: u32,
    intermediate_size: u32,
    tag: u64,
    name: *const c_char,
}

impl Request {
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }

    fn file_source(&self) -> Option<*mut Instance<File>> {
        (self.options & !(ZLIB | BCPACK) == 0 && !self.source.is_null())
            .then(|| self.source.cast_mut().cast())
    }
}

struct QueuedRequest {
    request: Request,
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self { request }
    }

    fn release_file(&mut self) {
        if let Some(file) = self.request.file_source() {
            self.request.source = std::ptr::null();
            release(file);
        }
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.release_file();
    }
}

impl std::ops::Deref for QueuedRequest {
    type Target = Request;

    fn deref(&self) -> &Request {
        &self.request
    }
}

fn seeks_penalty(request: &Request) -> bool {
    if request.options & MEMORY_SOURCE != 0 || request.source.is_null() {
        return false;
    }
    unsafe { &*request.source.cast::<Instance<File>>() }.state.seeks == Some(true)
}

pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

const ZLIB: u64 = 1;
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;

enum Command {
    Read(QueuedRequest, Option<Destination>),
    Status(Status),
}

struct Status {
    array: Array,
    index: u32,
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| leila_gpu::mips::destination(at, len));
    if let (Some((at, len)), Some(Destination::Title)) = (request.address_destination(), &into)
        && let Some(of) = unsafe { this.as_ref() }
    {
        leila_gpu::storagelean::queued(of.state.id, at, len);
    }
    queue(this, Command::Read(QueuedRequest::new(request), into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

fn queue(this: QueueRef, command: Command) {
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    let mut lanes = scheduler.lock();
    let mut full: Option<std::time::Instant> = None;
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            drop(lanes);
            drop_unrun(command);
            return;
        };
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        if !lane.unsubmitted.is_empty() {
            lanes.submit(id);
            scheduler.work.notify_all();
            continue;
        }
        full.get_or_insert_with(std::time::Instant::now);
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    if let Some(since) = full {
        late::stood_full(since.elapsed());
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        drop(lanes);
        drop_unrun(command);
        return;
    };
    if let Command::Read(r, _) = &command { destinations.add(r.address_destination()); }
    lane.unsubmitted.push(command);
}

extern "system" fn submit(this: QueueRef) {
    let _zone = leila_tracy::zone!("dstorage: the title submits");
    let id = unsafe { &*this }.state.id;
    leila_gpu::storagelean::submitted(id);
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::trace!(commands = pending, "dstorage: submit");
    lanes.submit(id);
    scheduler.work.notify_all();
}

extern "system" fn close(this: QueueRef) {
    close_lane(unsafe { &*this }.state.id);
}

fn fail(request: &Request, hr: HRESULT, why: &str) -> HRESULT {
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}"
    );
    hr
}

fn execute(request: &Request, into: Option<&Destination>) -> Result<Served, HRESULT> {
    let _zone = leila_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        if !matches!(into, Some(Destination::Title | Destination::Buffer(_))) {
            return Err(fail(E_INVALIDARG, "copying"));
        }
        let bytes = if options & MEMORY_SOURCE == 0 {
            Some(read_file_bytes(request).map_err(|hr| fail(hr, "reading the plain source"))?)
        } else { None };
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                if let Some(data) = &bytes {
                    out.copy_from_slice(&data[..]);
                    storage_moved(Storage::Copied, data.len());
                }
                else { read_into(request, out)?; }
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    if parts::takes(request) {
        if stats::timed(Phase::Write, || parts::serve(request, into))? {
            storage_moved(Storage::Decoded, size);
        }
        return Ok(Served::Decoded);
    }
    if let Some(entry) = low(|| inflate_cache::serve(request)) {
        let entry = entry?;
        stats::timed(Phase::Write, || into_destination(request, into, size, |out| entry.fill(request, out)))?;
        storage_moved(Storage::Held, size);
        return Ok(Served::Decoded);
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    let wanted = store::wanted(request, file_id(request));
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || low(|| w.get())));
    if let (Some(wanted), Some(stored)) = (&wanted, stored) {
        let bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let n = unpacked_source(request, bc)
                .and_then(|source| unpack(request, bc, tables, &source, &mut decoded))
                .ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                storage_moved(Storage::Held, n);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let source = low(|| unpacked_source(request, bc))?;
    let mut kept = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |out| {
            let n = low(|| unpack(request, bc, tables, &source, out))?;
            storage_moved(Storage::Decoded, n);
            if let Some(wanted) = &wanted {
                kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
            }
            Ok(n)
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

const SCRATCH_RETAIN_CAP: usize = 4 << 20;

const PROCESS_SCRATCH_BUDGET: usize = 64 << 20;

static RETAINED_BYTES: AtomicUsize = AtomicUsize::new(0);

fn try_reserve_in(counter: &AtomicUsize, bytes: usize, budget: usize) -> bool {
    if bytes == 0 {
        return true;
    }
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let Some(next) = cur.checked_add(bytes) else {
            return false;
        };
        if next > budget {
            return false;
        }
        match counter.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

fn release_retained(bytes: usize) {
    if bytes > 0 {
        RETAINED_BYTES.fetch_sub(bytes, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy)]
enum ScratchSlot {
    Source,
    Intermediate,
}

struct WorkerScratch {
    source: Vec<u8>,
    intermediate: Vec<u8>,
}

impl WorkerScratch {
    const fn new() -> Self {
        Self {
            source: Vec::new(),
            intermediate: Vec::new(),
        }
    }

    fn slot_mut(&mut self, slot: ScratchSlot) -> &mut Vec<u8> {
        match slot {
            ScratchSlot::Source => &mut self.source,
            ScratchSlot::Intermediate => &mut self.intermediate,
        }
    }
}

impl Drop for WorkerScratch {
    fn drop(&mut self) {
        release_retained(self.source.capacity() + self.intermediate.capacity());
    }
}

thread_local! {
    static WORKER_SCRATCH: std::cell::RefCell<WorkerScratch> =
        const { std::cell::RefCell::new(WorkerScratch::new()) };
}

struct ScratchBuf {
    buf: Vec<u8>,
    len: usize,
    slot: ScratchSlot,
}

impl ScratchBuf {
    fn take(slot: ScratchSlot, len: usize) -> Self {
        if len == 0 {
            return Self {
                buf: Vec::new(),
                len: 0,
                slot,
            };
        }
        if len > SCRATCH_RETAIN_CAP {
            storage_moved(Storage::Zeroed, len);
            return Self {
                buf: vec![0; len],
                len,
                slot,
            };
        }
        let mut buf = WORKER_SCRATCH.with(|cell| {
            cell.try_borrow_mut()
                .map(|mut scratch| {
                    let taken = std::mem::take(scratch.slot_mut(slot));
                    release_retained(taken.capacity());
                    taken
                })
                .unwrap_or_default()
        });
        if buf.len() < len {
            if buf.capacity() < len {
                let target = len.next_power_of_two().min(SCRATCH_RETAIN_CAP);
                buf = Vec::with_capacity(target);
            }
            storage_moved(Storage::Zeroed, len - buf.len());
            buf.resize(len, 0);
        }
        Self { buf, len, slot }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.buf[..self.len]
    }

    fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
}

impl std::ops::Deref for ScratchBuf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Drop for ScratchBuf {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.buf);
        let cap = buf.capacity();
        if cap > 0 && cap <= SCRATCH_RETAIN_CAP {
            let slot = self.slot;
            let _ = WORKER_SCRATCH.try_with(|cell| {
                if let Ok(mut scratch) = cell.try_borrow_mut() {
                    let retained = scratch.slot_mut(slot);
                    let old_cap = retained.capacity();
                    if cap > old_cap || (cap == old_cap && buf.len() > retained.len()) {
                        let delta = cap - old_cap;
                        if try_reserve_in(&RETAINED_BYTES, delta, PROCESS_SCRATCH_BUDGET) {
                            *retained = buf;
                        }
                    }
                }
            });
        }
    }
}

enum SourceBytes {
    Borrowed(&'static [u8]),
    Scratch(ScratchBuf),
}

impl std::ops::Deref for SourceBytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Borrowed(bytes) => bytes,
            Self::Scratch(buf) => buf,
        }
    }
}

impl std::fmt::Debug for SourceBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SourceBytes({} bytes)", self.len())
    }
}

fn unpacked_source(request: &Request, bc: u8) -> Result<SourceBytes, HRESULT> {
    let source = read_source(request).map_err(|hr| fail(request, hr, "reading the source"))?;
    if bc != 0 && request.options & ZLIB != 0 {
        let mut packed =
            ScratchBuf::take(ScratchSlot::Intermediate, request.intermediate_size as usize);
        let n = inflate(&source, packed.as_mut_slice()).map_err(|hr| fail(request, hr, "zlib"))?;
        packed.truncate(n);
        storage_moved(Storage::Between, n);
        return Ok(SourceBytes::Scratch(packed));
    }
    Ok(source)
}

fn unpack(request: &Request, bc: u8, tables: Option<&Tables>, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => stats::timed(Phase::Unpack, || bcpack::decode(bc, source, out, tables))
            .map(|()| out.len())
            .map_err(|e| fail(request, INVALID_DATA, &e.to_string())),
        None => inflate(source, out).map_err(|hr| fail(request, hr, "zlib")),
    }
}

fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = leila_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into(source, out))
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

fn read_file_bytes(request: &Request) -> Result<ScratchBuf, HRESULT> {
    let size = request.source_size as usize;
    if size == 0 {
        return Ok(ScratchBuf::take(ScratchSlot::Source, 0));
    }
    source_inside(request)?;
    let mut bytes = ScratchBuf::take(ScratchSlot::Source, size);
    read_into(request, bytes.as_mut_slice())?;
    Ok(bytes)
}

fn source_inside(request: &Request) -> Result<(), HRESULT> {
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let file_len = state.len().map_err(|error| from_win32(&error))?;
    match request.offset.checked_add(u64::from(request.source_size)) {
        Some(end) if end <= file_len => Ok(()),
        _ => Err(END_OF_FILE),
    }
}

fn read_source(request: &Request) -> Result<SourceBytes, HRESULT> {
    let _zone = leila_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(SourceBytes::Borrowed(bytes));
    }
    Ok(SourceBytes::Scratch(read_file_bytes(request)?))
}

fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = leila_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

struct FileReadLimit {
    available: Mutex<usize>,
    ready: Condvar,
}

impl FileReadLimit {
    fn acquire(&self) -> FileReadPermit<'_> {
        let available = self.available.lock().unwrap_or_else(|e| e.into_inner());
        let mut available = self.ready.wait_while(available, |n| *n == 0).unwrap_or_else(|e| e.into_inner());
        *available -= 1;
        FileReadPermit(self)
    }
}

struct FileReadPermit<'a>(&'a FileReadLimit);

impl Drop for FileReadPermit<'_> {
    fn drop(&mut self) {
        *self.0.available.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0.ready.notify_one();
    }
}

fn parse_file_read_limit(value: Option<&str>) -> Option<usize> {
    value?.trim().parse::<usize>().ok().filter(|n| (1..=64).contains(n))
}

fn file_read_limit() -> Option<&'static FileReadLimit> {
    static LIMIT: OnceLock<Option<FileReadLimit>> = OnceLock::new();
    LIMIT
        .get_or_init(|| {
            let value = std::env::var("LEILA_DSTORAGE_FILE_READS").ok()?;
            let Some(reads) = parse_file_read_limit(Some(&value)) else {
                tracing::warn!(%value, "dstorage: LEILA_DSTORAGE_FILE_READS must be between 1 and 64");
                return None;
            };
            tracing::info!(reads, "dstorage: concurrent archive reads limited");
            Some(FileReadLimit { available: Mutex::new(reads), ready: Condvar::new() })
        })
        .as_ref()
}

fn read_retry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DSTORAGE_READ_RETRY"))
}

const RETRY_TOTAL_MS: u64 = 1000;
const RETRY_WAIT_MS: u64 = 64;
const RETRY_PIECE: usize = 64 << 10;

fn memory_short(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(8 | 1450 | 1453 | 1455))
}

fn read_whole(
    out: &mut [u8],
    retry: bool,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    mut wait: impl FnMut(u64),
) -> Result<(), HRESULT> {
    let (mut done, mut most, mut pause, mut waited) = (0, usize::MAX, 1u64, 0u64);
    while done < out.len() {
        let asked = most.min(out.len() - done);
        match read(&mut out[done..done + asked], done as u64) {
            Ok(0) => return Err(END_OF_FILE),
            Ok(n) => done += n,
            Err(error) if retry && waited < RETRY_TOTAL_MS && memory_short(&error) => {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(%error, bytes = asked, "dstorage: a read was refused for want of memory; made again (said once)");
                }
                wait(pause);
                waited += pause;
                pause = (pause * 2).min(RETRY_WAIT_MS);
                most = (asked / 2).max(RETRY_PIECE);
            }
            Err(error) => {
                if retry && memory_short(&error) {
                    tracing::warn!(%error, waited_ms = waited, "dstorage: a read failed for want of memory");
                }
                return Err(from_win32(&error));
            }
        }
    }
    Ok(())
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    let from_span = SPAN.with(|cell| {
        let span = cell.borrow();
        let (file, start, bytes) = span.as_ref()?;
        let at = request.offset.checked_sub(*start)? as usize;
        let piece = bytes.get(at..at + out.len())?;
        (*file == request.source as usize).then(|| out.copy_from_slice(piece))
    });
    if let Some(()) = from_span {
        return Ok(());
    }
    let _permit = file_read_limit().map(FileReadLimit::acquire);
    FILE_READS.fetch_add(1, Ordering::Relaxed);
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let reader = state.reader();
    let file = reader.as_ref().unwrap_or(&state.file);
    let read = late::timed(late::Part::Read, || {
        low(|| {
            read_whole(
                out,
                read_retry(),
                |piece, at| file.seek_read(piece, request.offset + at),
                |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
            )
        })
    });
    if let Some(reader) = reader {
        state.readers.lock().unwrap_or_else(|e| e.into_inner()).push(reader);
    }
    if read.is_ok() {
        storage_moved(Storage::Read, out.len());
    }
    read
}

fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = leila_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    leila_gpu::kernel_write_begins(request.destination as usize, len);
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    if let Ok(wrote) = done {
        let asked = request.destination_size as usize;
        let wrote = wrote.min(asked);
        leila_gpu::storagelean::short(request.destination as usize + wrote, asked - wrote);
    }
    leila_gpu::kernel_wrote(request.destination as usize, len);
    #[cfg(test)]
    inflate_cache::tests::NOTIFIED.set(Some((request.destination as usize, len)));
    done.map(drop)
}

static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (),
    enqueue_status as *const (),
    missing::<5> as *const (),
    submit as *const (),
    missing::<7> as *const (),
    close as *const (),
    missing::<9> as *const (),
    missing::<10> as *const (),
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn the_concurrent_read_limit_takes_only_one_to_sixty_four() {
        assert_eq!(super::parse_file_read_limit(None), None);
        assert_eq!(super::parse_file_read_limit(Some("")), None);
        assert_eq!(super::parse_file_read_limit(Some("0")), None);
        assert_eq!(super::parse_file_read_limit(Some("65")), None);
        assert_eq!(super::parse_file_read_limit(Some("two")), None);
        assert_eq!(super::parse_file_read_limit(Some("1")), Some(1));
        assert_eq!(super::parse_file_read_limit(Some(" 8 ")), Some(8));
        assert_eq!(super::parse_file_read_limit(Some("64")), Some(64));
    }

    #[test]
    fn a_storage_worker_priority_is_opt_in_and_level_with_translators() {
        const BELOW: i32 = -1;
        const NORMAL: i32 = 0;
        assert_eq!(worker_priority(1, None), BELOW);
        assert_eq!(worker_priority(2, None), BELOW);
        assert_eq!(worker_priority(0, None), BELOW);
        assert_eq!(worker_priority(1, Some("below")), BELOW);
        assert_eq!(worker_priority(1, Some("bogus")), BELOW);
        for normal in ["normal", "NORMAL", " normal ", "0", "off", "OFF"] {
            assert_eq!(worker_priority(1, Some(normal)), NORMAL, "{normal:?}");
            assert_eq!(worker_priority(2, Some(normal)), NORMAL, "{normal:?}");
        }
        for level in ["translator", "TRANSLATOR", "above", "level", "1", "on"] {
            assert_eq!(worker_priority(1, Some(level)), 1, "{level:?}");
            assert_eq!(worker_priority(2, Some(level)), 2, "{level:?}");
            assert_eq!(worker_priority(0, Some(level)), NORMAL, "{level:?}");
            assert_eq!(worker_priority(-1, Some(level)), NORMAL, "{level:?}");
        }
    }

    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|f| !f.is_null()));
        for (i, f) in spares.iter().enumerate() {
            assert!(!spares[..i].contains(f), "spare slot {} repeats", 12 + i);
        }
    }

    #[test]
    fn the_staging_gate_charges_plain_files_and_the_overlapping_decode_buffers() {
        let base = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 64 << 20,
            source: std::ptr::null(), offset: 0, source_size: 8 << 20, intermediate_size: 24 << 20,
            tag: 0, name: std::ptr::null(),
        };
        let size = |options| staging_bytes(&Request { options, ..base });
        assert_eq!(size(0) * 4, STAGING);
        assert_eq!(size(MEMORY_SOURCE), 0);
        assert_eq!(size(ZLIB), 8 << 20);
        assert_eq!(size(ZLIB | 2), STAGING);
        assert_eq!(size(MEMORY_SOURCE | ZLIB | 2), 24 << 20);
    }

    #[test]
    fn concurrent_reads_of_a_file_take_handles_of_their_own() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-readers-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File {
            file: std::fs::File::open(&path).unwrap(),
            readers: Mutex::new(Vec::new()),
            seeks: None,
            no_readers: AtomicBool::new(false),
            id: None,
            len: std::sync::OnceLock::new(),
            len_init: Mutex::new(()),
            generation: 0,
        };
        let (mut a, mut b) = (state.reader().unwrap(), state.reader().unwrap());
        let handles = [state.file.as_raw_handle(), a.as_raw_handle(), b.as_raw_handle()];
        assert!(handles[0] != handles[1] && handles[0] != handles[2] && handles[1] != handles[2]);
        use std::io::Seek;
        a.seek(std::io::SeekFrom::Start(9)).unwrap();
        assert_eq!(b.stream_position().unwrap(), 0);
        state.readers.lock().unwrap().extend([a, b]);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset: 40, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        let mut out = [0u8; 16];
        assert_eq!(read_from(&request, &mut out), Ok(()));
        assert_eq!(out[..], bytes[40..56]);
        let mut past = [0u8; 32];
        assert_eq!(read_from(&request, &mut past), Err(END_OF_FILE));
        assert_eq!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len(), 2);
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_read_refused_for_want_of_memory_is_made_again() {
        let bytes: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        let refused = |code| Err(std::io::Error::from_raw_os_error(code));
        for code in [8, 1450, 1453, 1455] {
            let (mut out, mut calls, mut waits) = (vec![0u8; bytes.len()], Vec::new(), Vec::new());
            let read = read_whole(
                &mut out,
                true,
                |piece, at| {
                    calls.push(piece.len());
                    match calls.len() {
                        1 => {
                            piece[..1000].copy_from_slice(&bytes[..1000]);
                            Ok(1000)
                        }
                        2 | 3 => refused(code),
                        _ => {
                            piece.copy_from_slice(&bytes[at as usize..at as usize + piece.len()]);
                            Ok(piece.len())
                        }
                    }
                },
                |ms| waits.push(ms),
            );
            assert_eq!(read, Ok(()));
            assert_eq!(out, bytes);
            assert_eq!(calls[..4], [200_000, 199_000, 99_500, RETRY_PIECE]);
            assert_eq!(waits, [1, 2]);
        }
        let mut waited = 0;
        let read = read_whole(&mut [0; 16], true, |_, _| refused(1450), |ms| waited += ms);
        assert_eq!(read, Err(0x8007_05AA_u32 as i32));
        assert!((RETRY_TOTAL_MS..RETRY_TOTAL_MS + RETRY_WAIT_MS).contains(&waited));
        for (retry, code) in [(true, 5), (false, 1450)] {
            let mut calls = 0;
            let read = read_whole(
                &mut [0; 16],
                retry,
                |_, _| {
                    calls += 1;
                    refused(code)
                },
                |_| panic!("waited"),
            );
            assert!(read.is_err());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn only_a_drive_known_not_to_seek_reads_side_by_side() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-seeks-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        for (seeks, side_by_side) in [(Some(false), true), (Some(true), false), (None, false)] {
            let state = File::new(std::fs::File::open(&path).unwrap(), seeks, None);
            assert_eq!(state.reader().is_some(), side_by_side, "{seeks:?}");
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            let request = Request {
                options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
                source: file.cast_const(), offset: 8, source_size: 16, intermediate_size: 0, tag: 0,
                name: std::ptr::null(),
            };
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request, &mut out), Ok(()));
            assert_eq!(out[..], bytes[8..24]);
            let kept = unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len();
            assert_eq!(kept, usize::from(side_by_side), "{seeks:?}");
            release::<File>(file.cast());
        }

        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), 0);
        let state = &unsafe { &*raw.cast::<Instance<File>>() }.state;
        assert_eq!(state.no_readers.load(Ordering::Relaxed), seek_penalty(&state.file) != Some(false));
        release::<File>(raw.cast());
        let file = std::fs::File::open(&path).unwrap();
        assert_eq!(path_slow(path.parent().unwrap()), slow_drive(&file));
        drop(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_reopened_reads_through_its_own_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("leila-dstorage-unshared-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File {
            file: std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap(),
            readers: Mutex::new(Vec::new()),
            seeks: None,
            no_readers: AtomicBool::new(false),
            id: None,
            len: std::sync::OnceLock::new(),
            len_init: Mutex::new(()),
            generation: 0,
        };
        assert!(state.reader().is_none());
        assert!(state.no_readers.load(Ordering::Relaxed));

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = |offset| Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        for _ in 0..2 {
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request(48), &mut out), Ok(()));
            assert_eq!(out[..], bytes[48..64]);
            assert_eq!(read_from(&request(56), &mut out), Err(END_OF_FILE));
        }
        assert!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().is_empty());
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }

    #[test]
    fn slow_bus_names_ata_usb_and_sata_only() {
        for bus in [Some(3), Some(7), Some(11)] {
            assert!(slow_bus(bus), "{bus:?}");
        }
        for bus in [None, Some(0), Some(1), Some(14), Some(15), Some(16), Some(17), Some(18)] {
            assert!(!slow_bus(bus), "{bus:?}");
        }
    }

    #[test]
    fn realtime_priority_lanes_have_their_own_scheduler_class() {
        assert_eq!([-1, 0, 1, 2].map(|p| priority_class(p, true)), [0, 1, 2, 3]);
        assert_eq!(priority_class(i8::MIN, true), 0);
        assert_eq!(priority_class(i8::MAX, true), 3);
        assert_eq!(COST_4.len(), PRIORITY_CLASSES);
        assert!(COST_4.windows(2).all(|w| w[0] > w[1]), "each class costs ~10x the next: {COST_4:?}");
        assert!(priority4_asked(None));
        assert!(priority4_asked(Some("on")));
        assert!(!priority4_asked(Some("0")));
        assert!(!priority4_asked(Some("off")));
        assert_ne!(priority_class(2, true), priority_class(1, true));
        assert_eq!(priority_class(2, true), 3);
        assert_eq!(Lane::new(2, 8).class, priority_class(2, priority4()));
    }

    #[test]
    fn dstorage_workers_are_capped_by_installed_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 16), 4);
        assert_eq!(dstorage_workers_for(Some(16), 16), 4);
        assert_eq!(dstorage_workers_for(Some(17), 16), 6);
        assert_eq!(dstorage_workers_for(Some(23), 16), 6);
        assert_eq!(dstorage_workers_for(Some(24), 16), 6);
        assert_eq!(dstorage_workers_for(Some(25), 16), 12);
        assert_eq!(dstorage_workers_for(Some(31), 24), 12);
        assert_eq!(dstorage_workers_for(Some(32), 16), 12);
        assert_eq!(dstorage_workers_for(Some(33), 32), 16);
        assert_eq!(dstorage_workers_for(Some(63), 32), 16);
        assert_eq!(dstorage_workers_for(Some(64), 32), 16);
        assert_eq!(dstorage_workers_for(Some(65), 32), 24);
        assert_eq!(dstorage_workers_for(Some(128), 32), 24);
        assert_eq!(dstorage_workers_for(None, 12), 8);
        assert_eq!(dstorage_workers_for(Some(32), 4), 4);
        assert_eq!(dstorage_workers_for(Some(16), 0), 1);
    }

    #[test]
    fn scheduler_is_none_when_no_worker_started() {
        let with_workers = |started| {
            Box::leak(Box::new(Scheduler {
                lanes: Mutex::new(test_lanes(32 << 20)),
                work: Condvar::new(),
                finished: Condvar::new(),
                help: Condvar::new(),
                workers_started: AtomicUsize::new(started),
            }))
        };
        let none: &'static Scheduler = with_workers(0);
        assert!(available(none).is_none());
        let some: &'static Scheduler = with_workers(1);
        assert!(std::ptr::eq(available(some).expect("a worker started"), some));
    }

    #[test]
    fn priority4_keeps_four_console_classes_and_weights() {
        assert_eq!([-1, 0, 1, 2].map(|p| priority_class(p, true)), [0, 1, 2, 3]);
        assert_eq!([-1, 0, 1, 2].map(|p| priority_class(p, false)), [0, 1, 2, 2]);
        assert_eq!(priority_class(i8::MIN, true), 0);
        assert_eq!(priority_class(i8::MAX, true), 3);
        assert_eq!([0, 1, 2, 3].map(|c| priority_cost(c, true)), [1000, 100, 10, 1]);
        assert_eq!([0, 1, 2].map(|c| priority_cost(c, false)), [100, 10, 1]);
    }

    fn test_lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            hdd_order: false,
            starved: false,
            blocked: None,
            urgent: 0,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
        }
    }

    fn test_req(source_size: u32, options: u64) -> Request {
        Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn test_file(file: usize) -> *const c_void {
        static FILES: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        *files.entry(file).or_insert_with(|| {
            let open = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
            Instance::create(Object::new("dstorage file", &FILE_VTABLE), File::new(open, None, None)) as usize
        }) as *const c_void
    }

    fn push_file_read(lanes: &mut Lanes, id: u64, file: usize, offset: u64, source_size: u32) {
        let request = Request { source: test_file(file), offset, ..test_req(source_size, 0) };
        lanes.lanes.get_mut(&id).unwrap().unsubmitted.push(Command::Read(QueuedRequest::new(request), None));
        lanes.submit(id);
    }

    fn started(lanes: &mut Lanes, n: usize) -> Vec<usize> {
        (0..n)
            .map_while(|_| {
                let job = lanes.start_with(true)?;
                lanes.finish(&job, Ok(()));
                Some(lanes.lanes[&job.lane].class)
            })
            .collect()
    }

    #[test]
    fn urgent_reads_go_first_and_nobody_waits_for_ever() {
        let mut lanes = test_lanes(16 << 20);
        for (id, priority) in [(1, -1), (2, 0), (3, 1), (4, 2)] {
            lanes.lanes.insert(id, Lane::new(priority, 8));
        }
        for _ in 0..4 {
            push_read(&mut lanes, 2, 64 << 10);
        }
        assert_eq!(started(&mut lanes, 2), [1, 1]);
        lanes.clock[3] = u64::MAX / 2;
        push_read(&mut lanes, 4, 64 << 10);
        assert_eq!(started(&mut lanes, 2), [3, 1]);

        let mut lanes = test_lanes(16 << 20);
        for (id, priority) in [(1, -1), (2, 0), (3, 1), (4, 2)] {
            lanes.lanes.insert(id, Lane::new(priority, 8));
        }
        for _ in 0..5_000 {
            push_read(&mut lanes, 3, 64 << 10);
        }
        for id in [1, 2] {
            for _ in 0..8 {
                push_read(&mut lanes, id, 64 << 10);
            }
        }
        let order = started(&mut lanes, 1_500);
        for class in [0, 1] {
            assert_eq!(order.iter().filter(|&&c| c == class).count(), 8, "class {class}");
        }
        let first = order.iter().position(|&c| c == 1).unwrap();
        assert!(order[..3].iter().all(|&c| c == 2) && first < 20, "{first}");
    }

    #[test]
    fn only_small_reads_next_to_each_other_are_joined_under_load() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(0, 32));
        let k = 64u32 << 10;
        for i in 0..20 {
            push_file_read(&mut lanes, 1, 0x1000, u64::from(i * k), k);
        }
        push_file_read(&mut lanes, 1, 0x1000, u64::from(20 * k) + (32 << 10), k);
        push_file_read(&mut lanes, 1, 0x1000, u64::from(21 * k) + (32 << 10), 1 << 20);
        assert!(lanes.deep(4) && !lanes.deep(22));
        let sizes: Vec<usize> = std::iter::from_fn(|| {
            let jobs = lanes.start_merged_impl(Join::Small)?;
            jobs.iter().for_each(|job| lanes.finish(job, Ok(())));
            Some(jobs.len())
        })
        .collect();
        assert_eq!(sizes, [16, 4, 1, 1]);
        assert_eq!(lanes.staged, 0);
    }

    #[test]
    fn start_merged_takes_the_run_of_reads_that_continue_each_other_and_stops_at_a_break() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 16));
        let k = 48 << 10;
        push_file_read(&mut lanes, 1, 0x1000, 0, k);
        push_file_read(&mut lanes, 1, 0x1000, u64::from(k), k);
        push_file_read(&mut lanes, 1, 0x1000, u64::from(2 * k) + (64 << 10), k);
        push_file_read(&mut lanes, 1, 0x2000, u64::from(4 * k), k);
        push_file_read(&mut lanes, 1, 0x1000, 0, k);
        let merged = lanes.start_merged_impl(Join::All).expect("reads queued");
        assert_eq!(
            merged.iter().map(|j| j.request.offset).collect::<Vec<_>>(),
            [0, u64::from(k), u64::from(2 * k) + (64 << 10)]
        );
        assert_eq!(lanes.staged, 3 * u64::from(k));
        let other = lanes.start_merged_impl(Join::All).expect("the other file's read");
        assert_eq!(other.len(), 1);
        let back = lanes.start_merged_impl(Join::All).expect("the read back at the start");
        assert_eq!(back.len(), 1);
        for job in merged.iter().chain(&other).chain(&back) {
            lanes.finish(job, Ok(()));
        }
        assert_eq!(lanes.staged, 0);
    }

    #[test]
    fn start_merged_stops_where_the_staging_buffer_is_full() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 16));
        let m = 1 << 20;
        for i in 0..3u64 {
            push_file_read(&mut lanes, 1, 0x1000, i * u64::from(m), m);
        }
        lanes.staging = 2 * u64::from(m) + 1;
        let merged = lanes.start_merged_impl(Join::All).expect("reads queued");
        assert_eq!(merged.len(), 2);
        assert_eq!(lanes.staged, 2 * u64::from(m));
    }

    const FILE_A: usize = 0x1000;
    const FILE_B: usize = 0x2000;
    const READ_BYTES: u32 = 48 << 10;

    fn file_read(file: usize, offset: u64, size: u32) -> Request {
        Request {
            options: ZLIB,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: size,
            source: file as *const c_void,
            offset,
            source_size: size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    #[test]
    fn a_read_that_starts_where_the_last_ends_in_the_same_file_continues_it() {
        let last = file_read(FILE_A, 0, READ_BYTES);
        let next = file_read(FILE_A, u64::from(READ_BYTES), READ_BYTES);
        assert!(continues(&last, &next));
    }

    #[test]
    fn a_read_after_a_gap_continues_only_within_the_merge_gap() {
        let last = file_read(FILE_A, 0, READ_BYTES);
        let end = u64::from(READ_BYTES);
        assert!(continues(&last, &file_read(FILE_A, end + MERGE_GAP, READ_BYTES)));
        assert!(!continues(&last, &file_read(FILE_A, end + MERGE_GAP + 1, READ_BYTES)));
    }

    #[test]
    fn reads_of_another_file_or_earlier_bytes_or_memory_do_not_continue() {
        let last = file_read(FILE_A, 1 << 20, READ_BYTES);
        assert!(!continues(&last, &file_read(FILE_B, (1 << 20) + u64::from(READ_BYTES), READ_BYTES)));
        assert!(!continues(&last, &file_read(FILE_A, 0, READ_BYTES)));
        let mut from_memory = file_read(FILE_A, (1 << 20) + u64::from(READ_BYTES), READ_BYTES);
        from_memory.options |= MEMORY_SOURCE;
        assert!(!continues(&last, &from_memory));
    }

    #[test]
    fn a_request_inside_a_merged_span_gets_exactly_its_own_bytes() {
        let span_start = 1000;
        let span: Vec<u8> = (0..=255).collect();
        SPAN.with(|s| *s.borrow_mut() = Some((FILE_A, span_start, span)));
        let request = file_read(FILE_A, span_start + 16, 8);
        let mut out = [0u8; 8];
        assert_eq!(read_from(&request, &mut out), Ok(()));
        let expected: Vec<u8> = (16..24).collect();
        assert_eq!(out.as_slice(), expected.as_slice());
        SPAN.with(|s| *s.borrow_mut() = None);
    }

    #[test]
    fn submit_keeps_command_capacity_and_global_read_order_across_batches() {
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));
        let mut capacity = None;
        let mut address = None;
        for (batch, id) in [1, 2, 1].into_iter().enumerate() {
            let lane = lanes.lanes.get_mut(&id).unwrap();
            for item in 0..4 {
                let mut request = test_req(16, 0);
                request.tag = (batch * 4 + item) as u64;
                lane.unsubmitted.push(Command::Read(QueuedRequest::new(request), None));
            }
            if id == 1 {
                let held = *capacity.get_or_insert(lane.unsubmitted.capacity());
                let at = *address.get_or_insert(lane.unsubmitted.as_ptr());
                assert_eq!(lane.unsubmitted.capacity(), held);
                assert_eq!(lane.unsubmitted.as_ptr(), at);
            }
            lanes.submit(id);
            let lane = &lanes.lanes[&id];
            assert!(lane.unsubmitted.is_empty());
            if id == 1 {
                assert_eq!(lane.unsubmitted.capacity(), capacity.unwrap());
                assert_eq!(lane.unsubmitted.as_ptr(), address.unwrap());
            }
        }
        assert_eq!(lanes.next_seq, 12);
        let mut reads: Vec<_> = lanes.lanes.values().flat_map(|lane| {
            lane.reads.iter().map(|(seq, request, _, _)| (*seq, request.tag))
        }).collect();
        reads.sort_unstable();
        assert_eq!(reads, (0..12).map(|n| (n, n)).collect::<Vec<_>>());
        lanes.submit(1);
        assert_eq!(lanes.next_seq, 12);
        assert_eq!(lanes.lanes[&1].unsubmitted.capacity(), capacity.unwrap());
    }

    fn status_array_for_test(count: u32) -> Array {
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_status_array(std::ptr::null(), count, std::ptr::null(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    fn test_status(array: Array, index: u32) -> Command {
        add_ref_instance(array);
        unsafe { &*array }.state.entries[index as usize].store(E_PENDING, Ordering::Release);
        Command::Status(Status { array, index, submitted: Stamp::now() })
    }

    #[test]
    fn helpers_are_called_only_for_a_batch_that_waits_with_reads_nobody_began() {
        use std::time::{Duration, Instant};
        let array = status_array_for_test(1);
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        let lane = lanes.lanes.get_mut(&1).unwrap();
        lane.unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
        lane.unsubmitted.push(test_status(array, 0));
        assert!(!lanes.late(Instant::now() + Duration::from_secs(1)), "not submitted yet");
        lanes.submit(1);
        let now = Instant::now();
        assert!(!lanes.late(now), "just asked");
        assert!(lanes.late(now + Duration::from_millis(30)));
        assert_eq!(lanes.waiting(now + Duration::from_secs(1)).0, 1);
        assert!(lanes.waiting(now + Duration::from_secs(1)).1 >= Duration::from_secs(1));
        let job = lanes.start().unwrap();
        assert!(!lanes.late(now + Duration::from_secs(1)), "nothing left to begin");
        lanes.finish(&job, Ok(()));
        assert_eq!(lanes.waiting(Instant::now()), (0, Duration::ZERO));
        release(array);
    }

    #[test]
    fn repeated_submit_preserves_status_boundaries_and_releases_status_ownership() {
        let array = status_array_for_test(2);
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        for _ in 0..3 {
            let lane = lanes.lanes.get_mut(&1).unwrap();
            lane.unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
            lane.unsubmitted.push(test_status(array, 0));
            lane.unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
            lane.unsubmitted.push(test_status(array, 1));
            lanes.submit(1);
            assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 3);
            let first = lanes.start().unwrap();
            let second = lanes.start().unwrap();
            lanes.finish(&second, Err(E_INVALIDARG));
            assert_eq!(status_result(array, 0), E_PENDING);
            assert_eq!(status_result(array, 1), E_PENDING);
            lanes.finish(&first, Ok(()));
            assert_eq!(status_result(array, 0), S_OK);
            assert_eq!(status_result(array, 1), E_INVALIDARG);
            assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 1);
            assert!(lanes.lanes[&1].statuses.is_empty());
            assert!(lanes.lanes[&1].running.is_empty());
        }
        release(array);
    }

    #[test]
    fn closing_unsubmitted_status_releases_ownership_without_completing_it() {
        let queue = queue_for_test();
        let array = status_array_for_test(1);
        enqueue_status(queue, array, 0);
        assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 2);
        close(queue);
        assert_eq!(status_result(array, 0), E_PENDING);
        assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 1);
        release(queue);
        release(array);
    }

    fn panicking_execute(_request: &Request, _into: Option<&Destination>) -> Result<Served, HRESULT> {
        panic!("injected execute panic");
    }

    fn succeeding_execute(_request: &Request, _into: Option<&Destination>) -> Result<Served, HRESULT> {
        Ok(Served::Plain)
    }

    fn panicking_landed(_into: Destination, _ok: bool) {
        panic!("injected landed panic");
    }

    fn quiet_landed(_into: Destination, _ok: bool) {}

    fn scheduler_with_started_read(into: Option<Destination>) -> (Scheduler, Job, Array) {
        let array = status_array_for_test(1);
        let mut lanes = test_lanes(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), into));
        lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(test_status(array, 0));
        lanes.submit(1);
        let scheduler = Scheduler {
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
            help: Condvar::new(),
            workers_started: AtomicUsize::new(1),
        };
        let mut lanes = scheduler.lock();
        let job = lanes.start().expect("the submitted read");
        assert_eq!(lanes.staged, 16);
        assert_eq!(lanes.lanes[&1].running.len(), 1);
        drop(lanes);
        (scheduler, job, array)
    }

    fn assert_lane_freed(scheduler: &Scheduler, array: Array, hr: HRESULT) {
        let lanes = scheduler.lock();
        assert_eq!(lanes.staged, 0, "the job's staging is released exactly once");
        assert!(lanes.lanes[&1].running.is_empty(), "close_lane would not wait");
        assert!(lanes.lanes[&1].statuses.is_empty(), "the status entry was written");
        assert_eq!(status_result(array, 0), hr);
    }

    #[test]
    fn a_panicking_execute_fails_the_request_and_frees_its_lane() {
        let (scheduler, job, array) = scheduler_with_started_read(None);
        drop(run_job(&scheduler, job, panicking_execute, quiet_landed));
        assert_lane_freed(&scheduler, array, WORKER_PANICKED);
        release(array);
    }

    #[test]
    fn a_panicking_landing_fails_the_request_and_frees_its_lane() {
        let (scheduler, job, array) = scheduler_with_started_read(Some(Destination::Title));
        drop(run_job(&scheduler, job, succeeding_execute, panicking_landed));
        assert_lane_freed(&scheduler, array, WORKER_PANICKED);
        release(array);
    }

    #[test]
    fn a_job_that_runs_and_lands_reports_success() {
        let (scheduler, job, array) = scheduler_with_started_read(Some(Destination::Title));
        drop(run_job(&scheduler, job, succeeding_execute, quiet_landed));
        assert_lane_freed(&scheduler, array, S_OK);
        release(array);
    }

    include!("submit_bench.rs");

    fn push_read(lanes: &mut Lanes, id: u64, source_size: u32) {
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .push(Command::Read(QueuedRequest::new(test_req(source_size, 0)), None));
        lanes.submit(id);
    }

    #[test]
    fn start_bypasses_head_of_line_blocking_across_lanes_and_allows_first_large_request() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));

        push_read(&mut lanes, 1, 20 << 20);
        let mut large = lanes.start().expect("first large request allowed");
        assert_eq!(large.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.release_staging(&mut large);
        assert_eq!(lanes.staged, 0);
        assert_eq!(large.staging, 0);
        lanes.finish(&large, Ok(()));
        assert_eq!(lanes.staged, 0);

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB request fits");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 4 << 20);

        let small = lanes.start().expect("smaller lane 2 request bypasses HoL");
        assert_eq!(small.lane, 2);
        assert_eq!(lanes.staged, 14 << 20);
        assert!(!lanes.starved);

        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        lanes.finish(&small, Ok(()));
        assert_eq!(lanes.staged, 0);
        let now_fits = lanes.start().expect("lane 1 fits once staging freed");
        assert_eq!(now_fits.lane, 1);
        lanes.finish(&now_fits, Ok(()));
    }

    #[test]
    fn start_prevents_hol_starvation_under_sustained_small_requests() {
        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(job) = lanes.start() {
                assert_eq!(job.lane, 2, "only small fitting requests may bypass hold");
                bypasses += 1;
                lanes.finish(&job, Ok(()));
                push_read(&mut lanes, 2, 2 << 20);
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("blocked large winner starts immediately after drain");
        assert_eq!(large.lane, 1);
        assert_eq!(large.staging, 12 << 20);
        lanes.finish(&large, Ok(()));

        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 8 << 20);
        let hold = lanes.start().expect("8 MiB hold starts");
        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 6 << 20);
        push_read(&mut lanes, 2, 6 << 20);

        let mut in_flight = lanes.start().expect("first 6 MiB bypasses hold");
        assert_eq!(in_flight.lane, 2);
        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 6 << 20);

        let mut total_bypasses = 1usize;
        for _ in 0..MAX_HOL_BYPASS {
            push_read(&mut lanes, 2, 6 << 20);
            if let Some(next) = lanes.start() {
                assert_eq!(next.lane, 2);
                total_bypasses += 1;
                lanes.finish(&in_flight, Ok(()));
                in_flight = next;
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(total_bypasses, MAX_HOL_BYPASS);
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&in_flight, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("12 MiB winner starts once remaining bypass drains");
        assert_eq!(large.lane, 1);
        lanes.finish(&large, Ok(()));

        let mut lanes = test_lanes(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        push_read(&mut lanes, 1, 20 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        for _ in 0..MAX_HOL_BYPASS {
            let job = lanes.start().expect("bypass within budget");
            assert_eq!(job.lane, 2);
            lanes.finish(&job, Ok(()));
            push_read(&mut lanes, 2, 2 << 20);
        }
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let oversized = lanes
            .start()
            .expect("oversized request starts when staged == 0");
        assert_eq!(oversized.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.finish(&oversized, Ok(()));

        let resumed = lanes
            .start()
            .expect("small stream resumes once oversized finishes");
        assert_eq!(resumed.lane, 2);
        lanes.finish(&resumed, Ok(()));
    }

    fn mip_buffers() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mip_handle_with_buffer(len: u64) -> (u64, *mut u8) {
        let handle = leila_gpu::mips::hand_out(&leila_gpu::mips::Range {
            kind: leila_gpu::mips::Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: len,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let ptr = leila_gpu::mips::read_into(handle, 0, len);
        leila_gpu::mips::issued(handle);
        assert!(leila_gpu::mips::reads_pending(handle));
        assert!(matches!(
            leila_gpu::mips::destination(ptr as usize, len as usize),
            Destination::Buffer(_)
        ));
        (handle, ptr)
    }

    #[test]
    fn close_lane_releases_unsubmitted_mip_destinations() {
        let _one = mip_buffers();
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        close(q);

        assert!(
            !leila_gpu::mips::reads_pending(handle),
            "closing a queue with an unsubmitted mip read must land it failed"
        );
        assert!(
            matches!(leila_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after unsubmitted read is dropped"
        );
        leila_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn close_lane_releases_submitted_unstarted_mip_destinations() {
        let _one = mip_buffers();
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let scheduler = scheduler().unwrap();

        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };

        let req = Request {
            options: 0,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        {
            let mut lanes = scheduler.lock();
            let q_id = unsafe { (*q).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }

        close(q);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }

        assert!(
            !leila_gpu::mips::reads_pending(handle),
            "closing a queue with a submitted unstarted mip read must land it failed"
        );
        assert!(
            matches!(leila_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after queued read is dropped"
        );
        leila_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn enqueue_on_closed_queue_releases_mip_destination() {
        let _one = mip_buffers();
        let q = queue_for_test();
        close(q);

        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);

        assert!(
            !leila_gpu::mips::reads_pending(handle),
            "enqueueing onto an already-closed queue must land the mip destination failed"
        );
        assert!(
            matches!(leila_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed when enqueue drops a read on a closed queue"
        );
        leila_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn hdd_order_starts_seek_penalty_reads_by_offset_within_a_batch() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-order-{}.bin", std::process::id()));
        std::fs::write(&path, vec![0u8; 1024]).unwrap();
        let offsets = [300u64, 100, 400, 200];
        for (seeks, expected) in [
            (Some(true), [100u64, 200, 300, 400]),
            (Some(false), offsets),
            (None, offsets),
        ] {
            let mut lanes = test_lanes(32 << 20);
            lanes.hdd_order = true;
            lanes.lanes.insert(1, Lane::new(0, 8));
            let state = File::new(std::fs::File::open(&path).unwrap(), seeks, None);
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            {
                let lane = lanes.lanes.get_mut(&1).unwrap();
                for offset in offsets {
                    let mut request = test_req(16, 0);
                    request.source = file.cast_const();
                    request.offset = offset;
                    lane.unsubmitted.push(Command::Read(QueuedRequest::new(request), None));
                }
                lanes.submit(1);
            }
            let mut got = Vec::new();
            let mut seqs = Vec::new();
            for _ in 0..offsets.len() {
                let job = lanes.start().expect("a submitted read starts");
                got.push(job.request.offset);
                seqs.push(job.seq);
            }
            assert_eq!(got, expected, "{seeks:?}");
            seqs.sort_unstable();
            assert_eq!(seqs, [0, 1, 2, 3]);
            assert!(lanes.lanes[&1].reads.is_empty());
            release::<File>(file.cast());
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn hdd_order_does_not_reach_past_a_status_entry() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-order-status-{}.bin", std::process::id()));
        std::fs::write(&path, vec![0u8; 1024]).unwrap();
        let array = status_array_for_test(1);
        let mut lanes = test_lanes(32 << 20);
        lanes.hdd_order = true;
        lanes.lanes.insert(1, Lane::new(0, 8));
        let state = File::new(std::fs::File::open(&path).unwrap(), Some(true), None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        {
            let lane = lanes.lanes.get_mut(&1).unwrap();
            let mut first = test_req(16, 0);
            first.source = file.cast_const();
            first.offset = 300;
            lane.unsubmitted.push(Command::Read(QueuedRequest::new(first), None));
            lane.unsubmitted.push(test_status(array, 0));
            let mut later = test_req(16, 0);
            later.source = file.cast_const();
            later.offset = 100;
            lane.unsubmitted.push(Command::Read(QueuedRequest::new(later), None));
            lanes.submit(1);
        }
        let first = lanes.start().expect("the read before the status entry starts first");
        assert_eq!(first.request.offset, 300);
        release::<File>(file.cast());
        release(array);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_past_eof_file_read_fails_without_allocating_source_size() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-eof-{}.bin", std::process::id()));
        std::fs::write(&path, b"hello").unwrap();
        let state = File::new(std::fs::File::open(&path).unwrap(), None, None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = Request {
            options: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: u32::MAX,
            source: file.cast_const(),
            offset: 2,
            source_size: u32::MAX,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert_eq!(read_file_bytes(&request).err(), Some(END_OF_FILE));
        assert_eq!(read_source(&request).unwrap_err(), END_OF_FILE);
        let in_range = Request { offset: 1, source_size: 4, ..request };
        assert_eq!(&read_file_bytes(&in_range).unwrap()[..], &b"ello"[..]);
        assert_eq!(unsafe { &*file.cast_const().cast::<Instance<File>>() }.state.len.get(), Some(&5));
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    fn open_file_for_test(path: &std::path::Path) -> *mut Instance<File> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn file_read_completes_after_title_releases_file_handle() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-file-addref-{}", std::process::id()));
        let expected: Vec<u8> = (0..64u8).map(|b| b.wrapping_mul(3).wrapping_add(7)).collect();
        std::fs::write(&path, &expected).unwrap();

        let file = open_file_for_test(&path);
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);

        let q = queue_for_test();
        let array = status_array_for_test(1);
        let mut out = [0u8; 32];
        let req = Request {
            options: 0,
            destination: out.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: out.len() as u32,
            source: file.cast(),
            offset: 16,
            source_size: out.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);

        assert_eq!(release::<File>(file), 1);

        enqueue_status(q, array, 0);
        submit(q);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !is_complete(array, 0) {
            assert!(std::time::Instant::now() < deadline, "file read did not complete in time");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        assert_eq!(status_result(array, 0), S_OK);
        assert_eq!(&out[..], &expected[16..48]);
        std::fs::remove_file(&path).unwrap();

        release(array);
        release(q);
    }

    #[test]
    fn closing_queue_and_closed_enqueue_release_file_reference() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-file-close-{}", std::process::id()));
        std::fs::write(&path, [0x5Au8; 64]).unwrap();
        let file = open_file_for_test(&path);

        let make_req = |options: u64, source_size: u32| Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: file.cast(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };

        let q1 = queue_for_test();
        enqueue_request(q1, &make_req(0, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);
        close(q1);
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        release(q1);

        let q2 = queue_for_test();
        let scheduler = scheduler().unwrap();
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };
        enqueue_request(q2, &make_req(0, source_size));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);
        {
            let mut lanes = scheduler.lock();
            let q_id = unsafe { (*q2).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }
        close(q2);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        release(q2);

        let q3 = queue_for_test();
        close(q3);
        enqueue_request(q3, &make_req(0, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);

        let q4 = queue_for_test();
        enqueue_request(q4, &make_req(MEMORY_SOURCE, 16));
        enqueue_request(q4, &make_req(PAGE_DESTINATION, 16));
        enqueue_request(q4, &make_req(1 << 23, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        close(q4);
        release(q3);
        release(q4);

        assert_eq!(release::<File>(file), 0);
        std::fs::remove_file(&path).unwrap();
    }
}

#[cfg(test)]
mod scratch_tests {
    use super::*;

    static SCRATCH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn worker_scratch_reuses_buffers_keeps_slots_disjoint_and_drops_outliers() {
        let _guard = SCRATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::spawn(|| {
            let ptr_64k = {
                let mut s = ScratchBuf::take(ScratchSlot::Source, 64 << 10);
                assert_eq!(s.len(), 64 << 10);
                s.as_mut_slice()[0] = 0xAA;
                s.as_ptr()
            };

            {
                let mut s = ScratchBuf::take(ScratchSlot::Source, 32 << 10);
                assert_eq!(s.len(), 32 << 10);
                assert_eq!(s.as_ptr(), ptr_64k);
                s.truncate(12 << 10);
                assert_eq!(s.len(), 12 << 10);
                assert_eq!(s.buf.len(), 64 << 10);
            }

            {
                let z = ScratchBuf::take(ScratchSlot::Source, 0);
                assert!(z.is_empty());
            }
            {
                let s = ScratchBuf::take(ScratchSlot::Source, 48 << 10);
                assert_eq!(s.as_ptr(), ptr_64k);
            }

            let ptr_4m = {
                let s = ScratchBuf::take(ScratchSlot::Source, 2_560 << 10);
                assert_eq!(s.len(), 2_560 << 10);
                assert!(s.buf.capacity() <= SCRATCH_RETAIN_CAP);
                s.as_ptr()
            };
            {
                let s = ScratchBuf::take(ScratchSlot::Source, 3_584 << 10);
                assert_eq!(s.len(), 3_584 << 10);
                assert_eq!(s.as_ptr(), ptr_4m);
            }

            {
                let big = ScratchBuf::take(ScratchSlot::Source, SCRATCH_RETAIN_CAP + (1 << 20));
                assert_eq!(big.len(), SCRATCH_RETAIN_CAP + (1 << 20));
                assert_ne!(big.as_ptr(), ptr_4m);
            }
            {
                let s = ScratchBuf::take(ScratchSlot::Source, 2 << 20);
                assert_eq!(s.as_ptr(), ptr_4m);
            }

            {
                let src = ScratchBuf::take(ScratchSlot::Source, 128 << 10);
                let mut mid = ScratchBuf::take(ScratchSlot::Intermediate, 256 << 10);
                assert_eq!(src.as_ptr(), ptr_4m);
                assert_ne!(src.as_ptr(), mid.as_ptr());
                mid.as_mut_slice()[0] = 0x55;
                mid.truncate(100);
                assert_eq!(mid.len(), 100);
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn failed_read_returns_scratch_safely_and_process_budget_caps_retention() {
        let _guard = SCRATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let retained_after_oversize = std::thread::spawn(|| {
            fn simulated_read(fail: bool, size: usize) -> Result<(*const u8, usize), ()> {
                let mut scratch = ScratchBuf::take(ScratchSlot::Source, size);
                let ptr = scratch.as_ptr();
                let cap = scratch.buf.capacity();
                scratch.as_mut_slice().fill(if fail { 0xCC } else { 0x42 });
                if fail {
                    return Err(());
                }
                Ok((ptr, cap))
            }

            let (ptr1, cap1) = simulated_read(false, 256 << 10).unwrap();
            assert!(RETAINED_BYTES.load(Ordering::Acquire) >= cap1);
            assert!(simulated_read(true, 256 << 10).is_err());
            let (ptr2, _) = simulated_read(false, 256 << 10).unwrap();
            assert_eq!(ptr2, ptr1, "failed read must return the scratch buffer safely for reuse");

            let before = RETAINED_BYTES.load(Ordering::Acquire);
            assert!(simulated_read(true, SCRATCH_RETAIN_CAP + (512 << 10)).is_err());
            assert!(simulated_read(false, SCRATCH_RETAIN_CAP + (512 << 10)).is_ok());
            let after = RETAINED_BYTES.load(Ordering::Acquire);
            assert_eq!(after, before, "oversized request must not change retained bytes");
            after
        })
        .join()
        .unwrap();
        assert!(RETAINED_BYTES.load(Ordering::Acquire) <= PROCESS_SCRATCH_BUDGET);
        assert!(retained_after_oversize <= PROCESS_SCRATCH_BUDGET);

        let threads = 20usize;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let b = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                {
                    let mut src = ScratchBuf::take(ScratchSlot::Source, SCRATCH_RETAIN_CAP);
                    let mut mid = ScratchBuf::take(ScratchSlot::Intermediate, SCRATCH_RETAIN_CAP);
                    src.as_mut_slice()[0] = 1;
                    mid.as_mut_slice()[0] = 2;
                }
                b.wait();
                assert!(
                    RETAINED_BYTES.load(Ordering::Acquire) <= PROCESS_SCRATCH_BUDGET,
                    "retained bytes {} exceeded process budget {}",
                    RETAINED_BYTES.load(Ordering::Acquire),
                    PROCESS_SCRATCH_BUDGET
                );
                b.wait();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(RETAINED_BYTES.load(Ordering::Acquire) <= PROCESS_SCRATCH_BUDGET);
    }

    #[test]
    fn file_length_is_asked_once_under_concurrent_reads() {
        let path = std::env::temp_dir().join(format!("leila-dstorage-len-{}.bin", std::process::id()));
        std::fs::write(&path, [7u8; 96]).unwrap();
        let state = std::sync::Arc::new(File::new(std::fs::File::open(&path).unwrap(), Some(false), None));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let state = state.clone();
                std::thread::spawn(move || state.len().unwrap())
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), 96);
        }
        assert_eq!(state.len.get(), Some(&96));
        drop(state);
        std::fs::remove_file(&path).unwrap();
    }
}
