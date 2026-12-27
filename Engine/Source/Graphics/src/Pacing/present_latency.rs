use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, IDXGISwapChain2, IDXGISwapChain3,
};
use windows::core::Interface;

fn parse_latency(value: Option<&str>) -> Option<u32> {
    let text = value?.trim();
    if text.is_empty()
        || matches!(text.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    {
        return None;
    }
    match text.parse::<u32>() {
        Ok(frames) if (1..=3).contains(&frames) => Some(frames),
        _ => {
            tracing::warn!(
                value = text,
                "LEILA_MAX_FRAME_LATENCY: expected 1 to 3 frames (0 or off for the swap chain as before); ignored"
            );
            None
        }
    }
}

fn max_latency() -> u32 {
    static ASKED: OnceLock<u32> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let frames = parse_latency(std::env::var("LEILA_MAX_FRAME_LATENCY").ok().as_deref()).unwrap_or(0);
        if frames != 0 {
            tracing::info!(
                frames,
                "swap chain: waitable frame latency asked (LEILA_MAX_FRAME_LATENCY); the update thread waits for the swap chain before a game tick"
            );
        }
        frames
    })
}

static WAITABLE: AtomicBool = AtomicBool::new(false);
static WAIT: AtomicIsize = AtomicIsize::new(0);

pub(crate) fn decide() {
    let asked = max_latency() > 0;
    let proxied = crate::slfg::ready() || crate::xefg::holds();
    WAITABLE.store(asked && !proxied, Relaxed);
    if asked && proxied {
        tracing::info!(
            "swap chain: LEILA_MAX_FRAME_LATENCY not used with a frame generator's own swap chain; the swap chain as before"
        );
    }
}

pub(crate) fn enabled() -> bool {
    WAITABLE.load(Relaxed)
}

pub(crate) fn with_waitable(base: DXGI_SWAP_CHAIN_FLAG, waitable: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if waitable {
        DXGI_SWAP_CHAIN_FLAG(base.0 | DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0)
    } else {
        base
    }
}

pub(crate) fn swap_chain_made(swap_chain: &IDXGISwapChain3) {
    if !WAITABLE.load(Relaxed) {
        return;
    }
    let Ok(two) = swap_chain.cast::<IDXGISwapChain2>() else {
        tracing::warn!("swap chain: no IDXGISwapChain2 for the waitable frame latency; not waited for");
        return;
    };
    let frames = max_latency().min(crate::host::swap_chain_buffers()).max(1);
    let made = unsafe {
        if let Err(e) = two.SetMaximumFrameLatency(frames) {
            tracing::warn!(error = %e, "swap chain: SetMaximumFrameLatency refused; not waited for");
            return;
        }
        let handle = two.GetFrameLatencyWaitableObject();
        if handle.is_invalid() || handle.0.is_null() {
            tracing::warn!("swap chain: no frame-latency waitable object; not waited for");
            return;
        }
        WAIT.store(handle.0 as isize, Relaxed);
        true
    };
    if made {
        tracing::info!(
            frames,
            "swap chain: waitable, at most {frames} picture(s) in flight (LEILA_MAX_FRAME_LATENCY)"
        );
    }
}

pub(crate) fn swap_chain_gone() {
    WAIT.store(0, Relaxed);
}

pub fn frame_begin() {
    let handle = WAIT.load(Relaxed);
    if handle == 0 {
        return;
    }
    let _ = unsafe {
        windows::Win32::System::Threading::WaitForSingleObjectEx(HANDLE(handle as *mut std::ffi::c_void), 100, true)
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;

    #[test]
    fn max_frame_latency_parses_1_to_3_and_defaults_off() {
        assert_eq!(parse_latency(None), None);
        assert_eq!(parse_latency(Some("")), None);
        assert_eq!(parse_latency(Some("0")), None);
        assert_eq!(parse_latency(Some(" off ")), None);
        assert_eq!(parse_latency(Some("1")), Some(1));
        assert_eq!(parse_latency(Some(" 2 ")), Some(2));
        assert_eq!(parse_latency(Some("3")), Some(3));
        assert_eq!(parse_latency(Some("4")), None);
        assert_eq!(parse_latency(Some("1.5")), None);
        assert_eq!(parse_latency(Some("x")), None);
    }

    #[test]
    fn waitable_flag_is_added_only_when_asked() {
        let tearing = DXGI_SWAP_CHAIN_FLAG(DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0);
        assert_eq!(with_waitable(tearing, false), tearing);
        let both = with_waitable(tearing, true);
        assert_eq!(
            both.0,
            tearing.0 | DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0
        );
        assert_eq!(
            with_waitable(DXGI_SWAP_CHAIN_FLAG(0), true).0,
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0
        );
    }
}
