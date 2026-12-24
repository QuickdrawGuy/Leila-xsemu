use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const BLOCK: u64 = 256;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_CARD_TABLES"))
}

struct Dirty(Box<[AtomicU64]>);

impl Dirty {
    fn all(bytes: u64) -> Self {
        let blocks = bytes.div_ceil(BLOCK);
        Self(
            (0..blocks.div_ceil(64))
                .map(|w| {
                    let left = blocks - w * 64;
                    AtomicU64::new(if left >= 64 { u64::MAX } else { (1 << left) - 1 })
                })
                .collect(),
        )
    }

    fn mark(&self, dword: u32) {
        let block = u64::from(dword) * 4 / BLOCK;
        if let Some(word) = self.0.get((block / 64) as usize) {
            word.fetch_or(1 << (block % 64), Ordering::AcqRel);
        }
    }

    fn take(&self, bytes: u64) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for (w, word) in self.0.iter().enumerate() {
            if word.load(Ordering::Acquire) == 0 {
                continue;
            }
            let mut bits = word.swap(0, Ordering::AcqRel);
            while bits != 0 {
                let at = (w as u64 * 64 + u64::from(bits.trailing_zeros())) * BLOCK;
                bits &= bits - 1;
                let len = BLOCK.min(bytes - at);
                match runs.last_mut() {
                    Some((start, run)) if *start + *run == at => *run += len,
                    _ => runs.push((at, len)),
                }
            }
        }
        runs
    }
}

pub(crate) struct CardTable {
    pub(crate) source: ID3D12Resource,
    pub(crate) card: ID3D12Resource,
    bytes: u64,
    dirty: Dirty,
    compute: Option<Dirty>,
}

impl CardTable {
    pub(crate) fn changed(&self, index: u32) {
        self.dirty.mark(index);
        if let Some(compute) = &self.compute {
            compute.mark(index);
        }
    }

    pub(crate) fn take(&self, compute: bool) -> Vec<(u64, u64)> {
        let dirty = if compute { self.compute.as_ref() } else { Some(&self.dirty) };
        dirty.map_or_else(Vec::new, |d| d.take(self.bytes))
    }
}

static TABLES: Mutex<Vec<Weak<CardTable>>> = Mutex::new(Vec::new());

pub(crate) fn make(host: &crate::host::Host, source: &ID3D12Resource, bytes: u64, what: &str) -> Option<Arc<CardTable>> {
    if !on() {
        return None;
    }
    let card = host.uav_buffer(crate::hostmem::Pool::Bind, bytes)?;
    crate::host::name(&card, || format!("{what}, the card's"));
    let compute = crate::queues::async_compute().then(|| Dirty::all(bytes));
    let table = Arc::new(CardTable { source: source.clone(), card, bytes, dirty: Dirty::all(bytes), compute });
    TABLES.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&table));
    tracing::info!(what, mb = bytes >> 20, "table of a view heap kept in the card's memory");
    Some(table)
}

pub(crate) fn live() -> Vec<Arc<CardTable>> {
    let mut tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    tables.retain(|t| t.strong_count() != 0);
    tables.iter().filter_map(Weak::upgrade).collect()
}

static SENT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn note_sent(compute: bool, runs: u64, bytes: u64) {
    let compute = SENT[3].fetch_add(u64::from(compute), Ordering::Relaxed) + u64::from(compute);
    let sends = SENT[0].fetch_add(1, Ordering::Relaxed) + 1;
    let runs = SENT[1].fetch_add(runs, Ordering::Relaxed) + runs;
    let bytes = SENT[2].fetch_add(bytes, Ordering::Relaxed) + bytes;
    if sends == 1 || sends.is_multiple_of(4096) {
        tracing::info!(sends, compute, runs, mb = bytes >> 20, "card tables: sent so far");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_whole_then_joins_neighbours() {
        let d = Dirty::all(8 << 20);
        assert_eq!(d.take(8 << 20), [(0, 8 << 20)]);
        assert!(d.take(8 << 20).is_empty());
        d.mark(0);
        d.mark(63);
        d.mark(64);
        d.mark(64 * 64);
        assert_eq!(d.take(8 << 20), [(0, 512), (64 * 256, 256)]);
    }

    #[test]
    fn last_block_ends_with_the_table() {
        let d = Dirty::all(300);
        assert_eq!(d.take(300), [(0, 300)]);
        d.mark(70);
        assert_eq!(d.take(300), [(256, 44)]);
        d.mark(1 << 20);
        assert!(d.take(300).is_empty());
    }
}
