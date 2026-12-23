
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::make::Pending;

const SLOTS: usize = 64;
static CRASHED: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static EVENT: AtomicUsize = AtomicUsize::new(0);
const FILE: &str = "compiler-crashes.txt";
static CRASHED_NOW: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static HAS_CRASHED_NOW: AtomicBool = AtomicBool::new(false);

fn record_crash(key: &str) -> bool {
    let mut keys = CRASHED_NOW.lock().unwrap_or_else(|e| e.into_inner());
    if keys.iter().any(|k| k == key) {
        return false;
    }
    keys.push(key.to_owned());
    HAS_CRASHED_NOW.store(true, Ordering::Release);
    true
}

fn crashed_now(key: &str) -> bool {
    if !HAS_CRASHED_NOW.load(Ordering::Acquire) {
        return false;
    }
    let keys = CRASHED_NOW.lock().unwrap_or_else(|e| e.into_inner());
    keys.iter().any(|k| k == key)
}

thread_local! {
    static CURRENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

const BESIDE: usize = 1;

#[derive(Default)]
#[repr(align(8))]
struct Call {
    ended: Mutex<bool>,
    done: Condvar,
}

impl Call {
    fn end(&self) {
        *self.ended.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.done.notify_all();
    }

    fn wait(&self) {
        let ended = self.ended.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.done.wait_while(ended, |ended| !*ended).unwrap_or_else(|e| e.into_inner()));
    }
}

struct Ends(Arc<Call>);

impl Drop for Ends {
    fn drop(&mut self) {
        CURRENT.set(0);
        self.0.end();
    }
}

struct Work(&'static mut (dyn FnMut() + 'static));

unsafe impl Send for Work {}

impl Work {
    fn run(self) {
        (self.0)();
    }
}

fn beside<T>(create: &impl Fn() -> T) -> Option<T> {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority, SetThreadPriority};
    let call = Arc::new(Call::default());
    let mut made = None;
    {
        let mut work = || made = Some(create());
        let work: &mut (dyn FnMut() + '_) = &mut work;
        let work = Work(unsafe {
            std::mem::transmute::<&mut (dyn FnMut() + '_), &'static mut (dyn FnMut() + 'static)>(work)
        });
        let ends = Ends(call.clone());
        let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
        let mut builder = std::thread::Builder::new().name("leila-pipeline-beside".into());
        if let Some(stack) = super::make::worker_stack() {
            builder = builder.stack_size(stack);
        }
        let spawned = builder.spawn(move || {
            let ends = ends;
            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
            CURRENT.set(Arc::as_ptr(&ends.0) as usize | BESIDE);
            work.run();
        });
        if let Err(e) = spawned {
            tracing::debug!(error = %e, "pipelines: no thread to make a pipeline beside; made here, a crash of the driver's compiler is not caught");
            return Some(create());
        }
    }
    call.wait();
    made
}

pub(super) fn guarded<T>(create: impl Fn() -> windows::core::Result<T>) -> windows::core::Result<T> {
    if !on() || CURRENT.get() != 0 {
        return create();
    }
    let made = if HERE.get() == Some(true) { None } else { beside(&create) };
    made.unwrap_or_else(|| {
        if HERE.get().is_some() {
            HERE.set(Some(true));
        }
        Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT))
    })
}

pub(super) fn on() -> bool {
    EVENT.load(Ordering::Acquire) != 0
}

pub(super) struct Here {
    current: usize,
    outer: Option<bool>,
}

impl Here {
    pub(super) fn new() -> Self {
        Here { current: CURRENT.replace(0), outer: HERE.replace(Some(false)) }
    }

    pub(super) fn crashed(&self) -> bool {
        HERE.get() == Some(true)
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        CURRENT.set(self.current);
        HERE.set(self.outer);
    }
}

pub(super) fn crashed_here(key: &str, shaders: &dyn std::fmt::Debug) {
    tracing::warn!(
        pipeline = %key,
        shaders = ?shaders,
        "pipelines: the driver's compiler crashed making this pipeline for a thread that waited for it; its draws are left out, and so is it at the next starts"
    );
    if record_crash(key) {
        note(key);
    }
}

pub(super) struct Making;

impl Making {
    pub(super) fn new(p: &Arc<Pending>) -> Self {
        if on() {
            CURRENT.set(Arc::as_ptr(p) as usize);
        }
        Making
    }
}

impl Drop for Making {
    fn drop(&mut self) {
        CURRENT.set(0);
    }
}

fn wanted() -> bool {
    let off = std::env::var_os("LEILA_COMPILER_GUARD").is_some_and(|v| v == "0");
    compiler_guard_wanted(off, crate::host::host().is_some_and(|h| h.is_amd() || h.is_intel()))
}

fn compiler_guard_wanted(off: bool, compiler_card: bool) -> bool {
    !off && compiler_card
}

pub(super) fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if !wanted() {
            return;
        }
        use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
        use windows_sys::Win32::System::Threading::CreateEventW;
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            tracing::warn!("pipelines: no event for the driver's compiler crashes; they are not caught");
            return;
        }
        if let Err(e) = std::thread::Builder::new().name("leila-compiler-guard".into()).spawn(watch) {
            tracing::warn!(error = %e, "pipelines: no thread for the driver's compiler crashes; they are not caught");
            return;
        }
        EVENT.store(event as usize, Ordering::Release);
        unsafe { AddVectoredExceptionHandler(1, Some(on_fault)) };
        tracing::info!("pipelines: a crash of the driver's compiler costs the pipeline it was making, not the game (LEILA_COMPILER_GUARD=0 turns this off)");
    });
}

const COMPILER_MODULES: [&[u8]; 2] = [b"amdxc64.dll\0", b"igc-default64.dll\0"];

fn in_compiler(address: usize) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleExW, GetModuleHandleW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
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
        return false;
    }
    COMPILER_MODULES.iter().any(|name| {
        let mut wide = [0u16; 32];
        for (i, &b) in name.iter().enumerate() {
            wide[i] = b as u16;
        }
        let compiler = unsafe { GetModuleHandleW(wide.as_ptr()) };
        !compiler.is_null() && module == compiler
    })
}

unsafe extern "system" fn on_fault(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    const ACCESS_VIOLATION: i32 = 0xC000_0005_u32 as i32;
    const CONTINUE_SEARCH: i32 = 0;
    let current = CURRENT.get();
    if current == 0 {
        return CONTINUE_SEARCH;
    }
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != ACCESS_VIOLATION || !in_compiler(record.ExceptionAddress as usize) {
        return CONTINUE_SEARCH;
    }
    let Some(slot) = CRASHED
        .iter()
        .find(|s| s.compare_exchange(0, current, Ordering::AcqRel, Ordering::Relaxed).is_ok())
    else {
        return CONTINUE_SEARCH;
    };
    let _ = slot;
    unsafe { windows_sys::Win32::System::Threading::SetEvent(EVENT.load(Ordering::Acquire) as _) };
    loop {
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::MAX) };
    }
}

fn watch() {
    loop {
        let event = loop {
            let e = EVENT.load(Ordering::Acquire);
            if e != 0 {
                break e;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(event as _, u32::MAX) };
        for slot in &CRASHED {
            let p = slot.swap(0, Ordering::AcqRel);
            if p == 0 {
                continue;
            }
            if p & BESIDE != 0 {
                unsafe { &*((p & !BESIDE) as *const Call) }.end();
                continue;
            }
            let pending = unsafe { &*(p as *const Pending) };
            let shaders = pending.shader_hashes();
            tracing::warn!(
                pipeline = %pending.key(),
                shaders = ?shaders,
                "pipelines: the driver's compiler crashed making this pipeline; its draws are left out, and so is it at the next starts"
            );
            if record_crash(pending.key()) {
                note(pending.key());
            }
            super::make::given_up(pending);
        }
    }
}

fn file() -> Option<PathBuf> {
    super::blobs::dir().map(|d| d.join(FILE))
}

fn append_line(path: &std::path::Path, line: &str) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path)?;
    let mut last = [b'\n'];
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }
    let before = if last == [b'\n'] { "" } else { "\n" };
    file.write_all(format!("{before}{line}\n").as_bytes())
}

fn note(key: &str) {
    let Some(path) = file() else { return };
    if let Err(e) = append_line(&path, key) {
        tracing::warn!(error = %e, path = %path.display(), "pipelines: the crash could not be noted for later runs");
    }
}

pub(super) fn left_out(key: &str) -> bool {
    if crashed_now(key) {
        return true;
    }
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        if !wanted() {
            return HashSet::new();
        }
        let keys: HashSet<String> = file()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        if !keys.is_empty() {
            tracing::info!(pipelines = keys.len(), "pipelines: left out, the driver's compiler crashed on them in an earlier run");
        }
        keys
    })
    .contains(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_crash_line_does_not_swallow_the_next_entry() {
        let path = std::env::temp_dir().join(format!("leila-compiler-crashes-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        append_line(&path, "aaaa").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "aaaa\n");
        std::fs::write(&path, "aaaa\nbbbb").unwrap();
        append_line(&path, "cccc").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let keys: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert_eq!(keys, vec!["aaaa", "bbbb", "cccc"]);
        assert_eq!(text.lines().count(), 3);
    }

    #[test]
    fn a_crash_in_this_run_leaves_out_another_pipeline_with_the_same_key() {
        let key = "compiler-guard-test-key";
        let other = "compiler-guard-test-other";
        assert!(!crashed_now(key));
        assert!(record_crash(key));
        assert!(!record_crash(key));
        assert!(crashed_now(key));
        assert!(!crashed_now(other));
    }

    #[test]
    fn a_creation_made_beside_gives_its_result_and_an_ended_call_without_one_none() {
        let caller = std::thread::current().id();
        let seen = std::cell::Cell::new(None);
        let made = beside(&|| {
            seen.set(Some(std::thread::current().id()));
            assert_eq!(CURRENT.get() & BESIDE, BESIDE);
            7
        });
        assert_eq!(made, Some(7));
        assert!(seen.get().is_some_and(|id| id != caller));
        let made: Option<u32> = beside(&|| {
            let call = (CURRENT.get() & !BESIDE) as *const Call;
            unsafe { &*call }.end();
            loop {
                std::thread::park();
            }
        });
        assert_eq!(made, None);
    }

    #[test]
    fn a_crash_is_kept_to_its_own_pipeline() {
        CURRENT.set(8);
        let outer = Here::new();
        assert_eq!(CURRENT.get(), 0);
        {
            let inner = Here::new();
            HERE.set(Some(true));
            assert!(inner.crashed());
        }
        assert!(!outer.crashed());
        drop(outer);
        assert_eq!((CURRENT.get(), HERE.get()), (8, None));
        CURRENT.set(0);
    }

    #[test]
    fn the_driver_compiler_guard_is_on_for_amd_and_intel_unless_switched_off() {
        assert!(compiler_guard_wanted(false, true));
        assert!(!compiler_guard_wanted(true, true));
        assert!(!compiler_guard_wanted(false, false));
        assert_eq!(COMPILER_MODULES[0], &b"amdxc64.dll\0"[..]);
        assert_eq!(COMPILER_MODULES[1], &b"igc-default64.dll\0"[..]);
        assert!(COMPILER_MODULES.iter().all(|m| m.len() <= 32));
    }
}
