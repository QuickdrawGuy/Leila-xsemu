use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;

use crate::cardzones::Stamps;
use crate::host::Host;

pub(super) const SAMPLE_EVERY: u32 = 4;
const SLOTS: usize = u32::BITS as usize;

struct Pool {
    stamps: Stamps,
    used: AtomicU32,
    asks: [AtomicU32; 2],
    frequency: u64,
}

unsafe impl Send for Pool {}
unsafe impl Sync for Pool {}

static POOLS: [OnceLock<Option<Pool>>; 2] = [const { OnceLock::new() }; 2];

impl Pool {
    fn new(host: &Host, present_queue: bool) -> Option<Self> {
        let frequency = if present_queue {
            let present = crate::present_queue::get()?;
            unsafe { present.queue().GetTimestampFrequency() }.ok()?
        } else {
            host.queue_clock(crate::queues::GRAPHICS)?.1
        };
        if frequency == 0 {
            return None;
        }
        Some(Self {
            stamps: Stamps::new(&host.device, 2 * SLOTS as u32)?,
            used: AtomicU32::new(0),
            asks: [const { AtomicU32::new(0) }; 2],
            frequency,
        })
    }
}

pub(super) struct Ticket {
    pool: &'static Pool,
    slot: u32,
    generated: Option<bool>,
}

impl Ticket {
    pub(super) fn reserve(host: &Host, present_queue: bool, generated: bool) -> Option<Self> {
        let pool = POOLS[usize::from(present_queue)]
            .get_or_init(|| {
                let pool = Pool::new(host, present_queue);
                if pool.is_none() {
                    tracing::warn!(
                        present_queue,
                        "NVIDIA Frame Warp GPU timestamps unavailable"
                    );
                }
                pool
            })
            .as_ref()?;
        let ask = pool.asks[usize::from(generated)].fetch_add(1, Ordering::Relaxed);
        if ask % SAMPLE_EVERY != 0 {
            return None;
        }
        let busy = pool
            .used
            .fetch_update(Ordering::Acquire, Ordering::Relaxed, |mask| {
                (mask != u32::MAX).then(|| mask | (mask + 1))
            })
            .ok()?;
        Some(Self {
            pool,
            slot: busy.trailing_ones(),
            generated: None,
        })
    }

    pub(super) fn begin(&self, list: &ID3D12GraphicsCommandList) {
        self.pool.stamps.mark(list, 2 * self.slot);
    }

    pub(super) fn end(&self, list: &ID3D12GraphicsCommandList) {
        self.pool.stamps.mark(list, 2 * self.slot + 1);
        self.pool.stamps.resolve_pair(list, 2 * self.slot);
    }

    pub(super) fn submitted(&mut self, generated: bool) {
        self.generated = Some(generated);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(generated) = self.generated {
            let [start, end] = unsafe { self.pool.stamps.read_pair(2 * self.slot) };
            if end > start {
                let ms = (end - start) as f64 * 1000.0 / self.pool.frequency as f64;
                let mut all = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
                let stats = &mut all[usize::from(generated)];
                stats.samples += 1;
                stats.sum_ms += ms;
                stats.max_ms = stats.max_ms.max(ms);
            }
        }
        self.pool
            .used
            .fetch_and(!(1 << self.slot), Ordering::Release);
    }
}

#[derive(Default)]
pub(super) struct Stats {
    pub(super) samples: u64,
    pub(super) max_ms: f64,
    sum_ms: f64,
}

impl Stats {
    pub(super) fn mean_ms(&self) -> Option<f64> {
        (self.samples != 0).then(|| self.sum_ms / self.samples as f64)
    }
}

static TOTALS: Mutex<[Stats; 2]> = Mutex::new(
    [const {
        Stats {
            samples: 0,
            sum_ms: 0.0,
            max_ms: 0.0,
        }
    }; 2],
);

pub(super) fn take() -> [Stats; 2] {
    std::mem::take(&mut *TOTALS.lock().unwrap_or_else(|e| e.into_inner()))
}
