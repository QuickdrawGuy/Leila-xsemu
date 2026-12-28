use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const FILE: &str = "compare.txt";

static PLACE: OnceLock<PathBuf> = OnceLock::new();
static LINE: Mutex<Option<String>> = Mutex::new(None);

pub(super) fn install(settings: &Path) {
    let place = super::menu_path(settings).with_file_name(FILE);
    *LINE.lock().unwrap_or_else(|e| e.into_inner()) = std::fs::read_to_string(&place).ok().and_then(|text| first_line(&text));
    let _ = PLACE.set(place);
    let _ = leila_gpu::compare::ON_DONE.set(keep);
}

fn first_line(text: &str) -> Option<String> {
    let line = text.lines().next()?.trim();
    (line.starts_with("Leila compare") && line.len() < 400).then(|| line.to_owned())
}

fn keep(line: &str) {
    *LINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.to_owned());
    if let Some(place) = PLACE.get()
        && let Err(e) = std::fs::write(place, format!("{line}\r\n"))
    {
        tracing::warn!(error = %e, "the comparison's line is in the log only");
    }
}

pub(super) fn last() -> Option<String> {
    LINE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) fn copy() -> &'static str {
    match last() {
        None => "look.compare.copy.none",
        Some(line) if to_clipboard(&line) => "look.compare.copy.done",
        Some(_) => "look.compare.copy.failed",
    }
}

#[cfg(windows)]
fn to_clipboard(text: &str) -> bool {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(window: *mut c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
        fn CloseClipboard() -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(memory: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(memory: *mut c_void) -> i32;
        fn GlobalFree(memory: *mut c_void) -> *mut c_void;
    }
    const MOVEABLE: u32 = 2;
    const UNICODE_TEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        let memory = GlobalAlloc(MOVEABLE, size_of_val(wide.as_slice()));
        if memory.is_null() {
            return false;
        }
        let at = GlobalLock(memory).cast::<u16>();
        if !at.is_null() {
            at.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
            GlobalUnlock(memory);
        }
        let open = !at.is_null() && OpenClipboard(std::ptr::null_mut()) != 0;
        let took = open && EmptyClipboard() != 0 && !SetClipboardData(UNICODE_TEXT, memory).is_null();
        if open {
            CloseClipboard();
        }
        if !took {
            GlobalFree(memory);
        }
        took
    }
}

#[cfg(not(windows))]
fn to_clipboard(_: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::first_line;

    #[test]
    fn only_a_line_of_ours_is_read() {
        assert_eq!(first_line("Leila compare | uploads | x\r\nmore"), Some("Leila compare | uploads | x".to_owned()));
        assert_eq!(first_line("something else"), None);
        assert_eq!(first_line(""), None);
        assert_eq!(first_line(&format!("Leila compare {}", "x".repeat(500))), None);
    }
}
