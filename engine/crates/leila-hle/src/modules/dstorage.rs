#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::FromRawHandle;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};

use leila_formats::bcpack::{self, Tables};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const FACTORY_X: Guid = Guid::new(
    0xfb3b_54ac,
    0xbf82,
    0x463a,
    [0xb7, 0x77, 0x73, 0x19, 0x58, 0x37, 0x86, 0x4d],
);
const FACTORY_X1: Guid = Guid::new(
    0xc74c_2a5b,
    0x1e43,
    0x46a5,
    [0xa2, 0x24, 0x91, 0x16, 0x35, 0x8e, 0x11, 0x18],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    match unsafe { iid.as_ref() } {
        Some(&iid) if [FACTORY, FACTORY_X, FACTORY_X1].contains(&iid) => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            no_interface(out)
        }
    }
}

const IUNKNOWN: Guid = Guid::new(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

fn no_interface(out: Out) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_NOINTERFACE
}

extern "system" fn query_factory(this: Factory, iid: *const Guid, out: Out) -> HRESULT {
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY || iid == IUNKNOWN => put(out, this.cast_mut().cast()),
        _ => no_interface(out),
    }
}

extern "system" fn query_instance<T>(this: *const Instance<T>, iid: *const Guid, out: Out) -> HRESULT {
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == IUNKNOWN => {
            add_ref_instance(this);
            put(out, this.cast_mut().cast())
        }
        _ => no_interface(out),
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
    let handle = super::files::CreateFileW(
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
    let kept = name.clone();
    tracing::info!(path = name, iid = iid_text(iid), "dstorage: file opened");
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let files = Files::new(file, Io::chosen());
    let path = kept.encode_utf16().collect();
    let file = File { files, path, name: kept.clone() };
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), file);
    if stream_log::on() {
        stream_log::line(format_args!("F\t{:x}\t{kept}", file as usize));
    }
    WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner()).push((file as usize, kept));
    put(out, file)
}

extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::info!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let written = (0..capacity).map(|_| AtomicU64::new(0)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries, written },
    );
    put(out, array)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    options: u64,
}

const AUTO_SUBMIT_DISABLED: u64 = 1;

extern "system" fn create_queue_without_options(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    let desc = unsafe {
        QueueDesc {
            source_type: (&raw const (*desc).source_type).read(),
            capacity: (&raw const (*desc).capacity).read(),
            priority: (&raw const (*desc).priority).read(),
            name: (&raw const (*desc).name).read(),
            options: 0,
        }
    };
    new_queue(desc, iid, out)
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    new_queue(desc, iid, out)
}

fn new_queue(desc: QueueDesc, iid: *const Guid, out: Out) -> HRESULT {
    let name = text(desc.name);
    let auto_submit = desc.options & AUTO_SUBMIT_DISABLED == 0;
    tracing::info!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        options = desc.options,
        auto_submit,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let error_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize;
    let mut lane = Lane::new(desc.priority, desc.capacity);
    lane.error_event = error_event;
    lane.auto_submit = auto_submit;
    lanes.lanes.insert(id, lane);
    drop(lanes);
    let queue = Queue {
        id,
        desc,
        error_event,
    };
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), queue),
    )
}

extern "system" fn set_cpu_affinity(_: Factory, affinity: u64) -> HRESULT {
    tracing::debug!(affinity = format_args!("{affinity:#x}"), "dstorage: CPU affinity (not applied)");
    S_OK
}

extern "system" fn set_debug_flags(_: Factory, flags: u32) {
    tracing::debug!(flags = format_args!("{flags:#x}"), "dstorage: debug flags (not applied)");
}

extern "system" fn get_stats(_: Factory, out: *mut [u8; 0x100]) {
    if !out.is_null() {
        unsafe { out.write([0; 0x100]) };
    }
}

extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    static FLOOR_MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let floor = *FLOOR_MB.get_or_init(|| {
        std::env::var("LEILA_DSTORAGE_STAGING_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(256)
    }) << 20;
    tracing::info!(size, floor, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = u64::from(size).max(floor);
    }
    S_OK
}

fn staging_next() -> bool {
    static NEXT: OnceLock<bool> = OnceLock::new();
    *NEXT.get_or_init(|| {
        let on = std::env::var("LEILA_DSTORAGE_STAGING_NEXT").is_ok_and(|v| v.trim() == "1");
        tracing::info!(on, "dstorage: other lanes past a full staging (LEILA_DSTORAGE_STAGING_NEXT)");
        on
    })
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
    query_factory as *const (),
    add_ref as *const (),
    add_ref as *const (),
    create_queue_without_options as *const (),
    open_file as *const (),
    create_status_array as *const (),
    set_cpu_affinity as *const (),
    set_debug_flags as *const (),
    set_staging_buffer_size as *const (),
    get_stats as *const (),
    create_queue as *const (),
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

struct File {
    files: Files,
    name: String,
    path: Vec<u16>,
}

fn source_path(request: &Request) -> &str {
    if request.options & MEMORY_SOURCE != 0 || request.source.is_null() {
        return "";
    }
    &unsafe { &*request.source.cast::<Instance<File>>() }.state.name
}

mod native_dstorage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Io {
    One,
    Handles,
    Overlapped,
    Direct,
    Windows,
}

impl Io {
    fn chosen() -> Io {
        static CHOSEN: OnceLock<Io> = OnceLock::new();
        *CHOSEN.get_or_init(|| {
            let io = match std::env::var("LEILA_DSTORAGE_IO").as_deref().map(str::trim) {
                Ok("one") => Io::One,
                Ok("handles") => Io::Handles,
                Ok("overlapped") => Io::Overlapped,
                Ok("direct") => Io::Direct,
                Ok("windows") => Io::Windows,
                _ => Io::DEFAULT,
            };
            tracing::info!(?io, "dstorage: how files are read (LEILA_DSTORAGE_IO)");
            io
        })
    }

    const DEFAULT: Io = Io::Handles;
}

struct Files {
    first: std::fs::File,
    others: Box<[OnceLock<Option<std::fs::File>>]>,
    io: Io,
    native: OnceLock<Option<native_dstorage::NativeFile>>,
}

impl Files {
    fn new(first: std::fs::File, io: Io) -> Files {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        let others = match io {
            Io::One => 0,
            Io::Overlapped => 1,
            Io::Handles | Io::Direct | Io::Windows => workers,
        };
        Files { first, others: (0..others).map(|_| OnceLock::new()).collect(), io, native: OnceLock::new() }
    }

    #[cfg(test)]
    fn open_for_test(path: &str, io: Io) -> Files {
        Files::new(std::fs::File::open(path).unwrap(), io)
    }

    fn read_owned_at(&self, out: &mut [u8], done: usize, offset: u64) -> std::io::Result<usize> {
        const MAX_NATIVE_REQUEST: usize = 16 * 1024 * 1024;
        let remaining = &mut out[done..];
        if self.io == Io::Windows && remaining.len() > MAX_NATIVE_REQUEST {
            static ANNOUNCED: AtomicBool = AtomicBool::new(false);
            if !ANNOUNCED.swap(true, Ordering::Relaxed) {
                tracing::info!(size = remaining.len(), max = MAX_NATIVE_REQUEST,
                    "dstorage: staging request exceeds native limit; using Win32");
            }
            return self.read_at(remaining, offset);
        }
        let native = if self.io == Io::Windows {
            self.native.get_or_init(|| {
                let native = native_dstorage::NativeFile::open(&self.first);
                if native.is_none() {
                    static WARNED: AtomicBool = AtomicBool::new(false);
                    if !WARNED.swap(true, Ordering::Relaxed) {
                        tracing::warn!("dstorage: native bridge unavailable; using Win32 reads");
                    }
                } else {
                    static ANNOUNCED: AtomicBool = AtomicBool::new(false);
                    if !ANNOUNCED.swap(true, Ordering::Relaxed) {
                        if let Some((slots, wait_ms, staging_bytes)) = native.as_ref().and_then(|file| file.limits()) {
                            tracing::info!(slots, wait_ms, staging_bytes,
                                "dstorage: native bridge initialized for owned compressed-source staging; raw guest reads remain Win32");
                        } else {
                            tracing::info!("dstorage: native bridge initialized; effective limits unavailable from this bridge");
                        }
                    }
                }
                native
            }).as_ref()
        } else { None };
        if let Some(native) = native {
            NATIVE_READ_ATTEMPTS.fetch_add(1, Ordering::Relaxed);
            match native.read(remaining, offset) {
                Ok(count) => {
                    if NATIVE_READ_SUCCESSES.fetch_add(1, Ordering::Relaxed) == 0 {
                        tracing::info!("dstorage: first native staging read succeeded");
                    }
                    log_native_completion();
                    return Ok(count);
                }
                Err(hr) => {
                    NATIVE_READ_FALLBACKS.fetch_add(1, Ordering::Relaxed);
                    match hr as u32 {
                        0x8007_00aa => {
                            if NATIVE_READ_BUSY.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::info!("dstorage: native staging busy; using Win32 fallback while slots are full");
                            }
                        }
                        0x8007_05b4 => {
                            if NATIVE_READ_TIMEOUTS.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::warn!(hr, "dstorage: native staging timed out; disabling native reads and using Win32");
                            }
                        }
                        0x8000_4004 => {
                            if NATIVE_READ_ABORTS.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::warn!(hr, "dstorage: native staging aborted or disabled; using Win32 reads");
                            }
                        }
                        _ => {
                            if NATIVE_READ_ERRORS.fetch_add(1, Ordering::Relaxed) == 0 {
                                tracing::warn!(hr, "dstorage: native staging read failed; retrying with Win32 reads");
                            }
                        }
                    }
                }
            }
        }
        if native.is_some() {
            log_native_completion();
        }
        self.read_at(remaining, offset)
    }

    fn read_at(&self, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED};
        let flags = match self.io {
            Io::One | Io::Handles | Io::Windows => 0,
            Io::Overlapped => FILE_FLAG_OVERLAPPED,
            Io::Direct => FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING,
        };
        let other = match self.others.len() {
            0 => None,
            n => self.others[this_thread() % n].get_or_init(|| reopen(&self.first, flags)).as_ref(),
        };
        match (other, self.io) {
            (Some(file), Io::Overlapped) => read_overlapped(file, out, offset),
            (Some(file), Io::Direct) => read_direct(file, out, offset),
            (file, _) => file.unwrap_or(&self.first).seek_read(out, offset),
        }
    }
}

fn this_thread() -> usize {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        static NUMBER: usize = NEXT.fetch_add(1, Ordering::Relaxed) as usize;
    }
    NUMBER.with(|n| *n)
}

fn reopen(file: &std::fs::File, flags: u32) -> Option<std::fs::File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile};
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let handle = unsafe { ReOpenFile(file.as_raw_handle(), GENERIC_READ, share, flags) };
    if handle == INVALID_HANDLE_VALUE {
        tracing::warn!(error = %std::io::Error::last_os_error(), flags, "dstorage: a file could not be opened again");
        return None;
    }
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

fn read_overlapped(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    thread_local! {
        static DONE: Event =
            Event(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
    }
    DONE.with(|done| {
        if done.0.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut overlapped = OVERLAPPED { hEvent: done.0, ..Default::default() };
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let len = out.len().min(1 << 30) as u32;
        let mut n = 0;
        let mut read = unsafe {
            ReadFile(file.as_raw_handle(), out.as_mut_ptr(), len, std::ptr::null_mut(), &mut overlapped)
        } != 0;
        let mut error = std::io::Error::last_os_error();
        if read || error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
            read = unsafe { GetOverlappedResult(file.as_raw_handle(), &overlapped, &mut n, 1) } != 0;
            error = std::io::Error::last_os_error();
        }
        match error.raw_os_error() {
            _ if read => Ok(n as usize),
            Some(code) if code == ERROR_HANDLE_EOF as i32 => Ok(0),
            _ => Err(error),
        }
    })
}

fn read_direct(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    const SECTOR: usize = 4096;
    const MOST: usize = 1 << 20;
    let sector = SECTOR as u64;
    if offset.is_multiple_of(sector) && out.len().is_multiple_of(SECTOR) && (out.as_ptr() as usize).is_multiple_of(SECTOR) {
        return read_overlapped(file, out, offset);
    }
    thread_local! {
        static BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; MOST + SECTOR]);
    }
    BUFFER.with_borrow_mut(|buffer| {
        let skip = buffer.as_ptr().align_offset(SECTOR);
        let before = (offset % sector) as usize;
        let len = (before + out.len()).next_multiple_of(SECTOR).min(MOST);
        let aligned = &mut buffer[skip..skip + len];
        let read = read_overlapped(file, aligned, offset - before as u64)?;
        let n = read.saturating_sub(before).min(out.len());
        out[..n].copy_from_slice(&aligned[before..before + n]);
        Ok(n)
    })
}

type FileRef = *const Instance<File>;

extern "system" fn close_file(_: FileRef) {
    tracing::debug!("dstorage: file closed by the title (handles kept until released)");
}

extern "system" fn file_handle(this: FileRef) -> HANDLE {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let first = unsafe { &*this }.state.files.first.as_raw_handle();
    let mut out: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        DuplicateHandle(GetCurrentProcess(), first, GetCurrentProcess(), &mut out, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "dstorage: GetHandle failed");
        return std::ptr::null_mut();
    }
    out
}

static FILE_VTABLE: Methods<12> = Methods([
    query_instance::<File> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    close_file as *const (),
    file_handle as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
    missing::<8> as *const (),
    missing::<9> as *const (),
    missing::<10> as *const (),
    missing::<11> as *const (),
]);

struct StatusArray {
    entries: Box<[AtomicI32]>,
    written: Box<[AtomicU64]>,
}

type Array = *mut Instance<StatusArray>;

extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

extern "system" fn is_complete(this: Array, index: u32) -> bool {
    let mut done = status_result(this, index) != E_PENDING;
    if !done && poll_wait() > 0 {
        done = wait_written(this, index, poll_wait());
    }
    if done && stream_log::on() {
        let written = &unsafe { &*this }.state.written;
        if let Some(at) = written.get(index as usize).map(|w| w.swap(0, Ordering::Relaxed)).filter(|&at| at != 0) {
            stream_log::line(format_args!("P\t{:x}\t{at}\t{}", this as usize, stream_log::now()));
        }
    }
    done
}

fn poll_wait() -> u64 {
    static WAIT: OnceLock<u64> = OnceLock::new();
    *WAIT.get_or_init(|| {
        let us = std::env::var("LEILA_DSTORAGE_POLL_WAIT_US")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .min(2000);
        tracing::info!(us, "dstorage: a pending status poll waits (LEILA_DSTORAGE_POLL_WAIT_US)");
        us
    })
}

static WRITTEN: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

fn wake_pollers() {
    drop(WRITTEN.0.lock());
    WRITTEN.1.notify_all();
}

fn wait_written(this: Array, index: u32, us: u64) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_micros(us);
    let mut guard = WRITTEN.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if status_result(this, index) != E_PENDING {
            return true;
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        guard = WRITTEN.1.wait_timeout(guard, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

static STATUS_VTABLE: Methods<8> = Methods([
    query_instance::<StatusArray> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),
    status_result as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

struct Queue {
    id: u64,
    desc: QueueDesc,
    error_event: usize,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
        if self.error_event != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.error_event as HANDLE) };
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ErrorRecord {
    failure_count: u32,
    _pad: u32,
    hresult: HRESULT,
    command_type: i32,
    options: u64,
    destination: *mut c_void,
    destination_size: u32,
    filename: [u16; 260],
    file_offset: u64,
    source: *const c_void,
    source_size: u32,
    tag: u64,
    name: [u8; 64],
}

const COMMAND_NONE: i32 = -1;
const COMMAND_REQUEST: i32 = 0;

impl ErrorRecord {
    fn none() -> ErrorRecord {
        let mut record: ErrorRecord = unsafe { std::mem::zeroed() };
        record.command_type = COMMAND_NONE;
        record
    }

    fn of(request: &Request, hresult: HRESULT) -> ErrorRecord {
        let mut record = ErrorRecord {
            hresult,
            command_type: COMMAND_REQUEST,
            options: request.options,
            destination: request.destination,
            destination_size: request.destination_size,
            source_size: request.source_size,
            tag: request.tag,
            ..ErrorRecord::none()
        };
        if request.options & MEMORY_SOURCE != 0 {
            record.source = request.source;
        } else if !request.source.is_null() {
            let file = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
            let path = &file.path;
            let n = path.len().min(record.filename.len() - 1);
            record.filename[..n].copy_from_slice(&path[..n]);
            record.file_offset = request.offset;
        }
        if !request.name.is_null() {
            let name = unsafe { CStr::from_ptr(request.name) }.to_bytes();
            let n = name.len().min(record.name.len() - 1);
            record.name[..n].copy_from_slice(&name[..n]);
        }
        record
    }
}

type QueueRef = *const Instance<Queue>;

struct Scheduler {
    lanes: Mutex<Lanes>,
    work: Condvar,
    finished: Condvar,
}

const COST: [u64; 3] = [100, 10, 1];
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    next_id: u64,
    next_seq: u64,
    staged: u64,
    staging: u64,
    starved: bool,
    next: bool,
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    done: (u64, u64, std::time::Duration),
    refused: u64,
    bcpack: (u64, std::time::Duration),
    since: Option<std::time::Instant>,
    running_since: HashMap<(u64, u64), stuck::Started>,
}

struct Lane {
    class: usize,
    capacity: usize,
    clock: u64,
    unsubmitted: Vec<Command>,
    reads: VecDeque<(u64, Read)>,
    statuses: VecDeque<(u64, Mark)>,
    running: BTreeSet<u64>,
    failures: BTreeMap<u64, HRESULT>,
    error_event: usize,
    errors: (u32, Option<(u64, Box<ErrorRecord>)>),
    closed: bool,
    auto_submit: bool,
}

unsafe impl Send for Lane {}

struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    note: Note,
    file: HeldFile,
    staging: u64,
}

unsafe impl Send for Job {}

fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Scheduler> = OnceLock::new();
    static STARTED: OnceLock<bool> = OnceLock::new();
    let scheduler = SCHEDULER.get_or_init(|| Scheduler {
        lanes: Mutex::new(Lanes {
            lanes: HashMap::new(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging: STAGING,
            starved: false,
            next: staging_next(),
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            since: None,
            running_since: HashMap::new(),
        }),
        work: Condvar::new(),
        finished: Condvar::new(),
    });
    let started = STARTED.get_or_init(|| {
        let number = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<i32>().ok());
        let all = std::thread::available_parallelism().map_or(4, |n| n.get());
        let free = leila_gpu::off_the_frames_cores();
        let shared = free >= all;
        let workers = match number("LEILA_DSTORAGE_WORKERS") {
            Some(n) if n > 0 => n as usize,
            _ if shared => shared_workers(all),
            _ => free,
        };
        let priority = number("LEILA_DSTORAGE_PRIORITY").map_or(if shared { 0 } else { -1 }, |p| p.clamp(-2, 2));
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(move || {
                        #[cfg(windows)]
                        leila_gpu::keep_off_the_frames_cores("dstorage");
                        #[cfg(windows)]
                        if priority != 0 {
                            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
                            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
                        }
                        work(scheduler)
                    })
                    .is_ok()
            })
            .count();
        if started == 0 {
            tracing::warn!("dstorage: no worker thread could start");
            return false;
        }
        tracing::info!(workers = started, priority, "dstorage: workers (LEILA_DSTORAGE_WORKERS, LEILA_DSTORAGE_PRIORITY)");
        stuck::watch(scheduler);
        true
    });
    started.then_some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn walls_trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_WALLS_TRACE").ok().and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(0)
    })
}

static WALLS_FILES: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

fn walls_request(request: &Request, result: &Result<(), HRESULT>, started: std::time::Instant) {
    let level = walls_trace();
    if level == 0 || (level == 1 && result.is_ok()) {
        return;
    }
    let file = if request.options & MEMORY_SOURCE != 0 {
        "memory".to_string()
    } else {
        let files = WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner());
        let source = request.source as usize;
        files.iter().find(|f| f.0 == source).map_or_else(|| "?".to_string(), |f| f.1.clone())
    };
    let hr = match result {
        Ok(()) => 0,
        Err(hr) => *hr as u32,
    };
    tracing::info!(
        file,
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        to_pages = request.options & PAGE_DESTINATION != 0,
        options = format_args!("{:#x}", request.options),
        ms = started.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        hr = format_args!("{hr:#010x}"),
        "walls trace: a read request is done"
    );
}

mod stuck {
    use super::*;
    use std::collections::HashSet;

    pub(super) fn limit() -> u64 {
        static MS: OnceLock<u64> = OnceLock::new();
        *MS.get_or_init(|| {
            std::env::var("LEILA_DSTORAGE_STUCK_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
        })
    }

    pub(super) fn on() -> bool {
        limit() > 0
    }

    pub(super) struct Started {
        since: std::time::Instant,
        file: String,
        offset: u64,
        source: u32,
        destination: u32,
        options: u64,
    }

    impl Started {
        pub(super) fn new(request: &Request) -> Started {
            let file = if request.options & MEMORY_SOURCE != 0 {
                "memory".to_owned()
            } else {
                let files = WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner());
                let source = request.source as usize;
                files.iter().find(|f| f.0 == source).map_or_else(
                    || "?".to_owned(),
                    |f| f.1.rsplit(['\\', '/']).next().unwrap_or(&f.1).to_owned(),
                )
            };
            Started {
                since: std::time::Instant::now(),
                file,
                offset: request.offset,
                source: request.source_size,
                destination: request.destination_size,
                options: request.options,
            }
        }
    }

    fn ms(t: Option<std::time::Instant>) -> u64 {
        t.map_or(0, |t| t.elapsed().as_millis() as u64)
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Stage {
        Unsubmitted,
        Unstarted,
        Running,
        Unwritten,
    }

    pub(super) fn watch(scheduler: &'static Scheduler) {
        if !on() {
            return;
        }
        let limit = limit();
        tracing::info!(ms = limit, "dstorage: stuck watch (LEILA_DSTORAGE_STUCK_MS)");
        let _ = std::thread::Builder::new().name("dstorage stuck".into()).spawn(move || {
            let mut named: HashMap<(u64, u64, Stage), std::time::Instant> = HashMap::new();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let mut seen = HashSet::new();
                let lanes = scheduler.lock();
                let mut name = |key: (u64, u64, Stage), age: u64, say: &dyn Fn(u64)| {
                    seen.insert(key);
                    if age >= limit && !named.contains_key(&key) {
                        let now = std::time::Instant::now();
                        named.insert(key, now.checked_sub(std::time::Duration::from_millis(age)).unwrap_or(now));
                        say(age);
                    }
                };
                for (&id, lane) in &lanes.lanes {
                    if let Some(first) = lane.unsubmitted.first() {
                        let age = match first {
                            Command::Read(read) => ms(read.note.enqueued),
                            Command::Status(status) => stream_log::now().saturating_sub(status.enqueued),
                            Command::Signal(_) | Command::Event(_) => 0,
                        };
                        let statuses = lane.unsubmitted.iter().filter(|c| matches!(c, Command::Status(_))).count();
                        name((id, 0, Stage::Unsubmitted), age, &|age| {
                            tracing::warn!(
                                queue = id,
                                ms = age,
                                commands = lane.unsubmitted.len(),
                                statuses,
                                capacity = lane.capacity,
                                "dstorage stuck: commands enqueued and not submitted"
                            )
                        });
                    }
                    if let Some((seq, read)) = lane.reads.front() {
                        let seq = *seq;
                        name((id, seq, Stage::Unstarted), ms(read.note.submitted), &|age| {
                            tracing::warn!(
                                queue = id,
                                seq,
                                ms = age,
                                waiting = lane.reads.len(),
                                class = lane.class,
                                staged = lanes.staged,
                                staging = lanes.staging,
                                need = staging_bytes(&read.request),
                                running = lanes.running_since.len(),
                                "dstorage stuck: a read submitted and not started"
                            )
                        });
                    }
                    if let Some(&(seq, ref notice)) = lane.statuses.front() {
                        let (enqueued, index) = match notice {
                            Mark::Status(status) => (status.enqueued, Some(status.index)),
                            Mark::Signal(_) | Mark::Event(_) => (stream_log::now(), None),
                        };
                        let before = lane.reads.front().map(|r| r.0).into_iter().chain(lane.running.first().copied()).min();
                        name((id, seq, Stage::Unwritten), stream_log::now().saturating_sub(enqueued), &|age| {
                            tracing::warn!(
                                queue = id,
                                seq,
                                ms = age,
                                index = ?index,
                                held_by = before,
                                unstarted = lane.reads.len(),
                                running = lane.running.len(),
                                "dstorage stuck: a status entry not written, earlier reads not done"
                            )
                        });
                    }
                }
                for (&(id, seq), read) in &lanes.running_since {
                    name((id, seq, Stage::Running), ms(Some(read.since)), &|age| {
                        tracing::warn!(
                            queue = id,
                            seq,
                            ms = age,
                            file = read.file.as_str(),
                            offset = read.offset,
                            source = read.source,
                            destination = read.destination,
                            options = format_args!("{:x}", read.options),
                            "dstorage stuck: a read running"
                        )
                    });
                }
                drop(lanes);
                named.retain(|key, since| {
                    let still = seen.contains(key);
                    if !still {
                        let stage = match key.2 {
                            Stage::Unsubmitted => "not submitted",
                            Stage::Unstarted => "not started",
                            Stage::Running => "running",
                            Stage::Unwritten => "status not written",
                        };
                        tracing::warn!(queue = key.0, seq = key.1, ms = since.elapsed().as_millis() as u64, stage, "dstorage stuck: moved on");
                    }
                    still
                });
            }
        });
    }
}

pub(crate) mod stream_log {
    use super::*;
    use std::io::Write;

    type Log = Mutex<std::io::BufWriter<std::fs::File>>;

    fn log() -> Option<&'static Log> {
        static LOG: OnceLock<Option<Log>> = OnceLock::new();
        LOG.get_or_init(|| {
            let path = std::env::var_os("LEILA_DSTORAGE_LOG")?;
            let file = std::fs::File::create(&path).ok()?;
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    if let Some(costs) = super::super::xmem::map_costs() {
                        line(format_args!("M\t{}\t{costs}", now()));
                    }
                    if let Some(log) = log() {
                        let _ = log.lock().unwrap_or_else(|e| e.into_inner()).flush();
                    }
                }
            });
            Some(Mutex::new(std::io::BufWriter::with_capacity(1 << 20, file)))
        })
        .as_ref()
    }

    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LEILA_DSTORAGE_LOG").is_some())
    }

    pub(super) fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_millis() as u64)
    }

    pub(super) fn line(text: std::fmt::Arguments) {
        if let Some(log) = log() {
            let _ = writeln!(log.lock().unwrap_or_else(|e| e.into_inner()), "{text}");
        }
    }

    pub(super) fn request(job: &Job, started: std::time::Instant, result: &Result<(), HRESULT>) {
        if !on() {
            return;
        }
        let now = now();
        let ago = |t: Option<std::time::Instant>| now - t.map_or(0, |t| t.elapsed().as_millis() as u64);
        let r = &job.request;
        line(format_args!(
            "R\t{}\t{}\t{:x}\t{}\t{}\t{}\t{:x}\t{}\t{}\t{}\t{now}\t{:x}",
            job.lane,
            job.seq,
            r.source as usize,
            r.offset,
            r.source_size,
            r.destination_size,
            r.options,
            ago(job.note.enqueued),
            ago(job.note.submitted),
            ago(Some(started)),
            result.err().unwrap_or(0)
        ));
    }
}

fn shared_workers(processors: usize) -> usize {
    (processors / 4).clamp(2, 8)
}

fn work(scheduler: &'static Scheduler) {
    let mut lanes = scheduler.lock();
    loop {
        let Some(mut job) = lanes.start() else {
            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(lanes);
        let started = std::time::Instant::now();
        let traced = Traced::start(&job);
        let reading = leila_gpu::timeline::span("streaming: a request");
        let (staging, mut released) = (job.staging, false);
        let result = execute(&job.request, || {
            if staging > 0 && staging_next() {
                let mut lanes = scheduler.lock();
                lanes.staged -= staging;
                if std::mem::take(&mut lanes.starved) {
                    scheduler.work.notify_all();
                }
                released = true;
            }
        });
        if released {
            job.staging = 0;
        }
        reading.end();
        walls_request(&job.request, &result, started);
        stream_log::request(&job, started, &result);
        if let Some(traced) = traced {
            traced.end(&job, &result);
        }
        lanes = scheduler.lock();
        lanes.count(&job, started);
        lanes.finish(job, result);
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    fn count(&mut self, job: &Job, started: std::time::Instant) {
        let (requests, bytes, busy) = &mut self.done;
        *requests += 1;
        *bytes += u64::from(job.request.destination_size);
        *busy += started.elapsed();
        if job.request.options & BCPACK != 0 {
            self.bcpack.0 += u64::from(job.request.destination_size);
            self.bcpack.1 += started.elapsed();
        }
        let since = *self.since.get_or_insert(started);
        let elapsed = since.elapsed();
        if elapsed.as_secs() >= 5 {
            let waiting: usize = self.lanes.values().map(|l| l.reads.len()).sum();
            let reading = READING.swap(0, Ordering::Relaxed) as f64 / 1e9;
            let native_attempts = NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed);
            if native_attempts != 0 {
                static REPORT_TICKS: AtomicU64 = AtomicU64::new(0);
                if REPORT_TICKS.fetch_add(1, Ordering::Relaxed).is_multiple_of(12) {
                    tracing::info!(native_staging_attempts_total = native_attempts,
                        native_staging_successes_total = NATIVE_READ_SUCCESSES.load(Ordering::Relaxed),
                        native_staging_fallbacks_total = NATIVE_READ_FALLBACKS.load(Ordering::Relaxed),
                        native_staging_busy_total = NATIVE_READ_BUSY.load(Ordering::Relaxed),
                        native_staging_timeouts_total = NATIVE_READ_TIMEOUTS.load(Ordering::Relaxed),
                        native_staging_aborts_total = NATIVE_READ_ABORTS.load(Ordering::Relaxed),
                        native_staging_errors_total = NATIVE_READ_ERRORS.load(Ordering::Relaxed),
                        guest_win32_reads_total = GUEST_WIN32_READS.load(Ordering::Relaxed),
                        "dstorage: native bridge counters");
                }
            }
            tracing::debug!(
                requests = *requests,
                mb_per_s = format_args!("{:.1}", *bytes as f64 / elapsed.as_secs_f64() / 1e6),
                busy_workers = format_args!("{:.2}", busy.as_secs_f64() / elapsed.as_secs_f64()),
                reading_workers = format_args!("{:.2}", reading / elapsed.as_secs_f64()),
                staging_waits = std::mem::take(&mut self.refused),
                native_staging_attempts_total = NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed),
                native_staging_successes_total = NATIVE_READ_SUCCESSES.load(Ordering::Relaxed),
                native_staging_fallbacks_total = NATIVE_READ_FALLBACKS.load(Ordering::Relaxed),
                        native_staging_busy_total = NATIVE_READ_BUSY.load(Ordering::Relaxed),
                        native_staging_timeouts_total = NATIVE_READ_TIMEOUTS.load(Ordering::Relaxed),
                        native_staging_aborts_total = NATIVE_READ_ABORTS.load(Ordering::Relaxed),
                        native_staging_errors_total = NATIVE_READ_ERRORS.load(Ordering::Relaxed),
                guest_win32_reads_total = GUEST_WIN32_READS.load(Ordering::Relaxed),
                bcpack_mb = self.bcpack.0 / 1_000_000,
                bcpack_workers = format_args!("{:.2}", self.bcpack.1.as_secs_f64() / elapsed.as_secs_f64()),
                waiting,
                "dstorage: last {:.1} s",
                elapsed.as_secs_f64()
            );
            self.done = Default::default();
            self.bcpack = Default::default();
            self.since = None;
        }
    }

    fn start(&mut self) -> Option<Job> {
        let busy = || self.lanes.iter().filter(|(_, l)| !l.reads.is_empty());
        let (_, class) = busy().map(|(_, l)| (self.clock[l.class], l.class)).min()?;
        let (_, _, mut id) = busy()
            .filter(|(_, l)| l.class == class)
            .filter_map(|(&id, l)| Some((l.clock, l.reads.front()?.0, id)))
            .min()?;
        if self.next
            && !self.fits(id)
            && let Some(other) = self.fitting()
        {
            self.starved = true;
            id = other;
        }
        let lane = self.lanes.get_mut(&id)?;
        let class = lane.class;
        let (_, read) = lane.reads.front()?;
        let staging = staging_bytes(&read.request);
        if self.staged > 0 && self.staged + staging > self.staging {
            self.starved = true;
            self.refused += 1;
            return None;
        }
        let (seq, Read { request, note, file }) = lane.reads.pop_front()?;
        lane.running.insert(seq);
        if stuck::on() {
            self.running_since.insert((id, seq), stuck::Started::new(&request));
        }
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            note,
            file,
            staging,
        })
    }

    fn fits(&self, id: u64) -> bool {
        let Some((_, read)) = self.lanes.get(&id).and_then(|l| l.reads.front()) else {
            return false;
        };
        self.staged == 0 || self.staged + staging_bytes(&read.request) <= self.staging
    }

    fn fitting(&self) -> Option<u64> {
        self.lanes
            .iter()
            .filter_map(|(&id, l)| Some(((self.clock[l.class], l.class, l.clock, l.reads.front()?.0), id)))
            .filter(|&(_, id)| self.fits(id))
            .min()
            .map(|(_, id)| id)
    }

    fn finish(&mut self, job: Job, result: Result<(), HRESULT>) {
        let Job {
            lane: id,
            seq,
            request,
            file,
            staging,
            ..
        } = job;
        let error = result
            .err()
            .map(|hr| (hr, Box::new(ErrorRecord::of(&request, hr))));
        drop(file);
        self.running_since.remove(&(id, seq));
        self.staged -= staging;
        if let Some(lane) = self.lanes.get_mut(&id) {
            lane.running.remove(&seq);
            if let Some((hr, record)) = error {
                lane.failures.insert(seq, hr);
                lane.failed(seq, record);
            }
            lane.flush();
        }
    }

    fn submit(&mut self, id: u64, early: bool) {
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
        trace_batch(id, &lane.unsubmitted, early);
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(mut read) => {
                    read.note.submitted(&read.request, early);
                    lane.reads.push_back((seq, read));
                }
                Command::Status(status) => lane.statuses.push_back((seq, Mark::Status(status))),
                Command::Signal(signal) => lane.statuses.push_back((seq, Mark::Signal(signal))),
                Command::Event(event) => lane.statuses.push_back((seq, Mark::Event(event))),
            }
        }
        lane.flush();
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeSet::new(),
            failures: BTreeMap::new(),
            error_event: 0,
            errors: (0, None),
            closed: false,
            auto_submit: false,
        }
    }

    fn failed(&mut self, seq: u64, record: Box<ErrorRecord>) {
        let (count, first) = &mut self.errors;
        *count = count.saturating_add(1);
        if first.as_ref().is_none_or(|(first_seq, _)| seq < *first_seq) {
            *first = Some((seq, record));
        }
        if self.error_event != 0 {
            unsafe { SetEvent(self.error_event as HANDLE) };
        }
    }

    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first().copied()).any(|s| s < seq) {
                return;
            }
            let Some((_, mark)) = self.statuses.pop_front() else {
                return;
            };
            let status = match mark {
                Mark::Status(status) => status,
                Mark::Signal(signal) => {
                    signal_later(signal);
                    continue;
                }
                Mark::Event(event) => {
                    unsafe { SetEvent(event as HANDLE) };
                    continue;
                }
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            if stream_log::on() {
                let at = stream_log::now();
                stream_log::line(format_args!("S\t{:x}\t{seq}\t{}\t{at}", status.array as usize, status.enqueued));
                status.written().store(at, Ordering::Relaxed);
            }
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            if poll_wait() > 0 {
                wake_pollers();
            }
        }
    }
}

fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK | PAGE_DESTINATION) != 0;
    if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    lane.unsubmitted.clear();
    lane.reads.clear();
    lane.statuses.clear();
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    destination: *mut c_void,
    page_offset: u64,
    destination_size: u32,
    source: *const c_void,
    offset: u64,
    source_size: u32,
    intermediate_size: u32,
    tag: u64,
    name: *const c_char,
}

const ZLIB: u64 = 1;
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;

const PAGE: usize = 64 * 1024;

enum Command {
    Read(Read),
    Status(Status),
    Signal(Signal),
    Event(usize),
}

enum Mark {
    Status(Status),
    Signal(Signal),
    Event(usize),
}

struct Signal {
    fence: *mut c_void,
    value: u64,
}

impl Signal {
    const ADD_REF: usize = 0x08;
    const RELEASE: usize = 0x10;
    const SIGNAL: usize = 0x50;

    fn method(&self, offset: usize) -> *const () {
        unsafe { *(*self.fence.cast::<*const *const ()>()).byte_add(offset) }
    }

    fn new(fence: *mut c_void, value: u64) -> Signal {
        let signal = Signal { fence, value };
        let add_ref: extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(signal.method(Self::ADD_REF)) };
        add_ref(fence);
        signal
    }

    fn fire(&self) {
        let signal: extern "system" fn(*mut c_void, u64) -> HRESULT =
            unsafe { std::mem::transmute(self.method(Self::SIGNAL)) };
        let hr = signal(self.fence, self.value);
        if hr < 0 {
            tracing::warn!(hr = format_args!("{:#010x}", hr as u32), "dstorage: a fence signal failed");
        }
    }
}

unsafe impl Send for Signal {}

fn signal_later(signal: Signal) {
    static LINE: OnceLock<std::sync::mpsc::Sender<Signal>> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        let (line, signals) = std::sync::mpsc::channel::<Signal>();
        let _ = std::thread::Builder::new().name("dstorage signals".into()).spawn(move || {
            for signal in signals {
                signal.fire();
            }
        });
        line
    });
    let _ = line.send(signal);
}

impl Drop for Signal {
    fn drop(&mut self) {
        let release: extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(self.method(Self::RELEASE)) };
        release(self.fence);
    }
}

struct HeldFile(Option<NonNull<Instance<File>>>);

impl HeldFile {
    fn new(request: &Request) -> Self {
        let file = if request.options & MEMORY_SOURCE == 0 {
            NonNull::new(request.source.cast_mut().cast::<Instance<File>>())
        } else {
            None
        };
        if let Some(file) = file {
            add_ref_instance(file.as_ptr());
        }
        Self(file)
    }
}

impl Drop for HeldFile {
    fn drop(&mut self) {
        if let Some(file) = self.0 {
            release(file.as_ptr());
        }
    }
}

struct Read {
    request: Request,
    note: Note,
    file: HeldFile,
}

impl Read {
    fn new(request: Request, note: Note) -> Self {
        let file = HeldFile::new(&request);
        Self {
            request,
            note,
            file,
        }
    }
}

fn trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LEILA_DSTORAGE_TRACE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

#[derive(Clone, Copy, Default)]
struct Note {
    enqueued: Option<std::time::Instant>,
    at_enqueue: u64,
    submitted: Option<std::time::Instant>,
    at_submit: u64,
    early: bool,
}

impl Note {
    fn enqueued(request: &Request) -> Note {
        match trace() {
            0 if stream_log::on() || stuck::on() => Note { enqueued: Some(std::time::Instant::now()), ..Note::default() },
            0 => Note::default(),
            _ => Note {
                enqueued: Some(std::time::Instant::now()),
                at_enqueue: list_hash(request),
                ..Note::default()
            },
        }
    }

    fn submitted(&mut self, request: &Request, early: bool) {
        self.early = early;
        if trace() > 0 || stream_log::on() || stuck::on() {
            self.submitted = Some(std::time::Instant::now());
        }
        if trace() > 0 {
            self.at_submit = list_hash(request);
        }
    }
}

fn list_hash(request: &Request) -> u64 {
    list_of(request).map_or(0, |pages| {
        pages.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &p| (h ^ p as u64).wrapping_mul(0x100_0000_01b3)) | 1
    })
}

fn list_of(request: &Request) -> Option<Vec<usize>> {
    (request.options & PAGE_DESTINATION != 0 && !request.destination.is_null()).then(|| {
        let (offset, len) = Traced::bytes(request);
        read_list(request.destination.cast(), offset, len)
    })
}

fn trace_batch(queue: u64, commands: &[Command], early: bool) {
    if trace() == 0 {
        return;
    }
    let reads = || {
        commands.iter().filter_map(|c| match c {
            Command::Read(read) => Some(read),
            Command::Status(_) | Command::Signal(_) | Command::Event(_) => None,
        })
    };
    let (mut to_pages, mut filled, mut empty) = (0, 0, 0);
    for read in reads().filter(|r| r.request.options & PAGE_DESTINATION != 0) {
        to_pages += 1;
        filled += usize::from(list_hash(&read.request) != read.note.at_enqueue);
        empty += usize::from(list_of(&read.request).is_some_and(|l| l.contains(&0)));
    }
    tracing::info!(
        queue,
        early,
        commands = commands.len(),
        to_pages,
        lists_filled_since_enqueued = filled,
        lists_not_filled = empty,
        oldest_ms = reads().next().and_then(|r| r.note.enqueued).map_or(0, |t| t.elapsed().as_millis() as u64),
        "dstorage trace: a batch"
    );
}

type Writers = HashMap<usize, Vec<(u64, usize, usize)>>;
static WRITERS: Mutex<Option<Writers>> = Mutex::new(None);

struct Traced {
    pages: Vec<usize>,
    at_start: u64,
    shown: Vec<(usize, usize)>,
}

impl Traced {
    fn start(job: &Job) -> Option<Traced> {
        if trace() == 0 {
            return None;
        }
        let at_start = list_hash(&job.request);
        let pages = list_of(&job.request).unwrap_or_default();
        let (offset, len) = Traced::bytes(&job.request);
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for (i, &page) in pages.iter().enumerate().filter(|(_, p)| **p != 0) {
                let from = offset.max(i * PAGE) - i * PAGE;
                let to = (offset + len).min((i + 1) * PAGE) - i * PAGE;
                let others = writers.entry(page).or_default();
                for &(other, a, b) in others.iter().filter(|&&(_, a, b)| a < to && from < b) {
                    tracing::warn!(
                        page,
                        from,
                        to,
                        seq = job.seq,
                        other,
                        other_from = a,
                        other_to = b,
                        "dstorage trace: two running requests write the same bytes of a page"
                    );
                }
                others.push((job.seq, from, to));
            }
        }
        let shown = super::xmem::pages_shown(&pages, offset, len);
        Some(Traced { pages, at_start, shown })
    }

    fn bytes(request: &Request) -> (usize, usize) {
        ((request.page_offset & 0xffff) as usize, request.destination_size as usize)
    }

    fn end(self, job: &Job, result: &Result<(), HRESULT>) {
        let (offset, len) = Traced::bytes(&job.request);
        let at_end = list_hash(&job.request);
        let moved = super::xmem::pages_shown(&self.pages, offset, len) != self.shown;
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for page in &self.pages {
                if let Some(others) = writers.get_mut(page) {
                    others.retain(|w| w.0 != job.seq);
                    if others.is_empty() {
                        writers.remove(page);
                    }
                }
            }
        }
        let note = &job.note;
        let late = note.at_submit != self.at_start || self.at_start != at_end;
        if trace() < 2 && !late && !moved && !note.early && result.is_ok() {
            return;
        }
        let since = |t: Option<std::time::Instant>| t.map_or(0, |t| t.elapsed().as_millis() as u64);
        tracing::info!(
            seq = job.seq,
            queue = job.lane,
            early = note.early,
            list = format_args!("{:p}", job.request.destination),
            page_offset = job.request.page_offset,
            size = len,
            enqueued_ms_ago = since(note.enqueued),
            submitted_ms_ago = since(note.submitted),
            at_enqueue = format_args!("{:016x}", note.at_enqueue),
            at_submit = format_args!("{:016x}", note.at_submit),
            at_start = format_args!("{:016x}", self.at_start),
            at_end = format_args!("{at_end:016x}"),
            list_changed_late = late,
            mapping_changed = moved,
            first_page = self.pages.first().copied().unwrap_or(0),
            ok = result.is_ok(),
            "dstorage trace: a request"
        );
    }
}

struct Status {
    array: Array,
    index: u32,
    enqueued: u64,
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

    fn written(&self) -> &AtomicU64 {
        &unsafe { &*self.array }.state.written[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let note = Note::enqueued(&request);
    queue(this, Command::Read(Read::new(request, note)));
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
    let enqueued = stream_log::now();
    queue(this, Command::Status(Status { array, index, enqueued }));
}

fn half_submits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_DSTORAGE_HALF").is_some_and(|v| v == "1"))
}

fn queue(this: QueueRef, command: Command) {
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let full = stuck::on().then(std::time::Instant::now);
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            return;
        };
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        if !lane.unsubmitted.is_empty() && lane.reads.is_empty() && lane.running.is_empty() {
            tracing::warn!(
                queue = id,
                commands = lane.unsubmitted.len(),
                "dstorage: a queue full of commands that are not submitted submits itself"
            );
            lanes.submit(id, true);
            scheduler.work.notify_all();
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    if let Some(ms) = full.map(|t| t.elapsed().as_millis() as u64).filter(|&ms| ms >= stuck::limit()) {
        tracing::warn!(queue = id, ms, "dstorage stuck: an enqueue waited for room in a full queue");
    }
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        return;
    };
    lane.unsubmitted.push(command);
    let auto = half_submits() || lane.auto_submit;
    if auto && lane.unsubmitted.len() >= (lane.capacity / 2).max(1) {
        lanes.submit(id, true);
        scheduler.work.notify_all();
    }
}

extern "system" fn submit(this: QueueRef) {
    let _called = leila_gpu::timeline::span("the title's DirectStorage Submit");
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    lanes.submit(id, false);
    scheduler.work.notify_all();
}

extern "system" fn close(this: QueueRef) {
    close_lane(unsafe { &*this }.state.id);
}

extern "system" fn enqueue_signal(this: QueueRef, fence: *mut c_void, value: u64) {
    if fence.is_null() {
        return;
    }
    queue(this, Command::Signal(Signal::new(fence, value)));
}

extern "system" fn enqueue_set_event(this: QueueRef, event: HANDLE) {
    if event.is_null() {
        return;
    }
    queue(this, Command::Event(event as usize));
}

extern "system" fn cancel_with_tag(_: QueueRef, mask: u64, value: u64) {
    tracing::warn!(
        mask = format_args!("{mask:#x}"),
        value = format_args!("{value:#x}"),
        "dstorage: cancel by tag (the requests run to completion)"
    );
}

extern "system" fn error_event(this: QueueRef) -> HANDLE {
    unsafe { &*this }.state.error_event as HANDLE
}

extern "system" fn error_record(this: QueueRef, out: *mut ErrorRecord) {
    if out.is_null() {
        return;
    }
    let queue = &unsafe { &*this }.state;
    let (count, first) = scheduler()
        .and_then(|s| {
            let mut lanes = s.lock();
            let lane = lanes.lanes.get_mut(&queue.id)?;
            if lane.error_event != 0 {
                unsafe { ResetEvent(lane.error_event as HANDLE) };
            }
            Some(std::mem::take(&mut lane.errors))
        })
        .unwrap_or_default();
    let mut record = first.map_or_else(ErrorRecord::none, |(_, r)| *r);
    record.failure_count = count;
    if count > 0 {
        tracing::warn!(
            count,
            hr = format_args!("{:#010x}", record.hresult as u32),
            "dstorage: the title retrieves its queue's failures"
        );
    }
    unsafe { out.write_unaligned(record) };
}

fn queue_info(this: QueueRef) -> (QueueDesc, u16, u16) {
    let queue = &unsafe { &*this }.state;
    let (mut empty, mut until) = (0, 0);
    if let Some(scheduler) = scheduler()
        && let Some(lane) = scheduler.lock().lanes.get(&queue.id)
    {
        empty = lane.capacity.max(2).saturating_sub(lane.entries() + 1);
        until = if lane.auto_submit || half_submits() {
            (lane.capacity / 2).max(1).saturating_sub(lane.unsubmitted.len())
        } else {
            empty + 1
        };
    }
    let clamp = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    (queue.desc, clamp(empty), clamp(until))
}

extern "system" fn query(this: QueueRef, out: *mut u8) {
    if out.is_null() {
        return;
    }
    let (desc, empty, until) = queue_info(this);
    unsafe {
        out.cast::<u64>().write(desc.source_type);
        out.add(8).cast::<u16>().write(desc.capacity);
        out.add(10).cast::<i8>().write(desc.priority);
        out.add(16).cast::<*const c_char>().write(desc.name);
        out.add(0x18).cast::<u16>().write(empty);
        out.add(0x1a).cast::<u16>().write(until);
    }
}

extern "system" fn query1(this: QueueRef, out: *mut u8) {
    if out.is_null() {
        return;
    }
    let (desc, empty, until) = queue_info(this);
    unsafe {
        out.cast::<QueueDesc>().write_unaligned(desc);
        out.add(0x20).cast::<u16>().write(empty);
        out.add(0x22).cast::<u16>().write(until);
    }
}

fn execute(request: &Request, landed: impl FnOnce()) -> Result<(), HRESULT> {
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| {
        tracing::warn!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            path = source_path(request),
            hr = format_args!("{:#010x}", hr as u32),
            "dstorage: request failed: {why}"
        );
        hr
    };
    if options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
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
        return into_destination(request, size, |out| read_into(request, out).map(|()| size))
            .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    let source = read_source(request).map_err(|hr| fail(hr, "reading the source"))?;
    landed();
    let source = if bc != 0 && options & ZLIB != 0 {
        let mut packed = Scratch::zeroed(request.intermediate_size as usize);
        let n = inflate(&source, &mut packed).map_err(|hr| fail(hr, "zlib"))?;
        packed.truncate(n);
        Held::Scratch(packed)
    } else {
        source
    };
    into_destination(request, size, |out| match tables {
        Some(tables) => bcpack::decode(bc, &source, out, tables)
            .map(|()| out.len())
            .map_err(|e| fail(INVALID_DATA, &e.to_string())),
        None => inflate(&source, out).map_err(|hr| fail(hr, "zlib")),
    })?;
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(())
}

fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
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
            tracing::warn!("dstorage: BCPack requests fail: {why} (more at debug)");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::debug!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

#[cfg(not(test))]
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

#[cfg(test)]
static BCPACK_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[cfg(test)]
fn use_bcpack_tables(dir: std::path::PathBuf) {
    let _ = BCPACK_DIR.set(dir);
}

#[cfg(test)]
fn load_bcpack_tables() -> Result<Tables, String> {
    let dir = BCPACK_DIR.get().ok_or("no folder set for the test tables")?;
    let bytes = std::fs::read(dir.join("tables.bin")).map_err(|e| e.to_string())?;
    Tables::parse(&bytes).map_err(|e| e.to_string())
}

fn read_source(request: &Request) -> Result<Held, HRESULT> {
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Held::Borrowed(bytes));
    }
    let mut bytes = Scratch::zeroed(size);
    read_into_owned(request, &mut bytes.bytes)?;
    Ok(Held::Scratch(bytes))
}

enum Held {
    Borrowed(&'static [u8]),
    Scratch(Scratch),
}

impl std::ops::Deref for Held {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Held::Borrowed(bytes) => bytes,
            Held::Scratch(bytes) => bytes,
        }
    }
}

struct Scratch {
    bytes: Vec<u8>,
    keep: bool,
}

const SPARE_COUNT: usize = 3;
const SPARE_MAX: usize = 32 << 20;

fn spare_budget() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        let mb = std::env::var("LEILA_DSTORAGE_BUFFER_BUDGET").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256);
        tracing::info!(mb, "dstorage: spare buffers kept by the workers, all together, at most (LEILA_DSTORAGE_BUFFER_BUDGET; 0: no bound)");
        mb
    }) << 20
}

static KEPT: AtomicU64 = AtomicU64::new(0);
static LET_GO: AtomicU64 = AtomicU64::new(0);

fn within(kept: u64, more: u64, budget: u64) -> bool {
    budget == 0 || kept.saturating_add(more) <= budget
}

fn scratch_keep(kept: &AtomicU64, capacity: u64, budget: u64) -> bool {
    let mut now = kept.load(Ordering::Relaxed);
    loop {
        if !within(now, capacity, budget) {
            return false;
        }
        match kept.compare_exchange_weak(now, now + capacity, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(seen) => now = seen,
        }
    }
}

fn scratch_left(kept: &AtomicU64, capacity: u64) {
    kept.fetch_sub(capacity, Ordering::Relaxed);
}

struct Spares(Vec<Vec<u8>>);

impl Drop for Spares {
    fn drop(&mut self) {
        for b in &self.0 {
            scratch_left(&KEPT, b.capacity() as u64);
        }
    }
}

thread_local! {
    static SPARE: std::cell::RefCell<Spares> = const { std::cell::RefCell::new(Spares(Vec::new())) };
}

fn buffers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_DSTORAGE_BUFFERS").is_none_or(|v| v != "0"))
}

impl Scratch {
    fn zeroed(len: usize) -> Scratch {
        if !buffers_on() || len > SPARE_MAX {
            return Scratch { bytes: vec![0; len], keep: false };
        }
        let spare = SPARE.with_borrow_mut(|spare| {
            let spare = &mut spare.0;
            let best = (0..spare.len()).filter(|&i| spare[i].capacity() >= len).min_by_key(|&i| spare[i].capacity());
            best.map(|i| spare.swap_remove(i))
        });
        if let Some(bytes) = &spare {
            scratch_left(&KEPT, bytes.capacity() as u64);
        }
        let mut bytes = if let Some(mut bytes) = spare {
            bytes.clear();
            bytes
        } else {
            Vec::with_capacity(len.next_power_of_two().clamp(64 << 10, SPARE_MAX))
        };
        bytes.resize(len, 0);
        Scratch { bytes, keep: true }
    }

    fn truncate(&mut self, len: usize) {
        self.bytes.truncate(len);
    }
}

impl std::ops::Deref for Scratch {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl std::ops::DerefMut for Scratch {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.keep {
            let bytes = std::mem::take(&mut self.bytes);
            let _ = SPARE.try_with(|spare| {
                let mut spare = spare.borrow_mut();
                if spare.0.len() < SPARE_COUNT && scratch_keep(&KEPT, bytes.capacity() as u64, spare_budget()) {
                    spare.0.push(bytes);
                } else if spare.0.len() < SPARE_COUNT {
                    let n = LET_GO.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_power_of_two() {
                        tracing::info!(
                            let_go = n,
                            kept_mb = KEPT.load(Ordering::Relaxed) >> 20,
                            "dstorage: a spare buffer was let go: the workers' spare buffers are at their budget (LEILA_DSTORAGE_BUFFER_BUDGET)"
                        );
                    }
                }
            });
        }
    }
}

static READING: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_COMPLETED: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_SUCCESSES: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_BUSY: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_ABORTS: AtomicU64 = AtomicU64::new(0);
static NATIVE_READ_ERRORS: AtomicU64 = AtomicU64::new(0);
static GUEST_WIN32_READS: AtomicU64 = AtomicU64::new(0);

fn log_native_completion() {
    let completed = NATIVE_READ_COMPLETED.fetch_add(1, Ordering::Relaxed) + 1;
    if matches!(completed, 1 | 16 | 64 | 256 | 1024 | 4096) || (completed >= 8192 && completed.is_multiple_of(8192)) {
        tracing::info!(native_completed_total = completed,
            native_attempts_total = NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed),
            native_successes_total = NATIVE_READ_SUCCESSES.load(Ordering::Relaxed),
            native_fallbacks_total = NATIVE_READ_FALLBACKS.load(Ordering::Relaxed),
            native_busy_total = NATIVE_READ_BUSY.load(Ordering::Relaxed),
            native_timeouts_total = NATIVE_READ_TIMEOUTS.load(Ordering::Relaxed),
            native_aborts_total = NATIVE_READ_ABORTS.load(Ordering::Relaxed),
            native_errors_total = NATIVE_READ_ERRORS.load(Ordering::Relaxed),
            guest_win32_reads_total = GUEST_WIN32_READS.load(Ordering::Relaxed),
            "dstorage: native completed-attempt snapshot");
    }
}

const READ_RETRIES: u32 = 8;

enum ReadBuffer<'a> { Guest(&'a mut [u8]), Owned(&'a mut Vec<u8>) }
impl ReadBuffer<'_> {
    fn slice(&mut self) -> &mut [u8] {
        match self { Self::Guest(out) => out, Self::Owned(out) => out.as_mut_slice() }
    }
}
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    read_into_buffer(request, ReadBuffer::Guest(out))
}
fn read_into_owned(request: &Request, out: &mut Vec<u8>) -> Result<(), HRESULT> {
    read_into_buffer(request, ReadBuffer::Owned(out))
}
fn read_into_buffer(request: &Request, mut out: ReadBuffer<'_>) -> Result<(), HRESULT> {
    if request.source.is_null() {
        return Err(E_INVALIDARG);
    }
    if request.options & MEMORY_SOURCE != 0 {
        let bytes = out.slice();
        bytes.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), bytes.len()) });
        return Ok(());
    }
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }.state.files;
    let started = std::time::Instant::now();
    let (mut done, mut tries) = (0, 0);
    let len = out.slice().len();
    let result = loop {
        if done == len { break Ok(()); }
        let read = match &mut out {
            ReadBuffer::Guest(bytes) => {
                GUEST_WIN32_READS.fetch_add(1, Ordering::Relaxed);
                files.read_at(&mut bytes[done..], request.offset + done as u64)
            }
            ReadBuffer::Owned(bytes) => files.read_owned_at(bytes, done, request.offset + done as u64),
        };
        let error = match read {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => { done += n; continue; }
            Err(error) => error,
        };
        tracing::warn!(%error, offset = request.offset, size = len, done, tries,
            "dstorage: a read of the file failed");
        if tries == READ_RETRIES { break Err(from_win32(&error)); }
        std::thread::sleep(std::time::Duration::from_millis(1 << tries));
        tries += 1;
        leila_gpu::kernel_will_write(out.slice().as_ptr() as usize + done, len - done);
    };
    READING.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    result
}

fn into_destination(
    request: &Request,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    if request.options & PAGE_DESTINATION == 0 {
        let writing = leila_gpu::kernel_writing(request.destination as usize, len);
        let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
        let filled = fill(out).map(drop);
        drop(writing);
        if super::xmem::stream_notice() {
            leila_gpu::stream_memory_written(request.destination as usize, len, false);
        } else {
            leila_gpu::title_memory_written(request.destination as usize, len, false);
        }
        return filled;
    }
    let offset = (request.page_offset & 0xffff) as usize;
    let list = request.destination.cast();
    let mut pages = page_list(list, offset, len);
    for _ in 0..3 {
        into_pages(&pages, offset, len, &mut fill)?;
        let now = read_list(list, offset, len);
        if now == pages || !super::xmem::pages_known(&now, offset, len) {
            break;
        }
        tracing::warn!(
            list = format_args!("{list:p}"),
            offset,
            len,
            first = pages.first(),
            first_now = now.first(),
            "dstorage: a destination's page list changed during the write; written to its new pages too"
        );
        pages = now;
    }
    Ok(())
}

fn into_pages(
    pages: &[usize],
    offset: usize,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    if let Some(mut window) = super::xmem::page_window(pages, offset, len) {
        let filled = fill(window.bytes()).map(drop);
        super::xmem::pages_written(pages, offset, len);
        return filled;
    }
    let mut data = Scratch::zeroed(len);
    let n = fill(&mut data)?;
    static RETRIES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let retries = *RETRIES.get_or_init(|| {
        std::env::var("LEILA_DSTORAGE_RETRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(12)
    });
    let mut written = super::xmem::write_physical(pages, offset, &data[..n]);
    let mut tries = 0;
    while !written && tries < retries {
        std::thread::sleep(std::time::Duration::from_millis((2u64 << tries.min(6)).min(128)));
        tries += 1;
        written = super::xmem::write_physical(pages, offset, &data[..n]);
    }
    if written {
        super::xmem::pages_written(pages, offset, n);
        if tries > 0 {
            tracing::info!(offset, len, tries, "dstorage: a destination's physical pages written after a retry");
        }
        Ok(())
    } else {
        let known = super::xmem::pages_known(pages, offset, len);
        tracing::warn!(known, last_error = std::io::Error::last_os_error().raw_os_error(), "dstorage: retries used up");
        tracing::warn!(
            offset,
            len,
            pages = pages.len(),
            "dstorage: a destination's physical pages could not be written (unknown page or a host failure); its request fails"
        );
        Err(E_INVALIDARG)
    }
}

fn read_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    (0..(offset + len).div_ceil(PAGE))
        .map(|i| unsafe { list.add(i).read_volatile() })
        .collect()
}

fn page_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    let mut pages = read_list(list, offset, len);
    if super::xmem::pages_known(&pages, offset, len) {
        return pages;
    }
    let started = std::time::Instant::now();
    let mut known = false;
    while !known && started.elapsed().as_millis() < 1500 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        pages = read_list(list, offset, len);
        known = super::xmem::pages_known(&pages, offset, len);
    }
    tracing::warn!(
        ms = started.elapsed().as_millis() as u64,
        known,
        "dstorage: a destination's page list was not filled in yet"
    );
    pages
}

static QUEUE_VTABLE: Methods<16> = Methods([
    query_instance::<Queue> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (),
    enqueue_status as *const (),
    enqueue_signal as *const (),
    submit as *const (),
    cancel_with_tag as *const (),
    close as *const (),
    error_event as *const (),
    error_record as *const (),
    query as *const (),
    enqueue_set_event as *const (),
    query1 as *const (),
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
mod tests {
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::xgameruntime::method;

    #[test]
    fn workers_that_share_the_frames_processors_are_a_quarter_of_them() {
        assert_eq!(shared_workers(16), 4);
        assert_eq!(shared_workers(12), 3);
        assert_eq!(shared_workers(4), 2);
        assert_eq!(shared_workers(1), 2);
        assert_eq!(shared_workers(64), 8);
    }

    fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
        method(unsafe { &*object.cast::<Object>() }, slot)
    }

    fn factory() -> *mut c_void {
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        factory
    }

    fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let open: extern "system" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT =
            call(factory(), 0x20);
        let mut file = std::ptr::null_mut();
        assert_eq!(
            open(factory(), wide.as_ptr(), std::ptr::null(), &mut file),
            S_OK
        );
        file
    }

    fn status_array(capacity: u32) -> *mut c_void {
        let create: extern "system" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const Guid,
            Out,
        ) -> HRESULT = call(factory(), 0x28);
        let mut array = std::ptr::null_mut();
        let name = c"test".as_ptr();
        assert_eq!(
            create(factory(), capacity, name, std::ptr::null(), &mut array),
            S_OK
        );
        array
    }

    fn new_queue(source_type: u64) -> *mut c_void {
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type,
            capacity: 0x80,
            priority: 0,
            name: c"test".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        queue
    }

    fn request(
        options: u64,
        destination: *mut c_void,
        destination_size: usize,
        source: *const c_void,
        offset: u64,
        source_size: usize,
    ) -> Request {
        Request {
            options,
            destination,
            page_offset: 0,
            destination_size: destination_size as u32,
            source,
            offset,
            source_size: source_size as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn enqueue(queue: *mut c_void, request: &Request) {
        let f: extern "system" fn(*mut c_void, *const Request) = call(queue, 0x18);
        f(queue, request);
    }

    fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
        let f: extern "system" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
        f(queue, array, index);
    }

    fn void(object: *mut c_void, slot: usize) {
        let f: extern "system" fn(*mut c_void) = call(object, slot);
        f(object);
    }

    fn result(array: *mut c_void, index: u32) -> HRESULT {
        let f: extern "system" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
        f(array, index)
    }

    fn wait(array: *mut c_void, index: u32) -> HRESULT {
        let done: extern "system" fn(*mut c_void, u32) -> bool = call(array, 0x18);
        let start = Instant::now();
        while !done(array, index) {
            assert!(start.elapsed() < Duration::from_secs(10), "never completed");
            std::thread::sleep(Duration::from_millis(1));
        }
        result(array, index)
    }

    fn file_with(bytes: &[u8]) -> (tempfile::TempDir, *mut c_void) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, bytes).unwrap();
        let file = open(&path);
        (dir, file)
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn request_layout_is_the_titles() {
        assert_eq!(size_of::<Request>(), 0x48);
        assert_eq!(std::mem::offset_of!(Request, destination_size), 0x18);
        assert_eq!(std::mem::offset_of!(Request, source), 0x20);
        assert_eq!(std::mem::offset_of!(Request, source_size), 0x30);
        assert_eq!(std::mem::offset_of!(Request, name), 0x40);
        assert_eq!(std::mem::offset_of!(QueueDesc, options), 0x18);
    }

    fn compress_zlib(plain: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(plain.len())];
        let (packed, rc) =
            zlib_rs::compress_slice(&mut buf, plain, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        packed.to_vec()
    }

    #[test]
    fn raw_and_zlib_reads_from_a_file() {
        let plain = pattern(300_000);
        let packed = compress_zlib(&plain);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));

        let mut raw = vec![0u8; 1000];
        let mut inflated = vec![0u8; plain.len()];
        let at = |b: &mut Vec<u8>| b.as_mut_ptr().cast();
        enqueue(queue, &request(0, at(&mut raw), 1000, file, 5000, 1000));
        let offset = plain.len() as u64;
        let zlib = request(
            ZLIB,
            at(&mut inflated),
            plain.len(),
            file,
            offset,
            packed.len(),
        );
        enqueue(queue, &zlib);
        enqueue_status(queue, array, 0);
        assert_eq!(result(array, 0), E_PENDING, "pending until done");
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(raw, plain[5000..6000]);
        assert_eq!(inflated, plain);
        void(queue, 0x40);
    }

    #[test]
    fn a_request_names_the_file_it_reads() {
        let (dir, file) = file_with(b"these bytes are no zlib stream");
        let mut out = vec![0u8; 64];
        let r = request(ZLIB, out.as_mut_ptr().cast(), out.len(), file, 0, 30);
        assert_eq!(source_path(&r), dir.path().join("data.bin").to_string_lossy());
        let mut landed = false;
        assert_eq!(execute(&r, || landed = true), Err(INVALID_DATA));
        assert!(landed, "the source was read before zlib failed");
        let source = [0u8; 4];
        let memory = request(ZLIB | MEMORY_SOURCE, out.as_mut_ptr().cast(), out.len(), source.as_ptr().cast(), 0, 4);
        assert_eq!(source_path(&memory), "");
    }

    #[test]
    fn memory_sources_inflate_too() {
        let plain = pattern(70_000);
        let packed = compress_zlib(&plain);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut out = vec![0u8; plain.len()];
        let options = ZLIB | MEMORY_SOURCE;
        let r = request(
            options,
            out.as_mut_ptr().cast(),
            out.len(),
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain);
    }

    #[test]
    fn statuses_complete_in_order_with_the_first_failure() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(3));
        let mut buffers = [[0u8; 16]; 5];
        let [failed, failed_too, out, other, bcpack] = buffers.each_mut().map(|b| b.as_mut_ptr().cast());

        enqueue(queue, &request(0, failed, 16, file, 4090, 16));
        enqueue(queue, &request(ZLIB, failed_too, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        enqueue(queue, &request(0, other, 16, file, 0, 16));
        enqueue(queue, &request(0, out, 16, file, 100, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        with_test_tables();
        enqueue(queue, &request(7 << 1, bcpack, 16, file, 0, 0));
        enqueue_status(queue, array, 2);
        void(queue, 0x30);

        assert_eq!(wait(array, 2), INVALID_DATA);
        assert_eq!(result(array, 0), END_OF_FILE);
        assert_eq!(result(array, 1), S_OK);
        assert_eq!(buffers[2], contents[100..116]);
        assert_eq!(buffers[3], contents[..16]);
    }

    fn error_event(queue: *mut c_void) -> HANDLE {
        let f: extern "system" fn(*mut c_void) -> HANDLE = call(queue, 0x48);
        let event = f(queue);
        assert!(!event.is_null());
        event
    }

    fn signaled(event: HANDLE) -> bool {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        unsafe { WaitForSingleObject(event, 0) == 0 }
    }

    fn retrieve(queue: *mut c_void) -> (u32, ErrorRecord) {
        let f: extern "system" fn(*mut c_void, *mut ErrorRecord) = call(queue, 0x50);
        let mut bytes = [0xa5u8; size_of::<ErrorRecord>()];
        let record = bytes.as_mut_ptr().cast::<ErrorRecord>();
        f(queue, record);
        let record = unsafe { record.read_unaligned() };
        (record.failure_count, record)
    }

    #[test]
    fn a_failed_request_is_in_the_error_record() {
        let contents = pattern(4096);
        let (dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(2));
        let event = error_event(queue);
        let mut buffers = [[0u8; 16]; 3];
        let [past_end, bad_stream, fine] = buffers.each_mut().map(|b| b.as_mut_ptr().cast());
        let mut past = request(0, past_end, 16, file, 4090, 16);
        past.tag = 0x1234;
        past.name = c"past the end".as_ptr();
        enqueue(queue, &request(0, fine, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert!(!signaled(event), "nothing failed yet");

        enqueue(queue, &past);
        enqueue(queue, &request(ZLIB, bad_stream, 16, file, 0, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        assert_eq!(wait(array, 1), END_OF_FILE);
        assert!(signaled(event));
        let (count, record) = retrieve(queue);
        assert_eq!(count, 2);
        let failure = (record.hresult, record.command_type);
        assert_eq!(failure, (END_OF_FILE, COMMAND_REQUEST));
        assert_eq!(record.options, 0);
        assert_eq!(record.destination, past_end);
        assert_eq!((record.destination_size, record.source_size), (16, 16));
        assert_eq!((record.file_offset, record.tag), (4090, 0x1234));
        assert!(record.source.is_null());
        let len = record.filename.iter().position(|&c| c == 0).unwrap();
        let path = String::from_utf16(&record.filename[..len]).unwrap();
        assert_eq!(std::path::Path::new(&path), dir.path().join("data.bin"));
        let name = CStr::from_bytes_until_nul(&record.name).unwrap();
        assert_eq!(name, c"past the end");

        assert!(!signaled(event));
        let (count, record) = retrieve(queue);
        let none = (count, record.command_type, record.hresult);
        assert_eq!(none, (0, COMMAND_NONE, 0));
        void(queue, 0x40);
    }

    #[test]
    fn half_a_queue_waits_for_the_submit() {
        use crate::modules::xmem;
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let [stale, right] = pages;
        let plain = pattern(64);
        let mut list = [stale];
        let (queue, array) = (new_queue(1), status_array(1));
        for i in 0..100 {
            let mut r = request(
                PAGE_DESTINATION | MEMORY_SOURCE,
                list.as_mut_ptr().cast(),
                plain.len(),
                plain.as_ptr().cast(),
                0,
                plain.len(),
            );
            r.page_offset = i * 64;
            enqueue(queue, &r);
        }
        std::thread::sleep(Duration::from_millis(50));
        unsafe { std::ptr::write_volatile(list.as_mut_ptr(), right) };
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let bytes = |page: usize| -> Vec<u8> {
            xmem::page_window(&[page], 0, 6400).unwrap().bytes().to_vec()
        };
        assert!(bytes(stale) == [0; 6400], "written to the page the list named before");
        assert!(bytes(right) == plain.repeat(100), "not written to the page the list names");
    }

    #[test]
    fn a_full_queue_submits_itself() {
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"small".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut outs = [[0u8; 16]; 4];
        for out in &mut outs[..2] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        enqueue_status(queue, array, 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(result(array, 0), E_PENDING, "three of four: not submitted");
        for out in &mut outs[2..] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        assert_eq!(wait(array, 0), S_OK);
        void(queue, 0x40);
        assert!(outs[..2].iter().all(|out| out[..] == pattern(64)[8..24]));
    }

    #[repr(C)]
    struct TestFence {
        vtable: *const Methods<11>,
        refs: AtomicU32,
        value: AtomicU64,
    }

    extern "system" fn fence_add_ref(this: *const TestFence) -> u32 {
        unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }
    extern "system" fn fence_release(this: *const TestFence) -> u32 {
        unsafe { &*this }.refs.fetch_sub(1, Ordering::Relaxed) - 1
    }
    extern "system" fn fence_signal(this: *const TestFence, value: u64) -> HRESULT {
        unsafe { &*this }.value.store(value, Ordering::Release);
        S_OK
    }

    static TEST_FENCE_TABLE: Methods<11> = Methods({
        let mut table = [std::ptr::null::<()>(); 11];
        table[1] = fence_add_ref as *const ();
        table[2] = fence_release as *const ();
        table[10] = fence_signal as *const ();
        table
    });

    #[test]
    fn signals_and_events_come_after_the_reads_before_them() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let (_dir, file) = file_with(&pattern(64));
        let queue = new_queue(0);
        let fence = TestFence {
            vtable: &TEST_FENCE_TABLE,
            refs: AtomicU32::new(1),
            value: AtomicU64::new(0),
        };
        let fence_ptr = (&raw const fence).cast_mut().cast::<c_void>();
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        let signal: extern "system" fn(*mut c_void, *mut c_void, u64) = call(queue, 0x28);
        signal(queue, fence_ptr, 5);
        let set_event: extern "system" fn(*mut c_void, HANDLE) = call(queue, 0x60);
        set_event(queue, event);
        assert_eq!(fence.refs.load(Ordering::Relaxed), 2, "held while queued");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(fence.value.load(Ordering::Acquire), 0, "signalled before the submit");
        void(queue, 0x30);
        assert_eq!(unsafe { WaitForSingleObject(event, 10_000) }, WAIT_OBJECT_0);
        let start = std::time::Instant::now();
        while fence.refs.load(Ordering::Acquire) != 1 {
            assert!(start.elapsed() < Duration::from_secs(10), "never signalled");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fence.value.load(Ordering::Acquire), 5);
        assert_eq!(out[..], pattern(64)[8..24], "the event came before the read finished");
        void(queue, 0x40);
        unsafe { CloseHandle(event) };
    }

    #[test]
    fn older_factory_ids_and_file_handles() {
        for iid in [FACTORY_X, FACTORY_X1] {
            let mut f = std::ptr::null_mut();
            assert_eq!(DStorageGetFactory(&iid, &mut f), S_OK, "{iid}");
            assert_eq!(f, factory());
        }
        let (_dir, file) = file_with(&pattern(1234));
        let get: extern "system" fn(*mut c_void) -> HANDLE = call(file, 0x20);
        let handle = get(file);
        assert!(!handle.is_null());
        let mut size = 0i64;
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::Storage::FileSystem::GetFileSizeEx;
            assert_ne!(GetFileSizeEx(handle, &mut size), 0);
            assert_ne!(CloseHandle(handle), 0);
        }
        assert_eq!(size, 1234);
        void(file, 0x18);
        void(file, 0x10);
    }

    #[test]
    fn a_queue_without_options_submits_itself_at_half() {
        #[repr(C)]
        struct Desc {
            source_type: u64,
            capacity: u16,
            priority: i8,
            name: *const c_char,
        }
        assert_eq!(size_of::<Desc>(), 0x18);
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const Desc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x18);
        let desc = Desc {
            source_type: 0,
            capacity: 4,
            priority: 0,
            name: c"auto".as_ptr(),
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        enqueue_status(queue, array, 0);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out[..], pattern(64)[8..24]);
        void(queue, 0x40);
    }

    #[test]
    fn query_reports_the_description_and_room() {
        let queue = new_queue(1);
        let mut info1 = [0u8; 0x28];
        let query1: extern "system" fn(*mut c_void, *mut u8) = call(queue, 0x68);
        query1(queue, info1.as_mut_ptr());
        let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        assert_eq!(info1[0], 1, "source type");
        assert_eq!(u16_at(&info1, 8), 0x80, "capacity");
        assert_eq!(info1[0x18], 1, "options: auto-submit disabled");
        assert_eq!(u16_at(&info1, 0x20), 0x7f, "empty slots, one kept free");
        let mut info = [0u8; 0x20];
        let query: extern "system" fn(*mut c_void, *mut u8) = call(queue, 0x58);
        query(queue, info.as_mut_ptr());
        assert_eq!(u16_at(&info, 8), 0x80);
        assert_eq!(u16_at(&info, 0x18), 0x7f);
        let (count, _) = retrieve(queue);
        assert_eq!(count, 0, "no failures");
        assert!(!signaled(error_event(queue)));
        void(queue, 0x40);
    }

    #[test]
    fn a_list_that_changes_during_the_write_has_its_new_pages_written() {
        use crate::modules::xmem;
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        for old in [[pages[0], pages[1]], [pages[1], pages[0]]] {
            let new = [pages[3], pages[2]];
            let mut list = old;
            let at = list.as_mut_ptr();
            let len = PAGE + 100;
            let r = request(PAGE_DESTINATION, at.cast(), len, std::ptr::null(), 0, len);
            let mut runs = 0;
            let written = into_destination(&r, len, |out| {
                runs += 1;
                out.fill(0xa5);
                unsafe { at.cast::<[usize; 2]>().write_volatile(new) };
                Ok(out.len())
            });
            assert_eq!((written, runs), (Ok(()), 2));
            assert!(xmem::page_window(&new[..1], 0, PAGE).unwrap().bytes().iter().all(|&b| b == 0xa5));
            assert!(xmem::page_window(&new[1..], 0, 100).unwrap().bytes().iter().all(|&b| b == 0xa5));
            for page in new {
                xmem::page_window(&[page], 0, PAGE).unwrap().bytes().fill(0);
            }
        }
    }

    #[test]
    fn a_read_into_memory_guarded_for_a_moment_is_tried_again() {
        use leila_gpu::memcalls::sys::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, PAGE_READONLY, VirtualAlloc, VirtualProtect,
        };
        let plain = pattern(3 * 4096);
        let (_dir, file) = file_with(&plain);
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), plain.len(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert_ne!(at, 0);
        let protect = move |to| {
            let mut old = 0;
            unsafe { VirtualProtect((at + 4096) as *const _, 4096, to, &mut old) }
        };
        assert_ne!(protect(PAGE_READONLY), 0);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            protect(PAGE_READWRITE)
        });
        let r = request(0, at as *mut c_void, plain.len(), file, 0, plain.len());
        assert_eq!(execute(&r, || ()), Ok(()));
        assert_ne!(opener.join().unwrap(), 0);
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, plain.len()) }, plain);
    }

    #[test]
    #[ignore = "a benchmark"]
    fn read_bench() {
        const THREADS: usize = 24;
        const SIZE: usize = 48 << 10;
        const READS: usize = 12_000;
        let path = std::env::var("LEILA_BENCH_FILE").expect("LEILA_BENCH_FILE");
        let len = std::fs::metadata(&path).unwrap().len();
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..2 {
            for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct, Io::Windows] {
                let file = Files::open_for_test(&path, mode);
                let at: Vec<u64> = (0..READS).map(|_| (random() % (len - SIZE as u64)) & !15).collect();
                for pass in ["cold", "again"] {
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let busy = AtomicU64::new(0);
                    let start = Instant::now();
                    std::thread::scope(|s| {
                        for _ in 0..THREADS {
                            s.spawn(|| {
                                let mut out = vec![0u8; SIZE];
                                while let Some(&at) = at.get(next.fetch_add(1, Ordering::Relaxed)) {
                                    let began = Instant::now();
                                    let mut done = 0;
                                    while done < SIZE {
                                        done += file.read_at(&mut out[done..], at + done as u64).unwrap();
                                    }
                                    busy.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                                }
                            });
                        }
                    });
                    let took = start.elapsed().as_secs_f64();
                    println!(
                        "{round} {mode:?} {pass}: {:.0} MB/s, {:.2} ms a read",
                        (READS * SIZE) as f64 / took / 1e6,
                        busy.load(Ordering::Relaxed) as f64 / READS as f64 / 1e3
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "a benchmark"]
    fn decode_bench() {
        let dir = std::path::PathBuf::from(std::env::var("LEILA_BENCH_CHUNKS").expect("LEILA_BENCH_CHUNKS"));
        let blob = std::fs::read(dir.join("chunks.bin")).unwrap();
        let index = std::fs::read_to_string(dir.join("chunks.tsv")).unwrap();
        let tables = Tables::builtin().unwrap();
        let mut kinds: BTreeMap<u32, Vec<(usize, usize, usize)>> = BTreeMap::new();
        for line in index.lines() {
            let v: Vec<usize> = line.split('\t').map(|f| f.parse().unwrap()).collect();
            kinds.entry(v[0] as u32).or_default().push((v[1], v[2], v[3]));
        }
        let mut out = Vec::new();
        for (kind, chunks) in &kinds {
            let (mut failed, mut bytes, mut packed) = (0, 0, 0);
            let start = Instant::now();
            for &(at, len, size) in chunks {
                out.resize(size, 0);
                let source = &blob[at..at + len];
                let ok = if *kind == 32 {
                    inflate(source, &mut out).is_ok()
                } else {
                    bcpack::decode((kind >> 2) as u8, source, &mut out, &tables).is_ok()
                };
                failed += usize::from(!ok);
                (bytes, packed) = (bytes + size, packed + len);
            }
            let took = start.elapsed().as_secs_f64();
            println!(
                "kind {kind}: {} chunks, {} failed, {:.1} MB packed, {:.1} MB out, {:.0} MB/s out, {:.1} us a chunk",
                chunks.len(),
                failed,
                packed as f64 / 1e6,
                bytes as f64 / 1e6,
                bytes as f64 / took / 1e6,
                took * 1e6 / chunks.len() as f64
            );
        }
    }

    #[test]
    fn a_file_another_handle_writes_and_may_delete_is_opened_again() {
        use std::os::windows::fs::{FileExt, OpenOptionsExt};
        use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
        use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
        let every = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.bin");
        std::fs::write(&path, pattern(8192)).unwrap();
        let _writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(every)
            .open(&path)
            .unwrap();
        let first = std::fs::OpenOptions::new().read(true).share_mode(every).open(&path).unwrap();
        let again = reopen(&first, 0).expect("opened again beside a writer");
        let mut out = [0u8; 16];
        assert_eq!(again.seek_read(&mut out, 100).unwrap(), 16);
        assert_eq!(out[..], pattern(8192)[100..116]);
    }

    #[test]
    fn every_way_of_reading_gives_the_same_bytes() {
        let plain = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, &plain).unwrap();
        for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct, Io::Windows] {
            let file = Files::open_for_test(path.to_str().unwrap(), mode);
            for (at, len) in [(0, 4096), (1, 100), (4095, 2), (8192, 200_000), (12_345, 250_000), (299_990, 11), (300_000, 1)] {
                let mut out = vec![0u8; len];
                let mut done = 0;
                while done < len {
                    let n = file.read_at(&mut out[done..], (at + done) as u64).unwrap();
                    assert_ne!(n, 0, "{mode:?} {at} {len}");
                    done += n;
                }
                assert!(out == plain[at..at + len], "{mode:?} {at} {len}");
            }
            let mut out = [0u8; 16];
            assert_eq!(file.read_at(&mut out, 299_999).unwrap(), 2, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 300_001).unwrap(), 0, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 400_000).unwrap(), 0, "{mode:?}");
        }
    }

    #[test]
    #[ignore = "requires experimental bridge and Microsoft runtime beside test executable"]
    fn native_dispatch_reads_and_falls_back_on_end_of_file() {
        let data = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-data.bin");
        std::fs::write(&path, &data).unwrap();
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        assert!(file.native.get().is_none(), "native must open lazily");
        let mut valid = vec![0u8; 100];
        assert_eq!(file.read_owned_at(&mut valid, 0, 239).unwrap(), valid.len());
        assert!(file.native.get().is_some_and(Option::is_some), "native bridge did not load");
        assert_eq!(&valid[..], &data[239..339]);
        let mut eof = vec![0u8; 16];
        assert_eq!(file.read_owned_at(&mut eof, 0, 299_999).unwrap(), 2);
        assert_eq!(&eof[..2], &data[299_999..]);
        assert_eq!(file.read_owned_at(&mut eof, 0, 300_001).unwrap(), 0);
    }

    #[test]
    fn oversized_native_staging_request_reads_through_win32() {
        let data = pattern(16 * 1024 * 1024 + 1);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized-staging.bin");
        std::fs::write(&path, &data).unwrap();
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        let mut actual = vec![0; data.len()];
        assert_eq!(file.read_owned_at(&mut actual, 0, 0).unwrap(), data.len());
        assert!(actual == data, "Win32 read changed the bytes");
        assert!(file.native.get().is_none(), "oversized read must not open the native bridge");
    }

    #[test]
    #[ignore = "requires experimental bridge and Microsoft runtime beside test executable"]
    fn native_dispatch_concurrent_reads_match() {
        let data = pattern(1_000_000);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-concurrent.bin");
        std::fs::write(&path, &data).unwrap();
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        assert!(file.native.get().is_none(), "native must open lazily");
        std::thread::scope(|scope| {
            for worker in 0..4usize {
                let file = &file;
                let data = &data;
                scope.spawn(move || {
                    for i in 0..50 {
                        let at = worker * 50_000 + i * 239;
                        let mut actual = vec![0; 8193];
                        assert_eq!(file.read_owned_at(&mut actual, 0, at as u64).unwrap(), actual.len());
                        assert_eq!(&actual[..], &data[at..at + actual.len()]);
                    }
                });
            }
        });
        assert!(file.native.get().is_some_and(Option::is_some), "native bridge did not load");
    }

    #[test]
    #[ignore = "requires test-only simulated-stall bridge, never use in production"]
    fn native_dispatch_falls_back_after_simulated_stall() {
        let path = std::env::temp_dir().join(format!("leila-files-timeout-{}", std::process::id()));
        let data = pattern(300_001);
        std::fs::write(&path, &data).unwrap();
        println!("FILE={}", path.display());
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        assert!(file.native.get().is_none(), "native must open lazily");
        let mut actual = vec![0u8; 100];
        let start = std::time::Instant::now();
        assert_eq!(file.read_owned_at(&mut actual, 0, 239).unwrap(), 100);
        assert!(start.elapsed().as_millis() >= 90 && start.elapsed().as_secs() < 3);
        assert!(file.native.get().is_some_and(Option::is_some), "test bridge did not load");
        assert_eq!(&actual[..], &data[239..339]);
        let start = std::time::Instant::now();
        assert_eq!(file.read_owned_at(&mut actual, 0, 239).unwrap(), 100);
        assert!(start.elapsed().as_millis() < 90, "native must disable after a timeout");
        assert_eq!(&actual[..], &data[239..339]);
        let reopened = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        assert!(reopened.native.get().is_none(), "native must open lazily");
        assert_eq!(reopened.read_owned_at(&mut actual, 0, 239).unwrap(), 100);
        assert!(reopened.native.get().is_some_and(Option::is_none), "new native opens must stop after a timeout");
        assert_eq!(&actual[..], &data[239..339]);
    }

    #[test]
    #[ignore = "requires bridge and LEILA_DSTORAGE_IO=windows in a fresh test process"]
    fn native_only_reads_owned_compressed_source() {
        let plain = pattern(80_000);
        let packed = compress_zlib(&plain);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, source) = file_with(&contents);
        let files = &unsafe { &*source.cast::<Instance<File>>() }.state.files;
        assert!(files.native.get().is_none(), "raw-only file must not open native bridge");
        let attempts = NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed);
        let guest_reads = GUEST_WIN32_READS.load(Ordering::Relaxed);
        let mut raw = vec![0u8; 1000];
        let r = request(0, raw.as_mut_ptr().cast(), raw.len(), source, 5000, raw.len());
        assert_eq!(execute(&r, || ()), Ok(()));
        assert_eq!(&raw[..], &plain[5000..6000]);
        assert_eq!(NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed), attempts,
            "raw guest destination must never use native memcpy");
        assert!(GUEST_WIN32_READS.load(Ordering::Relaxed) > guest_reads);
        assert!(files.native.get().is_none(), "raw guest read must not initialize native bridge");
        let mut inflated = vec![0u8; plain.len()];
        let r = request(ZLIB, inflated.as_mut_ptr().cast(), inflated.len(), source,
            plain.len() as u64, packed.len());
        let successes = NATIVE_READ_SUCCESSES.load(Ordering::Relaxed);
        assert_eq!(execute(&r, || ()), Ok(()));
        assert_eq!(inflated, plain);
        assert!(files.native.get().is_some_and(Option::is_some), "native bridge not loaded");
        assert!(NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed) > attempts);
        assert!(NATIVE_READ_SUCCESSES.load(Ordering::Relaxed) > successes,
            "compressed owned source must actually use native reads");
    }

    #[test]
    #[ignore = "requires test-only busy-then-fail bridge, never use in production"]
    fn native_busy_does_not_hide_later_failures() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::INFO).with_writer(move || Sink(writer.clone())).finish();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-errors.bin");
        let data = pattern(4096);
        std::fs::write(&path, &data).unwrap();
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        let before = [NATIVE_READ_BUSY.load(Ordering::Relaxed), NATIVE_READ_ERRORS.load(Ordering::Relaxed),
            NATIVE_READ_TIMEOUTS.load(Ordering::Relaxed), NATIVE_READ_ABORTS.load(Ordering::Relaxed),
            NATIVE_READ_FALLBACKS.load(Ordering::Relaxed)];
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..4 {
                let mut out = vec![0; 100];
                assert_eq!(file.read_owned_at(&mut out, 0, 239).unwrap(), 100);
                assert_eq!(&out[..], &data[239..339]);
            }
        });
        assert!(file.native.get().is_some_and(Option::is_some));
        let after = [NATIVE_READ_BUSY.load(Ordering::Relaxed), NATIVE_READ_ERRORS.load(Ordering::Relaxed),
            NATIVE_READ_TIMEOUTS.load(Ordering::Relaxed), NATIVE_READ_ABORTS.load(Ordering::Relaxed),
            NATIVE_READ_FALLBACKS.load(Ordering::Relaxed)];
        assert_eq!(after, [before[0]+1, before[1]+1, before[2]+1, before[3]+1, before[4]+4]);
        let log = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
        assert!(log.contains("INFO") && log.contains("native staging busy"), "{log}");
        assert!(log.contains("WARN") && log.contains("native staging read failed"), "{log}");
        assert!(log.contains("WARN") && log.contains("native staging timed out"), "{log}");
        assert!(log.contains("WARN") && log.contains("native staging aborted or disabled"), "{log}");
    }

    #[test]
    #[ignore = "synthetic cache-hot native-read benchmark; requires native bridge"]
    fn native_staging_saturation_benchmark() {
        use std::sync::{Arc, Barrier, Mutex};
        let data = pattern(4 * 1024 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-bench.bin");
        std::fs::write(&path, &data).unwrap();
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        let barrier = Arc::new(Barrier::new(13));
        let durations = Mutex::new(Vec::with_capacity(1200));
        let started = std::time::Instant::now();
        std::thread::scope(|scope| {
            for worker in 0..12usize {
                let file = &file;
                let data = &data;
                let durations = &durations;
                let barrier = barrier.clone();
                scope.spawn(move || {
                    let mut out = vec![0; 65_536];
                    barrier.wait();
                    for i in 0..100usize {
                        let at = (worker * 71_113 + i * 47_119) % (data.len() - out.len());
                        let start = std::time::Instant::now();
                        assert_eq!(file.read_owned_at(&mut out, 0, at as u64).unwrap(), out.len());
                        durations.lock().unwrap().push(start.elapsed().as_micros() as u64);
                        assert_eq!(&out[..], &data[at..at+out.len()]);
                    }
                });
            }
            barrier.wait();
        });
        let elapsed_ms = started.elapsed().as_millis();
        let mut samples = durations.into_inner().unwrap();
        samples.sort_unstable();
        assert_eq!(samples.len(), 1200);
        assert!(file.native.get().is_some_and(Option::is_some), "native bridge unavailable");
        println!("BENCH elapsed_ms={elapsed_ms} p50_us={} p95_us={} attempts={} success={} busy={} other_errors={}",
            samples[600], samples[1140], NATIVE_READ_ATTEMPTS.load(Ordering::Relaxed),
            NATIVE_READ_SUCCESSES.load(Ordering::Relaxed), NATIVE_READ_BUSY.load(Ordering::Relaxed),
            NATIVE_READ_ERRORS.load(Ordering::Relaxed));
    }

    #[test]
    #[ignore = "requires native bridge in a fresh test process"]
    fn native_snapshots_and_effective_limits_are_reported() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::INFO).with_writer(move || Sink(writer.clone())).finish();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-snapshots.bin");
        let data = pattern(4096);
        std::fs::write(&path, &data).unwrap();
        let file = Files::open_for_test(path.to_str().unwrap(), Io::Windows);
        tracing::subscriber::with_default(subscriber, || {
            for _ in 0..256 {
                let mut out = vec![0; 100];
                assert_eq!(file.read_owned_at(&mut out, 0, 239).unwrap(), 100);
                assert_eq!(&out[..], &data[239..339]);
            }
        });
        assert!(file.native.get().is_some_and(Option::is_some));
        let log = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
        for threshold in [1, 16, 64, 256] {
            assert!(log.contains(&format!("native_completed_total={threshold}")), "{log}");
        }
        if std::env::var("LEILA_DS_EXPECT_LIMITS").as_deref() == Ok("1") {
            assert!(log.contains("slots=12") && log.contains("wait_ms=0") && log.contains("staging_bytes=67108864"), "{log}");
        } else {
            assert!(log.contains("effective limits unavailable"), "{log}");
        }
    }

    fn lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            next: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            since: None,
            running_since: HashMap::new(),
        }
    }

    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let mut r = request(options, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (r.destination_size, r.source_size) = (size, size);
        let lane = lanes.lanes.get_mut(&id).unwrap();
        let note = Note::default();
        lane.unsubmitted.push(Command::Read(Read::new(r, note)));
    }

    #[test]
    fn queued_reads_keep_the_file_open_until_completion() {
        let contents = pattern(64);
        let (dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut buffers = [[0u8; 16]; 2];
        for (i, out) in buffers.iter_mut().enumerate() {
            enqueue(
                queue,
                &request(
                    0,
                    out.as_mut_ptr().cast(),
                    out.len(),
                    file,
                    (i * out.len()) as u64,
                    out.len(),
                ),
            );
        }
        enqueue_status(queue, array, 0);
        assert_eq!(release(file.cast::<Instance<File>>()), 2);

        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        std::fs::remove_file(dir.path().join("data.bin")).unwrap();
        assert_eq!(buffers[0], contents[..16]);
        assert_eq!(buffers[1], contents[16..32]);
        assert_eq!(release(queue.cast::<Instance<Queue>>()), 0);
        assert_eq!(release(array.cast::<Instance<StatusArray>>()), 0);
    }

    #[test]
    fn closing_a_queue_releases_unsubmitted_file_reads() {
        let (dir, file) = file_with(&pattern(64));
        let queue = new_queue(0);
        let mut out = [0u8; 16];
        enqueue(
            queue,
            &request(0, out.as_mut_ptr().cast(), out.len(), file, 0, out.len()),
        );
        assert_eq!(release(file.cast::<Instance<File>>()), 1);

        void(queue, 0x40);
        std::fs::remove_file(dir.path().join("data.bin")).unwrap();
        assert_eq!(out, [0; 16]);
        assert_eq!(release(queue.cast::<Instance<Queue>>()), 0);
    }

    #[test]
    fn read_into_rejects_a_null_source() {
        let mut out = [0u8; 1];
        for options in [0, MEMORY_SOURCE] {
            let r = request(options, out.as_mut_ptr().cast(), 1, std::ptr::null(), 0, 1);
            assert_eq!(read_into(&r, &mut out), Err(E_INVALIDARG));
        }
    }

    #[test]
    fn a_head_too_big_for_staging_lets_the_next_lane_start() {
        for next in [false, true] {
            let mut l = lanes(100);
            l.next = next;
            l.lanes.insert(0, Lane::new(1, 64));
            l.lanes.insert(1, Lane::new(1, 64));
            read(&mut l, 0, ZLIB, 50);
            read(&mut l, 0, ZLIB, 80);
            read(&mut l, 1, ZLIB, 30);
            l.submit(0, false);
            l.submit(1, false);
            let first = l.start().unwrap();
            assert_eq!((first.lane, l.staged), (0, 50));
            l.lanes.get_mut(&1).unwrap().clock = 1000;
            match l.start() {
                None => assert!(!next && l.refused == 1, "50 + 80 > 100"),
                Some(job) => {
                    assert!(next);
                    assert_eq!((job.lane, job.staging, l.staged, l.refused), (1, 30, 80, 0));
                    assert!(l.starved);
                    l.finish(job, Ok(()));
                }
            }
            l.finish(first, Ok(()));
            assert_eq!(l.start().unwrap().lane, 0);
        }
    }

    #[test]
    fn priorities_share_by_bytes_about_tenfold() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 4096));
        l.lanes.insert(1, Lane::new(1, 4096));
        l.lanes.insert(2, Lane::new(2, 4096));
        for _ in 0..400 {
            for id in 0..3 {
                read(&mut l, id, 0, 4096);
            }
        }
        (0..3).for_each(|id| l.submit(id, false));
        let mut started = [0u32; 3];
        for _ in 0..330 {
            let job = l.start().unwrap();
            started[job.lane as usize] += 1;
            l.finish(job, Ok(()));
        }
        assert_eq!(started[1] + started[2], 300, "{started:?}");
        assert_eq!(started[0], 30, "{started:?}");
        assert!(started[1].abs_diff(started[2]) <= 1, "{started:?}");
    }

    #[test]
    fn staging_bounds_compressed_bytes_in_flight() {
        let mut l = lanes(100);
        l.lanes.insert(0, Lane::new(0, 64));
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, 0, 1000);
        l.submit(0, false);
        let first = l.start().unwrap();
        assert!(l.start().is_none(), "60 + 60 > 100");
        l.finish(first, Ok(()));
        let second = l.start().unwrap();
        let raw = l.start().unwrap();
        assert_eq!((second.staging, raw.staging), (60, 0));
        read(&mut l, 0, ZLIB, 500);
        l.submit(0, false);
        assert!(l.start().is_none());
        l.finish(second, Ok(()));
        assert!(l.start().is_some());
    }

    #[test]
    fn a_poll_sees_an_entry_written_while_it_waits() {
        let array = status_array(1).cast::<Instance<StatusArray>>();
        let entry = || &unsafe { &*array }.state.entries[0];
        entry().store(E_PENDING, Ordering::Release);
        assert!(!wait_written(array, 0, 100), "nothing writes it");
        let at = array as usize;
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2));
            unsafe { &*(at as Array) }.state.entries[0].store(S_OK, Ordering::Release);
            wake_pollers();
        });
        assert!(wait_written(array, 0, 5_000_000));
        writer.join().unwrap();
        void(array.cast(), 0x10);
    }

    #[test]
    fn a_status_waits_for_every_earlier_read() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            Command::Status(Status { array, index, enqueued: 0 })
        };
        read(&mut l, 0, 0, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        for entry in unsafe { &(*array).state.entries }.iter() {
            entry.store(E_PENDING, Ordering::Release);
        }
        l.submit(0, false);
        let [first, second, last] = std::array::from_fn(|_| l.start().unwrap());
        l.finish(last, Ok(()));
        l.finish(first, Ok(()));
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(second, Err(INVALID_DATA));
        assert_eq!(results(), (INVALID_DATA, S_OK));
    }

    #[test]
    fn zlib_then_bcpack() {
        with_test_tables();
        let packed = compress_zlib(&BC4_STREAM);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        let options = ZLIB | 4 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 16, file, 0, packed.len());
        r.intermediate_size = BC4_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    fn with_test_tables() {
        static DIR: OnceLock<()> = OnceLock::new();
        DIR.get_or_init(|| {
            let mut t = Vec::new();
            for m in 0..128 {
                let g = m / 16;
                for b in 0..9 {
                    let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                    t.extend_from_slice(&f.to_le_bytes());
                }
            }
            t.extend([0; 256 + 64 + 256]);
            t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
            t.resize(bcpack::TABLES_SIZE, 0);
            let dir = tempfile::tempdir().unwrap().keep();
            std::fs::write(dir.join("tables.bin"), t).unwrap();
            use_bcpack_tables(dir);
        });
    }

    const BC4_STREAM: [u8; 88] = [
        0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 4, 4, 4, 4, 1, 1, 1, 1, 0x10, 0x10, 0x10, 0x10, 2, 1,
        0, 0, 0, 0, 0, 0, 0, 0, 0x14, 5, 0x20, 0x68, 0xb0, 0xf8, 3, 3, 2, 2, 0x24, 0x24, 0x24,
        0x24, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 0x10, 0x10, 0x10, 0x10, 0, 0, 0, 0,
        0x20, 0x68, 0xb0, 0xf8, 0x24, 0x24, 0x24, 0x24, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    fn bc4_blocks() -> [u8; 16] {
        let code = [0u64, 2, 3, 4, 5, 6, 7, 1];
        let block = |e0: u64, e1: u64, add: usize| {
            let bits = (0..16).fold(0, |a, p| a | code[(p + add) & 7] << (16 + 3 * p));
            (e0 | e1 << 8 | bits).to_le_bytes()
        };
        let mut out = [0; 16];
        out[..8].copy_from_slice(&block(138, 125, 0));
        out[8..].copy_from_slice(&block(139, 126, 1));
        out
    }

    #[test]
    fn bcpack_requests_unpack_into_the_destination() {
        with_test_tables();
        let mut contents = pattern(100);
        contents.extend_from_slice(&BC4_STREAM);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(4 << 1, out.as_mut_ptr().cast(), 16, file, 100, 88));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn bc2_requests_support_file_memory_and_zlib_sources() {
        with_test_tables();
        let packed = [
            0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 4, 4, 4, 4,
            1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0,
            2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1,
            2, 2, 2, 2, 2, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 4,
            4, 4, 4, 4, 5, 5, 1, 1, 4, 16, 4, 1, 1, 0, 0, 1,
            8, 1, 2, 2, 2, 2, 0, 0, 0, 0, 0, 1, 1, 2, 9, 2,
            3, 3, 2, 2, 5, 17, 5, 2, 2, 0, 0,
        ];
        let expected = [0x88u8, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88,
                        0, 0, 0, 0, 0xaa, 0xaa, 0xaa, 0xaa];
        for memory in [false, true] {
            for zlib in [false, true] {
                let source = if zlib { compress_zlib(&packed) } else { packed.to_vec() };
                let (_dir, file) = file_with(&source);
                let (queue, array) = (new_queue(u64::from(memory)), status_array(1));
                let mut out = [0xa5u8; 16];
                let options = (2 << 1) | if memory { MEMORY_SOURCE } else { 0 }
                    | if zlib { ZLIB } else { 0 };
                let origin = if memory { source.as_ptr().cast() } else { file };
                let mut r = request(options, out.as_mut_ptr().cast(), out.len(), origin, 0, source.len());
                r.intermediate_size = packed.len() as u32;
                enqueue(queue, &r);
                enqueue_status(queue, array, 0);
                void(queue, 0x30);
                assert_eq!(wait(array, 0), S_OK, "memory={memory} zlib={zlib}");
                assert_eq!(out, expected, "memory={memory} zlib={zlib}");
            }
        }
    }

    #[test]
    fn a_closed_queue_completes_nothing() {
        let (_dir, file) = file_with(&pattern(64));
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x40);
        void(queue, 0x30);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(result(array, 0), E_PENDING);
        assert_eq!(out, [0; 16]);
    }

    #[test]
    fn physical_page_destinations() {
        use crate::modules::xmem;
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()),
            1
        );
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            0x2000 | 0x2040_0000,
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(
            xmem::XMemMapPhysicalPages(mapped, 2, pages.as_ptr()),
            mapped
        );

        let plain = pattern(100);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            pages.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        r.page_offset = (PAGE - 40) as u64;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>().add(PAGE - 40), 100) };
        assert_eq!(seen, plain);
    }
    #[test]
    fn zlib_into_pages_in_place_and_across_allocations() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(
                xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
                1
            );
            pages
        };
        let (a, b) = (allocate(3), allocate(1));
        let plain = pattern(2 * PAGE + 100);
        let packed = compress_zlib(&plain);
        let mut destinations = [a.clone(), vec![a[0], a[1], b[0]]];
        let (queue, array) = (new_queue(1), status_array(1));
        for pages in &mut destinations {
            let mut r = request(
                ZLIB | PAGE_DESTINATION | MEMORY_SOURCE,
                pages.as_mut_ptr().cast(),
                plain.len(),
                packed.as_ptr().cast(),
                0,
                packed.len(),
            );
            r.page_offset = 50;
            enqueue(queue, &r);
        }
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        for pages in &destinations {
            let mapped = xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                0x2000 | 0x2040_0000,
                0,
                0x04,
            );
            assert!(!mapped.is_null());
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, pages.as_ptr()),
                mapped
            );
            let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 3 * PAGE) };
            assert!(seen[..50].iter().all(|&b| b == 0));
            assert_eq!(seen[50..50 + plain.len()], plain);
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, std::ptr::null()),
                mapped
            );
        }
        assert_eq!(xmem::XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn zlib_inflate_handles_short_exact_empty_and_bad_streams() {
        let plain = pattern(65_537);
        let packed = compress_zlib(&plain);

        let mut exact = vec![0u8; plain.len()];
        assert_eq!(inflate(&packed, &mut exact), Ok(plain.len()));
        assert_eq!(exact, plain);

        let mut larger = vec![0xAA; plain.len() + 64];
        assert_eq!(
            inflate(&packed, &mut larger[..plain.len() + 32]),
            Ok(plain.len())
        );
        assert_eq!(&larger[..plain.len()], &plain[..]);
        assert!(larger[plain.len() + 32..].iter().all(|&b| b == 0xAA));

        let empty = compress_zlib(&[]);
        assert_eq!(inflate(&empty, &mut []), Ok(0));
        let mut scratch = [0x55u8; 4];
        assert_eq!(inflate(&empty, &mut scratch), Ok(0));

        let mut small = vec![0u8; plain.len() - 1];
        assert_eq!(inflate(&packed, &mut small), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut []), Err(INVALID_DATA));

        let mut out = vec![0u8; plain.len()];
        assert_eq!(
            inflate(&packed[..packed.len() - 1], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(
            inflate(&packed[..packed.len() / 2], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(inflate(&[], &mut out), Err(INVALID_DATA));

        let mut bad_adler = packed.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert_eq!(inflate(&bad_adler, &mut out), Err(INVALID_DATA));

        let mut bad_body = packed.clone();
        bad_body[2] ^= 0xFF;
        assert_eq!(inflate(&bad_body, &mut out), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut out), Ok(plain.len()));
        assert_eq!(out, plain);
    }

    #[test]
    fn the_legacy_queue_creation_and_query_interface() {
        let data = pattern(64);
        let (_dir, file) = file_with(&data);
        let create: extern "system" fn(*mut c_void, *const u8, *const Guid, Out) -> HRESULT = call(factory(), 0x18);
        let mut desc = [0u8; 0x18];
        desc[8..10].copy_from_slice(&64u16.to_le_bytes());
        desc[16..].copy_from_slice(&(c"old".as_ptr() as usize).to_le_bytes());
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), desc.as_ptr(), std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, data[..16]);

        type Query = extern "system" fn(*mut c_void, *const Guid, Out) -> HRESULT;
        let other = Guid::new(1, 2, 3, [4; 8]);
        for object in [factory(), queue, array] {
            let mut found = std::ptr::null_mut();
            assert_eq!(call::<Query>(object, 0)(object, &IUNKNOWN, &mut found), S_OK);
            assert_eq!(found, object);
            let mut found = object;
            assert_eq!(call::<Query>(object, 0)(object, &other, &mut found), E_NOINTERFACE);
            assert!(found.is_null());
        }
        let mut found = factory();
        assert_eq!(call::<Query>(found, 0)(found, &FACTORY, &mut found), S_OK);
        assert_eq!(found, factory());
        let mut f = factory();
        assert_eq!(DStorageGetFactory(&other, &mut f), E_NOINTERFACE);
        assert!(f.is_null());
        void(queue, 0x40);
        void(queue, 0x10);
    }

    #[test]
    fn spare_buffers_are_kept_within_the_budget() {
        assert!(within(0, 100, 0), "no budget: no bound");
        assert!(within(900, 100, 1000));
        assert!(!within(901, 100, 1000));
        assert!(!within(u64::MAX, 100, 1000), "no wraparound");
        let kept = AtomicU64::new(10);
        let budget = 260;
        assert!(scratch_keep(&kept, 100, budget));
        assert!(scratch_keep(&kept, 100, budget));
        assert!(!scratch_keep(&kept, 100, budget), "a third does not fit");
        assert_eq!(kept.load(Ordering::Relaxed), 210, "and is not counted");
        scratch_left(&kept, 100);
        assert!(scratch_keep(&kept, 100, budget), "room again");
        assert!(scratch_keep(&kept, 1 << 40, 0), "no budget, no bound");
        scratch_left(&kept, 1 << 40);
        scratch_left(&kept, 200);
        assert_eq!(kept.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn a_spare_buffer_is_reused_zeroed_and_counted_while_kept() {
        let spare = || SPARE.with_borrow(|s| s.0.len());
        std::thread::spawn(move || {
            let mut first = Scratch::zeroed(100_000);
            first.fill(0xAB);
            let at = first.as_ptr();
            let capacity = first.bytes.capacity();
            drop(first);
            assert_eq!(spare(), 1, "kept");
            assert!(KEPT.load(Ordering::Relaxed) >= capacity as u64, "and counted");
            let second = Scratch::zeroed(90_000);
            assert_eq!(second.as_ptr(), at, "the same memory");
            assert_eq!(second.len(), 90_000);
            assert!(second.iter().all(|&b| b == 0), "zeroed again");
            assert_eq!(spare(), 0, "in use, not spare");
            drop(second);
            let big = Scratch::zeroed(capacity + 1);
            assert!(big.iter().all(|&b| b == 0));
            drop(big);
            assert_eq!(spare(), 2);
            let huge = Scratch::zeroed(SPARE_MAX + 1);
            assert!(!huge.keep);
            drop(huge);
            assert_eq!(spare(), 2);
        })
        .join()
        .expect("the worker");
    }

    #[test]
    fn a_worker_keeps_three_spare_buffers_at_most() {
        std::thread::spawn(|| {
            let held: Vec<Scratch> = (0..SPARE_COUNT + 2).map(|_| Scratch::zeroed(70_000)).collect();
            drop(held);
            assert_eq!(SPARE.with_borrow(|s| s.0.len()), SPARE_COUNT);
        })
        .join()
        .expect("the worker");
    }
}

#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(QueueDesc, 32, {
            source_type: 0, capacity: 8, priority: 10, name: 16, options: 24,
        });
        assert_layout!(Request, 72, {
            options: 0, destination: 8, page_offset: 16, destination_size: 24, source: 32,
            offset: 40, source_size: 48, intermediate_size: 52, tag: 56, name: 64,
        });
        assert_layout!(ErrorRecord, 656, {
            failure_count: 0, hresult: 8, command_type: 12, options: 16, destination: 24,
            destination_size: 32, filename: 36, file_offset: 560, source: 568,
            source_size: 576, tag: 584, name: 592,
        });
    }
}
