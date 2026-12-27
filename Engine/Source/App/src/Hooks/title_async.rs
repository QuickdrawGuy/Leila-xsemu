use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use leila_game::subrender::AsyncMask;
use leila_gpu::flip::{TITLE_ASYNC_KEPT, TITLE_ASYNC_OFF, on, switches};

struct Live {
    asked: &'static AtomicU32,
    latch: extern "system" fn(),
    kinds: u32,
}

static LIVE: OnceLock<Live> = OnceLock::new();

fn kinds(text: &str, own: u32) -> Option<u32> {
    let text = text.trim();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    u32::from_str_radix(digits, 16).ok().map(|bits| bits & own)
}

extern "system" fn latch() {
    let Some(live) = LIVE.get() else { return };
    (live.latch)();
    let off = on(TITLE_ASYNC_OFF);
    live.asked.store(if off { 0 } else { live.kinds }, Relaxed);
    if off {
        TITLE_ASYNC_KEPT.fetch_add(1, Relaxed);
    }
}

pub(crate) fn install(m: &AsyncMask, base: usize) {
    let own = u32::from_le_bytes([m.set.old[1], m.set.old[2], m.set.old[3], m.set.old[4]]);
    let text = std::env::var("LEILA_TITLE_ASYNC").ok().filter(|t| !t.trim().is_empty());
    let asked = match text.as_deref().map(|t| kinds(t, own)) {
        None => own,
        Some(Some(kinds)) => kinds,
        Some(None) => {
            tracing::warn!("LEILA_TITLE_ASYNC is not a hexadecimal number, not used");
            own
        }
    };
    if asked != own {
        let mut new = m.set.old.to_vec();
        new[1..].copy_from_slice(&asked.to_le_bytes());
        if let Err(e) = unsafe { leila_loader::patch(base + m.set.rva, m.set.old, &new) } {
            tracing::warn!("the title's async passes: title+{:#x} not patched: {e}; as the title has them", m.set.rva);
            return;
        }
        tracing::info!("the title's async passes: kinds {asked:#x} of its {own:#x} (LEILA_TITLE_ASYNC)");
    }
    if !switches(TITLE_ASYNC_OFF) {
        return;
    }
    let live = unsafe {
        Live {
            asked: AtomicU32::from_ptr((base + m.asked) as *mut u32),
            latch: std::mem::transmute::<usize, extern "system" fn()>(base + m.latch),
            kinds: asked,
        }
    };
    let _ = LIVE.set(live);
    match unsafe { leila_loader::call_site(base + m.call.rva, &m.call.bytes, latch as *const () as usize) } {
        Ok(()) => tracing::info!("the title's async passes are switched in this run (LEILA_FLIP=title_async_off)"),
        Err(e) => tracing::warn!("the title's async passes: the call at title+{:#x} not replaced: {e}", m.call.rva),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kinds_the_title_allows_are_left() {
        assert_eq!(kinds("0", 0xDE4F), Some(0));
        assert_eq!(kinds(" 0x201 ", 0xDE4F), Some(0x201));
        assert_eq!(kinds("ffffffff", 0xDE4F), Some(0xDE4F));
        assert_eq!(kinds("0x20", 0xDE4F), Some(0));
        assert_eq!(kinds("on", 0xDE4F), None);
    }
}
