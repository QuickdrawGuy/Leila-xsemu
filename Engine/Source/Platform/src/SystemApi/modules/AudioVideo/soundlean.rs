use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use leila_gpu::flip;

fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_SOUND_LEAN");
        if on || flip::switches(flip::SOUND_LEAN) {
            tracing::info!(on, "audio: less memory for the same samples (LEILA_SOUND_LEAN)");
            let _ = flip::SOUND_COUNTS.set(counted);
        }
        on
    })
}

pub(crate) fn on() -> bool {
    asked() != flip::on(flip::SOUND_LEAN)
}

pub(crate) fn always() -> bool {
    asked() && !flip::switches(flip::SOUND_LEAN)
}

pub(crate) fn possible() -> bool {
    asked() || flip::switches(flip::SOUND_LEAN)
}

pub(crate) static DSP_BLOCKS: AtomicU64 = AtomicU64::new(0);
pub(crate) static DSP_PARTITIONS: AtomicU64 = AtomicU64::new(0);
pub(crate) static DSP_LEFT_OUT: AtomicU64 = AtomicU64::new(0);
pub(crate) static DSP_SHARED: AtomicU64 = AtomicU64::new(0);
pub(crate) static DECODERS_TAKEN: AtomicU64 = AtomicU64::new(0);
pub(crate) static DECODERS_NEAR: AtomicU64 = AtomicU64::new(0);

pub(crate) fn count(what: &AtomicU64, n: usize) {
    what.fetch_add(n as u64, Relaxed);
}

fn counted() -> [u64; 6] {
    [&DSP_BLOCKS, &DSP_PARTITIONS, &DSP_LEFT_OUT, &DSP_SHARED, &DECODERS_TAKEN, &DECODERS_NEAR].map(|c| c.load(Relaxed))
}
