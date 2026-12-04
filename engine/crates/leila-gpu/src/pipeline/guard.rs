use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, Sleep, WaitForSingleObject};

use super::make::Pending;

const SLOTS: usize = 128;
const CONTINUE_SEARCH: i32 = 0;
const SCREENS: u8 = 1;
const ASKED: u8 = 2;

static PENDING: [AtomicPtr<Pending>; SLOTS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; SLOTS];
static ROLE: [AtomicU8; SLOTS] = [const { AtomicU8::new(0) }; SLOTS];
static CRASHED: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];
static HELD: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];
static FAULT: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
static EVENT: AtomicUsize = AtomicUsize::new(0);
static CAUGHT: AtomicU64 = AtomicU64::new(0);
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static PARKED: AtomicUsize = AtomicUsize::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);
static CAP: AtomicUsize = AtomicUsize::new(usize::MAX);
static RUNNING: Mutex<usize> = Mutex::new(0);
static FREED: std::sync::Condvar = std::sync::Condvar::new();
static BAD_NOW: Mutex<Option<HashSet<String>>> = Mutex::new(None);

thread_local! {
    static SLOT: Cell<usize> = const { Cell::new(usize::MAX) };
    static IN_BUILD: Cell<usize> = const { Cell::new(0) };
    static COMPILING: Cell<bool> = const { Cell::new(false) };
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_COMPILER_GUARD").is_none_or(|v| v != "0"))
}

pub(super) fn building(p: &Pending, screens_only: bool, asked_only: bool, make: impl FnOnce()) {
    let slot = if on() { my_slot() } else { usize::MAX };
    if slot >= SLOTS || !installed() {
        return make();
    }
    PENDING[slot].store(std::ptr::from_ref(p).cast_mut(), Ordering::Release);
    ROLE[slot].store(u8::from(screens_only) * SCREENS | u8::from(asked_only) * ASKED, Ordering::Release);
    IN_BUILD.set(slot + 1);
    IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    make();
    IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    FINISHED.fetch_add(1, Ordering::AcqRel);
    IN_BUILD.set(0);
    PENDING[slot].store(std::ptr::null_mut(), Ordering::Release);
}

pub(super) fn limited<T>(compile: impl FnOnce() -> T) -> T {
    let cap = cap();
    if cap == usize::MAX {
        return compile();
    }
    {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        while *running >= CAP.load(Ordering::Acquire).min(cap) {
            running = FREED.wait(running).unwrap_or_else(|e| e.into_inner());
        }
        *running += 1;
    }
    COMPILING.set(true);
    let made = compile();
    COMPILING.set(false);
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
    FREED.notify_one();
    made
}

fn cap() -> usize {
    static AT_ONCE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AT_ONCE.get_or_init(|| {
        let asked = std::env::var("LEILA_AMD_COMPILES").ok().and_then(|v| v.trim().parse::<usize>().ok());
        let amd = leila_shader::emit::host::hardware_adapter()
            .is_some_and(|(_, name, _)| name.contains("AMD") || name.contains("Radeon"));
        let cap = match asked {
            Some(0) => usize::MAX,
            Some(n) => n,
            None if amd => 2,
            None => usize::MAX,
        };
        if cap != usize::MAX {
            tracing::info!(at_once = cap, "AMD card: at most this many pipelines compile at once, one after a compiler crash (LEILA_AMD_COMPILES, 0: no limit)");
        }
        cap
    })
}

pub(super) fn crashed_now(key: &str) -> bool {
    BAD_NOW.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|bad| bad.contains(key))
}

#[cfg(test)]
fn caught() -> u64 {
    CAUGHT.load(Ordering::Relaxed)
}

fn my_slot() -> usize {
    SLOT.with(|s| {
        if s.get() == usize::MAX {
            s.set(NEXT_SLOT.fetch_add(1, Ordering::Relaxed));
        }
        s.get()
    })
}

fn installed() -> bool {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("driver compiler guard: no event, a compiler crash ends the game");
            return;
        }
        if let Err(e) = std::thread::Builder::new().name("leila-compiler-guard".into()).spawn(watch) {
            tracing::warn!(error = %e, "driver compiler guard: no thread, a compiler crash ends the game");
            return;
        }
        EVENT.store(event as usize, Ordering::Release);
        unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
        tracing::info!("driver compiler guard: a pipeline whose compile crashes the driver is left out (LEILA_COMPILER_GUARD=0: off)");
    });
    EVENT.load(Ordering::Acquire) != 0
}

unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION {
        return CONTINUE_SEARCH;
    }
    let Ok(slot) = IN_BUILD.try_with(Cell::get) else {
        return CONTINUE_SEARCH;
    };
    if slot == 0 {
        return CONTINUE_SEARCH;
    }
    let slot = slot - 1;
    let _ = IN_BUILD.try_with(|c| c.set(0));
    HELD[slot].store(COMPILING.try_with(Cell::get).unwrap_or(false), Ordering::Relaxed);
    FAULT[slot].store(record.ExceptionAddress as u64, Ordering::Relaxed);
    PARKED.fetch_add(1, Ordering::AcqRel);
    CRASHED[slot].store(true, Ordering::Release);
    unsafe { SetEvent(EVENT.load(Ordering::Acquire) as HANDLE) };
    loop {
        unsafe { Sleep(INFINITE) };
    }
}

fn watch() {
    loop {
        let event = EVENT.load(Ordering::Acquire);
        if event == 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            continue;
        }
        unsafe { WaitForSingleObject(event as HANDLE, INFINITE) };
        for slot in 0..SLOTS {
            if CRASHED[slot].swap(false, Ordering::AcqRel) {
                recover(slot);
            }
        }
    }
}

fn recover(slot: usize) {
    let p = PENDING[slot].swap(std::ptr::null_mut(), Ordering::AcqRel);
    if p.is_null() {
        return;
    }
    let p: &Pending = unsafe { &*p };
    let n = CAUGHT.fetch_add(1, Ordering::Relaxed) + 1;
    let key = p.key().to_owned();
    BAD_NOW.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(key.clone());
    p.crashed();
    let at = FAULT[slot].load(Ordering::Relaxed);
    tracing::warn!(
        key, caught = n, module = %module_of(at), address = %format_args!("{at:#x}"), shaders = ?super::make::hashes(p),
        "the driver's compiler crashed making a pipeline: it is left out for this run, and pipelines now compile one at a time"
    );
    CAP.store(1, Ordering::Release);
    if HELD[slot].swap(false, Ordering::Relaxed) {
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        FREED.notify_all();
    }
    if cfg!(not(test)) {
        super::make::remember_crash(&key);
        stuck_watch();
        let role = ROLE[slot].load(Ordering::Acquire);
        let (screens_only, asked_only) = (role & SCREENS != 0, role & ASKED != 0);
        super::make::finished(p, !screens_only && !asked_only);
        if let Err(e) = super::make::spawn_worker(1000 + slot, screens_only, asked_only) {
            tracing::warn!(error = %e, "no pipeline worker in place of the one the driver's compiler crashed");
        }
    }
}

fn stuck_watch() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let spawned = std::thread::Builder::new().name("leila-compiler-stuck".into()).spawn(|| {
            let mut seen = FINISHED.load(Ordering::Acquire);
            let mut since = std::time::Instant::now();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let now = FINISHED.load(Ordering::Acquire);
                let waiting = IN_FLIGHT.load(Ordering::Acquire).saturating_sub(PARKED.load(Ordering::Acquire));
                if now != seen || waiting == 0 {
                    seen = now;
                    since = std::time::Instant::now();
                    continue;
                }
                if since.elapsed() >= std::time::Duration::from_secs(20) {
                    tracing::error!(waiting, "the graphics driver stopped making pipelines after its compiler crashed: the game closes, and the next launch leaves that pipeline out");
                    eprintln!("Leila: the graphics driver stopped responding after its shader compiler crashed. Start the game again: the pipeline that crashed it is now left out.");
                    std::process::exit(3);
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no watch for a driver stuck after a compiler crash");
        }
    });
}

fn module_of(address: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return "unknown".into();
    }
    let mut name = [0u16; 260];
    let len = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..len]);
    let file = path.rsplit('\\').next().unwrap_or(&path).to_owned();
    format!("{file}+{:#x}", address - module as u64)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_fault_in_a_guarded_build_parks_the_thread_and_settles_the_pipeline() {
        let p = std::sync::Arc::new(super::super::make::test_pending());
        let q = p.clone();
        let worker = std::thread::spawn(move || {
            super::building(&q, false, true, || {
                unsafe { std::ptr::read_volatile(8 as *const u64) };
            });
        });
        let began = std::time::Instant::now();
        while super::caught() == 0 && began.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(super::caught(), 1);
        assert!(super::crashed_now(p.key()));
        assert!(super::super::make::settled(&p));
        assert!(!worker.is_finished());
    }
}
