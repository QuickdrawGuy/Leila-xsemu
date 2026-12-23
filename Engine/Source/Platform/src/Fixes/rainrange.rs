use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use leila_game::hooks::RainHeightRange;

static TABLE: OnceLock<&'static RainHeightRange> = OnceLock::new();
static RANGE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

pub fn hooked(table: &'static RainHeightRange) {
    if TABLE.set(table).is_ok() {
        #[cfg(feature = "diagnostics")]
        leila_gpu::on_report(count::report);
    }
}

pub unsafe fn prepared(phase: usize) {
    let Some(table) = TABLE.get() else { return };
    let pair = unsafe { ((phase + table.range_at) as *const [u32; 2]).read_unaligned() };
    RANGE[0].store(pair[0], Relaxed);
    RANGE[1].store(pair[1], Relaxed);
    #[cfg(feature = "diagnostics")]
    count::PHASE.store(phase, Relaxed);
}

pub fn read() -> usize {
    let range_at = TABLE.get().map_or(0, |t| t.range_at);
    #[cfg(feature = "diagnostics")]
    count::read(range_at);
    (RANGE.as_ptr() as usize).wrapping_sub(range_at)
}

#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    pub(super) static PHASE: AtomicUsize = AtomicUsize::new(0);
    static READS: AtomicU64 = AtomicU64::new(0);
    static MOVED: AtomicU64 = AtomicU64::new(0);

    pub(super) fn read(range_at: usize) {
        READS.fetch_add(1, Relaxed);
        let phase = PHASE.load(Relaxed);
        if phase == 0 {
            return;
        }
        let live = unsafe { ((phase + range_at) as *const [u32; 2]).read_volatile() };
        let copy = [super::RANGE[0].load(Relaxed), super::RANGE[1].load(Relaxed)];
        MOVED.fetch_add(u64::from(live != copy), Relaxed);
    }

    pub(super) fn report() {
        let reads = READS.swap(0, Relaxed);
        let moved = MOVED.swap(0, Relaxed);
        if reads == 0 {
            return;
        }
        tracing::debug!(
            "rain height range since the last report: read {reads} times by the height map's build from the copy \
             taken at the phase's prepare, {moved} of them after the phase's own range had moved on"
        );
    }
}
