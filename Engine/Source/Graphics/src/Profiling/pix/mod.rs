mod events;
mod format;
mod wire;

use std::cell::RefCell;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Once, OnceLock};

use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

#[cfg(test)]
pub(crate) use events::MAX_QUEUE_EVENT_DEPTH;
pub(crate) use events::{BeginOutcome, QueueEventStack};
#[cfg(test)]
pub(crate) use wire::MarkerColor;
pub(crate) use wire::{
    DecodedMarker, EventKind, METADATA_UNICODE, decode_gpu_marker, decode_marker, wire_bytes,
};

pub(crate) const MAX_LIST_EVENT_DEPTH: usize = 1024;

static CAPTURING: AtomicBool = AtomicBool::new(false);

static ATTACHED: AtomicBool = AtomicBool::new(false);

const FLAG_FORWARD: u8 = 1 << 0;
const FLAG_LOG: u8 = 1 << 1;
const FLAG_DISABLED: u8 = 1 << 2;
const FLAG_UNINIT: u8 = 1 << 7;
static FLAGS: AtomicU8 = AtomicU8::new(FLAG_UNINIT);
static ENV_MODE: OnceLock<EnvMode> = OnceLock::new();
static LOGGED_STATE: Once = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvMode {
    Default,
    Disabled,
    Forward,
    LogOnly,
    ForwardAndLog,
}

const PIX_MARKER_WORDS: &[&str] = &[
    "0", "off", "false", "no", "1", "on", "true", "yes", "log", "all",
];

fn parse_env(value: Option<&OsStr>) -> EnvMode {
    match leila_core::switch::word_in("LEILA_PIX_MARKERS", value, PIX_MARKER_WORDS) {
        Some("0" | "off" | "false" | "no") => EnvMode::Disabled,
        Some("1" | "on" | "true" | "yes") => EnvMode::Forward,
        Some("log") => EnvMode::LogOnly,
        Some("all") => EnvMode::ForwardAndLog,
        _ => EnvMode::Default,
    }
}

fn env_mode() -> EnvMode {
    *ENV_MODE.get_or_init(|| {
        let mode = parse_env(std::env::var_os("LEILA_PIX_MARKERS").as_deref());
        LOGGED_STATE.call_once(|| match mode {
            EnvMode::Default => {}
            EnvMode::Disabled => {
                tracing::info!("pix markers: disabled (LEILA_PIX_MARKERS=0)");
            }
            EnvMode::Forward => {
                tracing::info!("pix markers: forwarding enabled (LEILA_PIX_MARKERS=1)");
            }
            EnvMode::LogOnly => {
                tracing::info!("pix markers: tracing log enabled (LEILA_PIX_MARKERS=log)");
            }
            EnvMode::ForwardAndLog => {
                tracing::info!(
                    "pix markers: forwarding and tracing log enabled (LEILA_PIX_MARKERS=all)"
                );
            }
        });
        mode
    })
}

fn compute_flags(mode: EnvMode, attached: bool) -> u8 {
    match mode {
        EnvMode::Disabled => FLAG_DISABLED,
        EnvMode::Default => {
            if attached {
                FLAG_FORWARD
            } else {
                0
            }
        }
        EnvMode::Forward => FLAG_FORWARD,
        EnvMode::LogOnly => FLAG_LOG,
        EnvMode::ForwardAndLog => FLAG_FORWARD | FLAG_LOG,
    }
}

fn refresh_flags() -> u8 {
    let attached = CAPTURING.load(Ordering::Relaxed) || ATTACHED.load(Ordering::Relaxed);
    let flags = compute_flags(env_mode(), attached);
    FLAGS.store(flags, Ordering::Relaxed);
    flags
}

#[inline]
fn flags() -> u8 {
    let f = FLAGS.load(Ordering::Relaxed);
    if f & FLAG_UNINIT != 0 {
        refresh_flags()
    } else {
        f
    }
}

pub(crate) fn capturing() -> bool {
    CAPTURING.load(Ordering::Relaxed)
}

pub(crate) fn attached() -> bool {
    CAPTURING.load(Ordering::Relaxed) || ATTACHED.load(Ordering::Relaxed)
}

fn markers_need_lists(attached: bool, forward: bool) -> bool {
    attached || forward
}

#[inline]
pub(crate) fn markers_need_lists_now() -> bool {
    markers_need_lists(attached(), forward_enabled())
}

pub(crate) fn mark_attached() {
    ATTACHED.store(true, Ordering::Relaxed);
    refresh_flags();
}

#[inline]
pub(crate) fn enabled() -> bool {
    let f = flags();
    if f & FLAG_DISABLED != 0 {
        return false;
    }
    (f & (FLAG_FORWARD | FLAG_LOG)) != 0
        || (cfg!(feature = "diagnostics") && tracing::enabled!(tracing::Level::TRACE))
}

#[inline]
pub(crate) fn forward_enabled() -> bool {
    let f = flags();
    (f & FLAG_DISABLED) == 0 && (f & FLAG_FORWARD) != 0
}

#[inline]
pub(crate) fn log_marker(source: &str, marker: &DecodedMarker) {
    let f = flags();
    if f & FLAG_LOG != 0 {
        match marker.kind {
            EventKind::BeginEvent => {
                tracing::info!(target: "leila_gpu::pix", source, name = %marker.name, "pix: begin event");
            }
            EventKind::SetMarker => {
                tracing::info!(target: "leila_gpu::pix", source, name = %marker.name, "pix: set marker");
            }
            EventKind::EndEvent => {
                tracing::info!(target: "leila_gpu::pix", source, "pix: end event");
            }
        }
    } else if cfg!(feature = "diagnostics") {
        match marker.kind {
            EventKind::BeginEvent => {
                tracing::trace!(target: "leila_gpu::pix", source, name = %marker.name, "pix: begin event");
            }
            EventKind::SetMarker => {
                tracing::trace!(target: "leila_gpu::pix", source, name = %marker.name, "pix: set marker");
            }
            EventKind::EndEvent => {
                tracing::trace!(target: "leila_gpu::pix", source, "pix: end event");
            }
        }
    }
}

#[inline]
pub(crate) fn log_timing_marker(source: &str, opcode: u8) {
    let f = flags();
    if f & FLAG_LOG != 0 {
        tracing::info!(target: "leila_gpu::pix", source, opcode, "pix: timing marker");
    } else if cfg!(feature = "diagnostics") {
        tracing::trace!(target: "leila_gpu::pix", source, opcode, "pix: timing marker");
    }
}

const INLINE_UTF16_INPUT_BYTES: usize = 128;

thread_local! {
    static UTF16_SCRATCH: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn with_utf16_nul<R>(text: &str, f: impl FnOnce(&[u16]) -> R) -> R {
    if text.len() <= INLINE_UTF16_INPUT_BYTES {
        let mut inline = [0u16; INLINE_UTF16_INPUT_BYTES + 1];
        let mut len = 0;
        for unit in text
            .encode_utf16()
            .filter(|&unit| unit != 0)
            .take(wire::MAX_OUTPUT_CHARS)
        {
            inline[len] = unit;
            len += 1;
        }
        inline[len] = 0;
        return f(&inline[..=len]);
    }

    UTF16_SCRATCH.with(|cell| {
        let mut buf = cell.borrow_mut();
        buf.clear();
        buf.extend(
            text.encode_utf16()
                .filter(|&unit| unit != 0)
                .take(wire::MAX_OUTPUT_CHARS),
        );
        buf.push(0);
        f(&buf)
    })
}

pub(crate) unsafe fn decode_marker_ptr(
    default_kind: EventKind,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) -> Option<DecodedMarker> {
    if !enabled() {
        return None;
    }
    let bytes = unsafe { wire_bytes(data, size) };
    decode_marker(default_kind, metadata, bytes)
}

pub(crate) unsafe fn decode_gpu_marker_ptr(
    opcode: u8,
    data: *const std::ffi::c_void,
    size: u32,
) -> Option<DecodedMarker> {
    if !enabled() {
        return None;
    }
    let bytes = unsafe { wire_bytes(data, size) };
    decode_gpu_marker(opcode, bytes)
}

fn installed() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("ProgramFiles")?).join("Microsoft PIX");
    std::fs::read_dir(root)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("WinPixGpuCapturer.dll").is_file())
        .max()
}

pub(crate) fn load() {
    if !leila_core::switch::on("LEILA_PIX") {
        return;
    }
    let Some(folder) = installed() else {
        tracing::warn!(
            "PIX (LEILA_PIX): no WinPixGpuCapturer.dll under %ProgramFiles%\\Microsoft PIX; not loaded"
        );
        return;
    };
    for name in ["WinPixGpuCapturer.dll", "WinPixTimingCapturer.dll"] {
        let path = folder.join(name);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            let error = std::io::Error::last_os_error();
            tracing::warn!(path = %path.display(), %error, "PIX (LEILA_PIX): a capture library did not load");
        } else {
            if name == "WinPixGpuCapturer.dll" {
                CAPTURING.store(true, Ordering::Relaxed);
            }
            mark_attached();
            tracing::debug!(path = %path.display(), "PIX (LEILA_PIX): capture library loaded; PIX can attach to the process");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_switch_parsing_uses_leila_core_switch_words_and_ignores_unknown() {
        assert_eq!(parse_env(None), EnvMode::Default);
        for empty in ["", " ", "\t\r\n"] {
            assert_eq!(parse_env(Some(OsStr::new(empty))), EnvMode::Default);
        }
        for off in ["0", " 0 ", "0\r", "off", "OFF", "false", "No"] {
            assert_eq!(parse_env(Some(OsStr::new(off))), EnvMode::Disabled);
        }
        for on in ["1", " 1 ", "on", "ON", "true", "YES"] {
            assert_eq!(parse_env(Some(OsStr::new(on))), EnvMode::Forward);
        }
        for log in ["log", " LOG ", "Log\r"] {
            assert_eq!(parse_env(Some(OsStr::new(log))), EnvMode::LogOnly);
        }
        for all in ["all", " ALL ", "All\r"] {
            assert_eq!(parse_env(Some(OsStr::new(all))), EnvMode::ForwardAndLog);
        }
        for unknown in ["garbage", "2", "1,log", "both", "trace"] {
            assert_eq!(parse_env(Some(OsStr::new(unknown))), EnvMode::Default);
        }
    }

    #[test]
    fn short_utf16_markers_use_stack_and_long_markers_reuse_scratch() {
        std::thread::spawn(|| {
            let short = "a\0b\u{1f6f0}";
            let expected: Vec<u16> = short
                .encode_utf16()
                .filter(|&unit| unit != 0)
                .take(wire::MAX_OUTPUT_CHARS)
                .chain([0])
                .collect();
            with_utf16_nul(short, |wide| assert_eq!(wide, expected));
            let boundary = "x".repeat(INLINE_UTF16_INPUT_BYTES);
            with_utf16_nul(&boundary, |wide| {
                assert_eq!(wide.len(), INLINE_UTF16_INPUT_BYTES + 1)
            });
            assert_eq!(UTF16_SCRATCH.with(|cell| cell.borrow().capacity()), 0);

            let long = "x".repeat(wire::MAX_OUTPUT_CHARS + 32);
            let expected: Vec<u16> = long
                .encode_utf16()
                .take(wire::MAX_OUTPUT_CHARS)
                .chain([0])
                .collect();
            with_utf16_nul(&long, |wide| assert_eq!(wide, expected));
            let capacity = UTF16_SCRATCH.with(|cell| cell.borrow().capacity());
            assert!(capacity >= expected.len());
            with_utf16_nul(&long, |_| {});
            assert_eq!(
                UTF16_SCRATCH.with(|cell| cell.borrow().capacity()),
                capacity
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn marker_only_lists_are_kept_when_pix_attaches_or_markers_forward() {
        assert!(markers_need_lists(true, false));
        assert!(markers_need_lists(false, true));
        assert!(markers_need_lists(true, true));
        assert!(!markers_need_lists(false, false));
        let log_only = compute_flags(EnvMode::LogOnly, true);
        assert_eq!(log_only & FLAG_FORWARD, 0);
        assert!(!markers_need_lists(false, log_only & FLAG_FORWARD != 0));
        let forwarding = compute_flags(EnvMode::Default, true);
        assert_ne!(forwarding & FLAG_FORWARD, 0);
        assert!(markers_need_lists(false, forwarding & FLAG_FORWARD != 0));
    }

    #[test]
    fn compute_flags_respects_log_only_even_when_pix_attached() {
        assert_eq!(compute_flags(EnvMode::LogOnly, true), FLAG_LOG);
        assert_eq!(compute_flags(EnvMode::LogOnly, false), FLAG_LOG);
        assert_eq!(compute_flags(EnvMode::Default, true), FLAG_FORWARD);
        assert_eq!(compute_flags(EnvMode::Default, false), 0);
        assert_eq!(compute_flags(EnvMode::Disabled, true), FLAG_DISABLED);
        assert_eq!(compute_flags(EnvMode::Forward, false), FLAG_FORWARD);
        assert_eq!(
            compute_flags(EnvMode::ForwardAndLog, false),
            FLAG_FORWARD | FLAG_LOG
        );
    }
}
