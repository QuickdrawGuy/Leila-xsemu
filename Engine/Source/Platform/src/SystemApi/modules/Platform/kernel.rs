#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_void};

use crate::modules::files::host;
use crate::{HleModule, HostPolicy, hle_export, registry, runtime};

pub extern "system" fn GetModuleHandleW(name: *const u16) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&wide(name), false).unwrap_or_else(|| host::get_module_handle_w(name))
}

pub extern "system" fn GetModuleHandleA(name: *const u8) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&narrow(name), false).unwrap_or_else(|| host::get_module_handle_a(name))
}

fn narrow(text: *const u8) -> String {
    unsafe { CStr::from_ptr(text.cast()) }
        .to_string_lossy()
        .into_owned()
}

fn wide(text: *const u16) -> String {
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

pub extern "system" fn GetModuleFileNameW(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_w(module, out, size);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    copy_truncated(&wide, title_buffer(out, size))
}

pub extern "system" fn GetModuleFileNameA(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_a(module, out, size);
    };
    copy_truncated(path.as_bytes(), title_buffer(out, size))
}

fn title_buffer<'a, T>(out: *mut T, size: u32) -> &'a mut [T] {
    if out.is_null() || size == 0 {
        return &mut [];
    }
    unsafe { std::slice::from_raw_parts_mut(out, size as usize) }
}

fn title_path(module: *mut c_void) -> Option<String> {
    let base = if module.is_null() {
        runtime::main_image()?
    } else {
        module as usize
    };
    Some(runtime::image_path(base)?.to_string_lossy().into_owned())
}

fn copy_truncated<T: Copy + Default>(text: &[T], out: &mut [T]) -> u32 {
    let Some(room) = out.len().checked_sub(1) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text[..n]);
    out[n] = T::default();
    if n < text.len() {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return out.len() as u32;
    }
    host::set_last_error(ERROR_SUCCESS);
    n as u32
}

const ERROR_SUCCESS: u32 = 0;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

pub extern "system" fn LoadLibraryExA(
    name: *const u8,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if name.is_null() {
        return host::load_null_library(file, flags);
    }
    load_host(&narrow(name), file, flags)
}

pub extern "system" fn LoadLibraryExW(
    name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if name.is_null() {
        return host::load_null_library(file, flags);
    }
    load_host(&wide(name), file, flags)
}

fn load_host(path: &str, file: *mut c_void, flags: u32) -> *mut c_void {
    if let Some(handle) = find_module(path, runs_code(flags)) {
        return handle;
    }
    if !is_allowed_host_path(path) {
        refuse(path);
        host::set_last_error(ERROR_MOD_NOT_FOUND);
        return std::ptr::null_mut();
    }
    crate::host::load_system_library(dll_name(path).as_ref(), file, flags)
}

fn runs_code(flags: u32) -> bool {
    flags & (0x1 | 0x2 | 0x20 | 0x40) == 0
}

pub extern "system" fn LoadLibraryA(name: *const u8) -> *mut c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

pub extern "system" fn LoadLibraryW(name: *const u16) -> *mut c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

pub extern "system" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void {
    let module = if module.is_null() {
        runtime::main_image().unwrap_or(0) as *mut c_void
    } else {
        module
    };
    let Some(m) = registry().iter().find(|m| handle(m) == module) else {
        return host_override(module, name).unwrap_or_else(|| host::get_proc_address(module, name));
    };
    if (name as usize) < 0x1_0000 {
        tracing::warn!(
            module = m.name,
            ordinal = name as usize,
            "GetProcAddress: by ordinal, not supported"
        );
        host::set_last_error(ERROR_PROC_NOT_FOUND);
        return std::ptr::null_mut();
    }
    let name = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy();
    match m.exports.iter().find(|e| e.name == name) {
        Some(e) => e.address as *mut c_void,
        None => {
            tracing::warn!(module = m.name, %name, "GetProcAddress: not implemented");
            host::set_last_error(ERROR_PROC_NOT_FOUND);
            std::ptr::null_mut()
        }
    }
}

fn host_override(module: *mut c_void, name: *const u8) -> Option<*mut c_void> {
    if module.is_null() || runtime::image_path(module as usize).is_some() {
        return None;
    }
    let symbol = if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize)
    } else {
        narrow(name)
    };
    let mut path = [0u16; 260];
    let len = host::get_module_file_name_w(module, path.as_mut_ptr(), path.len() as u32) as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    let file = path.rsplit('\\').next()?;
    crate::registry::lookup(file, &symbol).map(|address| address as *mut c_void)
}

pub extern "system" fn FreeLibrary(module: *mut c_void) -> i32 {
    if registry().iter().any(|m| handle(m) == module)
        || runtime::image_path(module as usize).is_some()
    {
        return 1;
    }
    host::free_library(module)
}

pub extern "system" fn DisableThreadLibraryCalls(module: *mut c_void) -> i32 {
    host::disable_thread_library_calls(module)
}

pub extern "system" fn OutputDebugStringA(text: *const u8) {
    if !text.is_null() {
        let text = narrow(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

pub extern "system" fn OutputDebugStringW(text: *const u16) {
    if !text.is_null() {
        let text = wide(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

pub extern "C" fn exit(code: i32) -> ! {
    tracing::info!(code, from = %host::callers(), "title: exits");
    super::gameinput::shutdown();
    super::xgamesave::settle();
    leila_gpu::pipeline::save_pipeline_cache();
    host::exit(code)
}

pub extern "C" fn abort() -> ! {
    tracing::error!(from = %host::callers(), "title: aborts");
    super::gameinput::shutdown();
    super::xgamesave::settle();
    host::abort()
}

pub extern "C" fn terminate() -> ! {
    tracing::error!(from = %host::callers(), "title: calls terminate");
    super::gameinput::shutdown();
    super::xgamesave::settle();
    host::abort()
}

pub extern "C" fn _invalid_parameter_noinfo_noreturn() -> ! {
    tracing::error!(from = %host::callers(), "title: passed an invalid parameter");
    super::gameinput::shutdown();
    super::xgamesave::settle();
    host::abort()
}

pub fn report_host_aborts() {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    extern "C" fn on_abort(_: i32) {
        let mut frames = [std::ptr::null_mut(); 40];
        let n = unsafe {
            RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut())
        };
        let stack: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| leila_loader::locate(f as usize))
            .collect();
        let thread = std::thread::current();
        leila_loader::log_crash(&format!(
            "host abort (the process exits with code 3) on thread {:?} ({}): {}\n{}",
            thread.id(),
            thread.name().unwrap_or("unnamed"),
            stack.join(" < "),
            leila_gpu::pipeline::running_note()
        ));
    }
    const SIGABRT: i32 = 22;
    unsafe { signal(SIGABRT, on_abort) };
}

static TITLE_FILTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub extern "system" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    host::set_unhandled_exception_filter(report_unhandled);
    TITLE_FILTER.swap(filter, std::sync::atomic::Ordering::AcqRel)
}

extern "system" fn report_unhandled(info: *const c_void) -> i32 {
    host::report_unhandled(info);
    match TITLE_FILTER.load(std::sync::atomic::Ordering::Acquire) {
        0 => 0,
        filter => {
            type Filter = extern "system" fn(*const c_void) -> i32;
            let filter: Filter = unsafe { std::mem::transmute(filter) };
            filter(info)
        }
    }
}

pub extern "system" fn TerminateProcess(process: *mut c_void, code: u32) -> i32 {
    if process as isize == -1 {
        tracing::info!(code, from = %host::callers(), "title: terminates the process");
        super::gameinput::shutdown();
        super::xgamesave::settle();
        leila_gpu::pipeline::save_pipeline_cache();
    }
    host::terminate_process(process, code)
}

fn handle(m: &HleModule) -> *mut c_void {
    m as *const HleModule as *mut c_void
}

fn host_policy() -> &'static HostPolicy {
    static POLICY: std::sync::LazyLock<HostPolicy> = std::sync::LazyLock::new(HostPolicy::default);
    &POLICY
}

fn dll_name(path: &str) -> std::borrow::Cow<'_, str> {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    if file.contains('.') {
        std::borrow::Cow::Borrowed(file)
    } else {
        std::borrow::Cow::Owned(format!("{file}.dll"))
    }
}

fn is_allowed_host_path(path: &str) -> bool {
    if crate::host::is_bare_dll_name(path) {
        return true;
    }
    let normalized = path.replace('/', "\\");
    let Some((dir, file)) = normalized.rsplit_once('\\') else {
        return false;
    };
    if !crate::host::is_bare_dll_name(file) {
        return false;
    }
    let system_root = std::env::var("SystemRoot")
        .or_else(|_| std::env::var("WINDIR"))
        .unwrap_or_else(|_| r"C:\Windows".to_owned());
    let sys32 = format!("{}\\system32", system_root.trim_end_matches(['\\', '/']));
    dir.eq_ignore_ascii_case(&sys32)
}

fn find_module(path: &str, load: bool) -> Option<*mut c_void> {
    let file = dll_name(path);
    let file = file.as_ref();
    if load {
        match runtime::load_title_dll(file) {
            Ok(Some(base)) => return Some(base as *mut c_void),
            Ok(None) => {}
            Err(error) => {
                tracing::error!(dll = file, %error, "title DLL: mapping failed");
                host::set_last_error(ERROR_MOD_NOT_FOUND);
                return Some(std::ptr::null_mut());
            }
        }
    }
    if let Some(base) = runtime::image_named(file) {
        return Some(base as *mut c_void);
    }
    let host_dll = host_policy().allows(file);
    if !host_dll && let Some(m) = registry().iter().find(|m| m.serves(file)) {
        if load {
            tracing::debug!(dll = file, "pseudo module: loaded");
        }
        return Some(handle(m));
    }
    if host_dll {
        return None;
    }
    refuse(file);
    host::set_last_error(ERROR_MOD_NOT_FOUND);
    Some(std::ptr::null_mut())
}

fn refuse(file: &str) {
    static REFUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let file = file.to_ascii_lowercase();
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if !refused.contains(&file) {
        tracing::warn!(dll = file, "host DLL: outside the host policy, refused");
        refused.push(file);
    }
}

struct TitleArgs {
    argc: usize,
    argv: usize,
}

static TITLE_ARGS: std::sync::OnceLock<TitleArgs> = std::sync::OnceLock::new();

pub fn set_title_args(exe: &std::path::Path, args: &[String]) {
    let strings: Vec<*mut std::ffi::c_char> = std::iter::once(exe.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .filter_map(|arg| std::ffi::CString::new(arg).ok())
        .map(std::ffi::CString::into_raw)
        .collect();
    let argc = Box::leak(Box::new(strings.len() as i32));
    let vector: &'static mut [*mut std::ffi::c_char] = Box::leak(
        strings
            .into_iter()
            .chain(std::iter::once(std::ptr::null_mut()))
            .collect(),
    );
    let argv = Box::leak(Box::new(vector.as_mut_ptr()));
    let _ = TITLE_ARGS.set(TitleArgs {
        argc: std::ptr::from_mut(argc) as usize,
        argv: std::ptr::from_mut(argv) as usize,
    });
}

pub extern "C" fn __p___argc() -> *mut i32 {
    match TITLE_ARGS.get() {
        Some(args) => args.argc as *mut i32,
        None => host!("ucrtbase.dll", "__p___argc": extern "C" fn() -> *mut i32)(),
    }
}

pub extern "C" fn __p___argv() -> *mut *mut *mut std::ffi::c_char {
    match TITLE_ARGS.get() {
        Some(args) => args.argv as *mut *mut *mut std::ffi::c_char,
        None => {
            host!("ucrtbase.dll", "__p___argv": extern "C" fn() -> *mut *mut *mut std::ffi::c_char)()
        }
    }
}

pub extern "C" fn _register_thread_local_exe_atexit_callback(_callback: usize) {}

const ERROR_MOD_NOT_FOUND: u32 = 126;
const ERROR_PROC_NOT_FOUND: u32 = 127;
const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;

fn parse_title_priority_max(raw: Option<&str>) -> Option<i32> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") {
        return None;
    }
    match s.parse::<i32>() {
        Ok(value) => Some(value.clamp(-1, 2)),
        Err(_) => {
            tracing::warn!(value = s, "LEILA_TITLE_PRIORITY_MAX is not a number; title priorities are left alone");
            None
        }
    }
}

fn title_priority_max() -> Option<i32> {
    static MAX: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let max = parse_title_priority_max(std::env::var("LEILA_TITLE_PRIORITY_MAX").ok().as_deref());
        if let Some(max) = max {
            tracing::info!(max, "SetThreadPriority: title priorities are clamped (LEILA_TITLE_PRIORITY_MAX)");
        }
        max
    })
}

fn clamped_title_priority(asked: i32, max: Option<i32>) -> i32 {
    if asked == THREAD_PRIORITY_TIME_CRITICAL {
        return asked;
    }
    match max {
        Some(cap) if asked > cap => cap,
        _ => asked,
    }
}

fn lifts_idle() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_TITLE_IDLE_LIFT").is_ok_and(|v| matches!(v.trim(), "1" | "on"));
        if on {
            tracing::info!("the title's idle threads run below normal (LEILA_TITLE_IDLE_LIFT=1)");
        }
        on
    })
}

fn lifted_title_priority(asked: i32, lift: bool) -> i32 {
    const IDLE: i32 = -15;
    const LOWEST: i32 = -2;
    if lift && (IDLE..=LOWEST).contains(&asked) { LOWEST + 1 } else { asked }
}

pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    let max = title_priority_max();
    let given = clamped_title_priority(lifted_title_priority(priority, lifts_idle()), max);
    if given != priority {
        static SEEN: std::sync::Mutex<Vec<(i32, i32)>> = std::sync::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&(priority, given)) {
            seen.push((priority, given));
            tracing::info!(
                asked = priority,
                given,
                max = ?max,
                "SetThreadPriority: {priority} -> {given} (LEILA_TITLE_PRIORITY_MAX, LEILA_TITLE_IDLE_LIFT)"
            );
        }
    }
    host::set_thread_priority(thread, given)
}

pub extern "system" fn GetUserDefaultLocaleName(out: *mut u16, size: i32) -> i32 {
    let chosen = crate::settings::start_text("game_language").filter(|tag| tag != "auto");
    let length = match &chosen {
        Some(tag) => locale_name_into(tag, title_buffer(out, size.max(0) as u32)),
        None => host::get_user_default_locale_name(out, size),
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            length,
            "language: the title asked Windows for the user's language: {}",
            chosen.as_deref().unwrap_or("Windows' own answer")
        );
    });
    length
}

fn locale_name_into(tag: &str, out: &mut [u16]) -> i32 {
    let name: Vec<u16> = tag.encode_utf16().chain([0]).collect();
    let Some(room) = out.get_mut(..name.len()) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    room.copy_from_slice(&name);
    name.len() as i32
}

pub(crate) fn module() -> HleModule {
    let mut exports = vec![
        hle_export!(GetModuleHandleW),
        hle_export!(GetModuleHandleA),
        hle_export!(GetModuleFileNameW),
        hle_export!(GetModuleFileNameA),
        hle_export!(LoadLibraryExA),
        hle_export!(LoadLibraryExW),
        hle_export!(LoadLibraryA),
        hle_export!(LoadLibraryW),
        hle_export!(GetProcAddress),
        hle_export!(FreeLibrary),
        hle_export!(DisableThreadLibraryCalls),
        hle_export!(OutputDebugStringA),
        hle_export!(OutputDebugStringW),
        hle_export!(exit),
        hle_export!(abort),
        hle_export!(terminate),
        hle_export!(_invalid_parameter_noinfo_noreturn),
        hle_export!(TerminateProcess),
        hle_export!(SetUnhandledExceptionFilter),
        hle_export!(__p___argc),
        hle_export!(__p___argv),
        hle_export!(_register_thread_local_exe_atexit_callback),
        hle_export!(GetUserDefaultLocaleName),
    ];
    if title_priority_max().is_some() || lifts_idle() {
        exports.push(hle_export!(SetThreadPriority));
    }
    HleModule {
        name: "kernel",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-libraryloader-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-debug-*",
            "api-ms-win-core-errorhandling-*",
            "api-ms-win-core-localization-*",
            "api-ms-win-crt-runtime-*",
        ],
        exports,
    }
}

#[cfg(test)]
mod locale_name_tests {
    use super::*;

    #[test]
    fn a_chosen_language_is_given_as_windows_gives_it() {
        let mut out = [0xFFFFu16; 85];
        assert_eq!(locale_name_into("pt-BR", &mut out), 6);
        assert_eq!(String::from_utf16_lossy(&out[..5]), "pt-BR");
        assert_eq!((out[5], out[6]), (0, 0xFFFF));
        let mut exact = [0u16; 6];
        assert_eq!(locale_name_into("pt-BR", &mut exact), 6);
        let mut short = [0xFFFFu16; 5];
        assert_eq!(locale_name_into("pt-BR", &mut short), 0);
        assert_eq!(short, [0xFFFF; 5]);
        assert_eq!(locale_name_into("pt-BR", &mut []), 0);
    }

    #[test]
    fn the_title_reaches_it_by_both_of_its_library_names() {
        for dll in ["kernel32.dll", "api-ms-win-core-localization-l1-2-1.dll"] {
            assert_eq!(registry::lookup(dll, "GetUserDefaultLocaleName"), Some(GetUserDefaultLocaleName as *const () as usize), "{dll}");
        }
    }

    #[test]
    fn without_a_choice_the_system_answers() {
        let mut out = [0u16; 85];
        let n = GetUserDefaultLocaleName(out.as_mut_ptr(), 85);
        let mut own = [0u16; 85];
        assert_eq!(n, host::get_user_default_locale_name(own.as_mut_ptr(), 85));
        assert_eq!(out, own);
    }
}

#[cfg(test)]
mod title_priority_tests {
    use super::*;

    #[test]
    fn title_priority_switch_is_off_by_default_and_bounded() {
        assert_eq!(parse_title_priority_max(None), None);
        for value in ["", "  ", "off", "NONE", "abc"] {
            assert_eq!(parse_title_priority_max(Some(value)), None, "{value:?}");
        }
        assert_eq!(parse_title_priority_max(Some("-1")), Some(-1));
        assert_eq!(parse_title_priority_max(Some(" 1 ")), Some(1));
        assert_eq!(parse_title_priority_max(Some("2")), Some(2));
        assert_eq!(parse_title_priority_max(Some("9")), Some(2));
        assert_eq!(parse_title_priority_max(Some("-9")), Some(-1));
    }

    #[test]
    fn clamping_keeps_time_critical_and_never_raises() {
        assert_eq!(clamped_title_priority(2, None), 2);
        assert_eq!(clamped_title_priority(2, Some(1)), 1);
        assert_eq!(clamped_title_priority(1, Some(1)), 1);
        assert_eq!(clamped_title_priority(-1, Some(1)), -1);
        assert_eq!(clamped_title_priority(2, Some(-1)), -1);
        assert_eq!(clamped_title_priority(15, Some(1)), 15);
        assert_eq!(clamped_title_priority(15, Some(-1)), 15);
    }

    #[test]
    fn only_idle_ones_are_lifted() {
        assert_eq!([-15, -2, -1, 0, 2, 15, 0x1_0000, 0x2_0000].map(|p| lifted_title_priority(p, true)), [-1, -1, -1, 0, 2, 15, 0x1_0000, 0x2_0000]);
        assert_eq!([-15, -2, 0].map(|p| lifted_title_priority(p, false)), [-15, -2, 0]);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn callers() -> String {
    host::callers()
}

mod host {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{FreeLibrary, SetLastError};
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        DisableThreadLibraryCalls, GetModuleFileNameA, GetModuleFileNameW, GetModuleHandleA,
        GetModuleHandleW, GetProcAddress, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Threading::{SetThreadPriority, TerminateProcess};

    unsafe extern "C" {
        #[link_name = "exit"]
        fn crt_exit(code: i32) -> !;
        #[link_name = "abort"]
        fn crt_abort() -> !;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, size: i32) -> i32;
    }

    pub(super) fn get_user_default_locale_name(name: *mut u16, size: i32) -> i32 {
        unsafe { GetUserDefaultLocaleName(name, size) }
    }

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        unsafe { GetModuleHandleW(name) }
    }

    pub(super) fn get_module_handle_a(name: *const u8) -> *mut c_void {
        unsafe { GetModuleHandleA(name) }
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        unsafe { GetModuleFileNameW(module, out, size) }
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        unsafe { GetModuleFileNameA(module, out, size) }
    }

    pub(super) fn set_last_error(code: u32) {
        unsafe { SetLastError(code) }
    }

    pub(super) fn load_null_library(file: *mut c_void, flags: u32) -> *mut c_void {
        unsafe { LoadLibraryExW(std::ptr::null(), file, flags) }
    }

    pub(super) fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void {
        unsafe { GetProcAddress(module, name) }.map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }

    pub(super) fn free_library(module: *mut c_void) -> i32 {
        unsafe { FreeLibrary(module) }
    }

    pub(super) fn disable_thread_library_calls(module: *mut c_void) -> i32 {
        match leila_loader::disable_thread_calls(module as usize) {
            Some(done) => i32::from(done),
            None => unsafe { DisableThreadLibraryCalls(module) },
        }
    }

    pub(super) fn exit(code: i32) -> ! {
        unsafe { crt_exit(code) }
    }

    pub(super) fn abort() -> ! {
        unsafe { crt_abort() }
    }

    pub(super) fn terminate_process(process: *mut c_void, code: u32) -> i32 {
        unsafe { TerminateProcess(process, code) }
    }

    pub(super) fn set_thread_priority(thread: *mut c_void, priority: i32) -> i32 {
        unsafe { SetThreadPriority(thread, priority) }
    }

    pub(super) fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(
                std::mem::transmute::<
                    extern "system" fn(*const c_void) -> i32,
                    windows_sys::Win32::System::Diagnostics::Debug::LPTOP_LEVEL_EXCEPTION_FILTER,
                >(filter),
            )
        };
    }

    pub(super) fn report_unhandled(info: *const c_void) {
        unsafe { leila_loader::report_unhandled(info.cast()) };
    }

    pub(super) fn note_title_output(line: &str) {
        leila_loader::note_title_output(line);
    }

    pub(super) fn callers() -> String {
        let mut frames = [std::ptr::null_mut(); 12];
        let n = unsafe {
            RtlCaptureStackBackTrace(
                2,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let names: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| leila_loader::locate(f as usize))
            .collect();
        names.join(" < ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::GetLastError;

    #[test]
    fn title_buffer_handles_null_and_zero_size_unaligned_without_ub() {
        let slice = title_buffer::<u16>(std::ptr::null_mut(), 0);
        assert!(slice.is_empty());
        let slice = title_buffer::<u8>(std::ptr::null_mut(), 16);
        assert!(slice.is_empty());
        let unaligned = 1usize as *mut u16;
        let slice = title_buffer::<u16>(unaligned, 0);
        assert!(slice.is_empty());
    }

    #[test]
    fn copy_truncated_sets_and_clears_last_error() {
        let mut small = [0u8; 4];
        let n = copy_truncated(b"abcdef", &mut small);
        assert_eq!(n, 4);
        assert_eq!(&small, b"abc\0");
        assert_eq!(unsafe { GetLastError() }, ERROR_INSUFFICIENT_BUFFER);

        let mut big = [0u8; 16];
        let n = copy_truncated(b"abc", &mut big);
        assert_eq!(n, 3);
        assert_eq!(&big[..4], b"abc\0");
        assert_eq!(unsafe { GetLastError() }, ERROR_SUCCESS);
    }

    #[test]
    fn host_path_policy_blocks_dll_planting_outside_system32() {
        let root = std::env::var("SystemRoot")
            .or_else(|_| std::env::var("WINDIR"))
            .unwrap_or_else(|_| r"C:\Windows".to_owned());
        let sys32 = format!("{}\\System32", root.trim_end_matches(['\\', '/']));
        assert!(is_allowed_host_path("kernel32.dll"));
        assert!(is_allowed_host_path("user32"));
        assert!(is_allowed_host_path(&format!("{sys32}\\kernel32.dll")));
        assert!(is_allowed_host_path(&format!("{}\\ntdll.dll", sys32.replace('\\', "/"))));
        assert!(!is_allowed_host_path(r".\kernel32.dll"));
        assert!(!is_allowed_host_path(r"..\kernel32.dll"));
        assert!(!is_allowed_host_path(r"C:\Temp\kernel32.dll"));
        assert!(!is_allowed_host_path(&format!("{sys32}\\sub\\kernel32.dll")));
        assert!(!is_allowed_host_path(r"\\evil\share\kernel32.dll"));
        assert!(!is_allowed_host_path(""));
    }

    #[test]
    fn module_names_get_a_dll_extension_and_the_host_policy_is_built_once() {
        assert_eq!(dll_name("kernel32").as_ref(), "kernel32.dll");
        assert_eq!(dll_name(r"C:\Windows\System32\KERNEL32.DLL").as_ref(), "KERNEL32.DLL");
        assert_eq!(dll_name("C:/x/user32").as_ref(), "user32.dll");
        assert_eq!(
            dll_name("api-ms-win-core-file-l1-1-0.dll").as_ref(),
            "api-ms-win-core-file-l1-1-0.dll"
        );
        assert!(host_policy().allows("kernel32.dll"));
        assert!(host_policy().allows("KERNELBASE.DLL"));
        assert!(std::ptr::eq(host_policy(), host_policy()));
        assert!(!host_policy().allows("xgameruntime.dll"));
    }
}
