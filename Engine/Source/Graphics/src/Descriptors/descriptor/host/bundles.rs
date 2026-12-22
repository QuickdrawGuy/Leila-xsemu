use super::{HostHeap, Taken};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock, Weak,
    atomic::{AtomicU64, Ordering::*},
};
use std::time::{Duration, Instant};

pub(super) const STAGING: u32 = super::STAGED * 3 / 8;
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Source {
    Publication(u64),
    Constant(u64, u32),
    Buffer(usize, i32, u64, u32, u32, i32),
    Texture(usize, Option<[u32; 10]>),
    BufferUav(usize, i32, u64, u32, u32, u64, i32),
    NullTexture,
    NullRawUav,
    NullRaw,
}

pub(crate) struct BundleRun {
    pub(crate) first: u32,
    copied: OnceLock<()>,
    key: Arc<[Source]>,
    ring: Weak<Mutex<Ring>>,
}

impl Drop for BundleRun {
    fn drop(&mut self) {
        let Some(ring) = self.ring.upgrade() else {
            return;
        };
        let mut ring = ring.lock().unwrap_or_else(|e| e.into_inner());
        if ring
            .tables
            .get(&self.key)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            ring.tables.remove(&self.key);
        }
        let start = (self.first - ring.base) as usize;
        for i in start..start + self.key.len() {
            ring.taken.set_taken(i, false);
        }
        ring.live -= self.key.len();
        ring.low = ring.low.min(ring.live);
        ring.log();
    }
}

#[derive(Default)]
pub(crate) struct BundleRefs(pub(crate) Vec<Arc<BundleRun>>);

impl BundleRefs {
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

pub(super) struct Ring {
    base: u32,
    next: usize,
    taken: Taken,
    tables: crate::host::FastMap<Arc<[Source]>, Weak<BundleRun>>,
    copies: u64,
    reused: u64,
    live: usize,
    low: usize,
    high: usize,
    report: Instant,
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static WAIT: Mutex<()> = Mutex::new(());
static SPACE: Condvar = Condvar::new();
static WAITS: AtomicU64 = AtomicU64::new(0);

fn bundle_generation() -> u64 {
    GENERATION.load(Acquire)
}

static LISTS: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct ListBundles(Vec<Arc<BundleRun>>);

impl ListBundles {
    pub(crate) fn holds_runs(&self) -> bool {
        !self.0.is_empty()
    }

    pub(crate) fn commit(&mut self, draw: &mut BundleRefs) {
        debug_assert!(!draw.0.is_empty());
        if !self.holds_runs() {
            LISTS.fetch_add(1, Relaxed);
        }
        self.0.append(&mut draw.0);
    }

    pub(crate) fn retire(&mut self) {
        if self.holds_runs() {
            LISTS.fetch_sub(1, Relaxed);
            self.0.clear();
            bundle_ready();
        }
    }
}

impl Drop for ListBundles {
    fn drop(&mut self) {
        self.retire();
    }
}

pub(crate) fn bundle_ready() {
    let _guard = WAIT.lock().unwrap_or_else(|e| e.into_inner());
    GENERATION.fetch_add(1, Release);
    SPACE.notify_all();
}

fn wait_for_bundle(generation: u64) -> bool {
    WAITS.fetch_add(1, Relaxed);
    let guard = WAIT.lock().unwrap_or_else(|e| e.into_inner());
    let (_guard, timeout) = SPACE
        .wait_timeout_while(guard, Duration::from_millis(100), |_| {
            generation == bundle_generation()
        })
        .unwrap_or_else(|e| e.into_inner());
    timeout.timed_out()
}

static STOCK_BINDS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn bind_or_wait<T>(
    primary: &T,
    stock: &OnceLock<Box<T>>,
    mut bind: impl FnMut(&T) -> bool,
    prepare: impl Fn(),
) -> bool {
    loop {
        let generation = bundle_generation();
        if bind(primary) {
            return true;
        }
        if stock.get().is_none() {
            prepare();
        }
        if let Some(raw) = stock.get() {
            let bound = bind(raw);
            if bound {
                STOCK_BINDS.fetch_add(1, Relaxed);
            }
            return bound;
        }
        wait_for_bundle(generation);
    }
}

impl Ring {
    pub(super) fn new(base: u32, size: u32) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            base,
            next: 0,
            taken: Taken::new(size, 0),
            tables: Default::default(),
            copies: 0,
            reused: 0,
            live: 0,
            low: 0,
            high: 0,
            report: Instant::now(),
        }))
    }

    fn get(owner: &Arc<Mutex<Self>>, key: &[Source]) -> Option<Arc<BundleRun>> {
        let mut ring = owner.lock().unwrap_or_else(|e| e.into_inner());
        ring.log();
        if let Some(run) = ring.tables.get(key).and_then(Weak::upgrade) {
            ring.reused += 1;
            return Some(run);
        }
        let n = key.len();
        if n > ring.taken.len - ring.live {
            return None;
        }
        let first = ring.taken.free_run(ring.next, n)?;
        ring.next = first + n;
        ring.taken.take(first, n);
        ring.live += n;
        ring.high = ring.high.max(ring.live);
        ring.copies += 1;
        let run = Arc::new(BundleRun {
            first: ring.base + first as u32,
            copied: OnceLock::new(),
            key: key.into(),
            ring: Arc::downgrade(owner),
        });
        ring.tables.insert(run.key.clone(), Arc::downgrade(&run));
        Some(run)
    }

    fn log(&mut self) {
        if self.report.elapsed() >= Duration::from_secs(5) {
            tracing::info!(
                copies = self.copies,
                reused = self.reused,
                in_use = self.live,
                in_use_min = self.low,
                in_use_max = self.high,
                size = self.taken.len,
                waits = WAITS.swap(0, Relaxed),
                lists_holding_runs = LISTS.load(Relaxed),
                stock_binds = STOCK_BINDS.swap(0, Relaxed),
                "bundled bindings"
            );
            self.report = Instant::now();
            self.copies = 0;
            self.reused = 0;
            self.low = self.live;
            self.high = self.live;
        }
    }
}

impl HostHeap {
    pub(crate) fn copy_table(&self, slots: &[u32]) -> Option<Arc<BundleRun>> {
        let source = self.copies.as_ref()?;
        let mut key = [Source::Publication(0); 64];
        let key = key.get_mut(..slots.len())?;
        for (&slot, entry) in slots.iter().zip(key.iter_mut()) {
            let cell = source
                .contents
                .get(slot.checked_sub(source.base)? as usize)?;
            *entry = (*cell.lock().unwrap_or_else(|e| e.into_inner()))?;
        }
        let run = Ring::get(&source.ring, key)?;
        run.copied.get_or_init(|| {
            for (i, &slot) in slots.iter().enumerate() {
                source.copy(slot, self.cpu(run.first + i as u32));
            }
        });
        Some(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use Source::*;

    fn recording(run: Arc<BundleRun>) -> ListBundles {
        let mut list = ListBundles::default();
        list.commit(&mut BundleRefs(vec![run]));
        list
    }

    #[test]
    fn full_ring_binds_stock_before_the_recorder_can_submit() {
        let ring = Ring::new(0, 4);
        let mut earlier = recording(Ring::get(&ring, &[NullRaw; 2]).unwrap());
        let current = recording(Ring::get(&ring, &[NullTexture; 2]).unwrap());
        let stock = OnceLock::new();
        let mut attempts = Vec::new();
        assert!(bind_or_wait(
            &1,
            &stock,
            |&variant| {
                attempts.push(variant);
                assert!(attempts.len() <= 2, "retried with all lists unsubmitted");
                variant == 2 || Ring::get(&ring, &[Publication(1)]).is_some()
            },
            || stock.set(Box::new(2)).unwrap(),
        ));
        assert_eq!(attempts, [1, 2]);
        assert_eq!(ring.lock().unwrap().live, 4);
        earlier.retire();
        assert_eq!(ring.lock().unwrap().live, 2);
        drop(current);
        assert_eq!(ring.lock().unwrap().live, 0);
    }

    #[test]
    fn stock_bind_failure_does_not_wait_for_ring_space() {
        let stock = OnceLock::from(Box::new(2));
        let mut attempts = Vec::new();
        assert!(!bind_or_wait(
            &1,
            &stock,
            |&variant| {
                attempts.push(variant);
                assert!(attempts.len() <= 2);
                false
            },
            || panic!("stock already built"),
        ));
        assert_eq!(attempts, [1, 2]);
    }

    #[test]
    fn failed_stock_build_retries_after_retirement() {
        let stock = OnceLock::new();
        let mut attempts = 0;
        assert!(bind_or_wait(&1, &stock, |_| {
            attempts += 1;
            attempts == 2
        }, bundle_ready));
        assert_eq!(attempts, 2);
    }

    #[test]
    fn bundle_wait_observes_completion_before_sleep() {
        let ring = Ring::new(0, 2);
        let mut list = recording(Ring::get(&ring, &[NullRaw; 2]).unwrap());
        let generation = bundle_generation();
        assert!(Ring::get(&ring, &[Publication(1)]).is_none());
        list.retire();
        assert!(!wait_for_bundle(generation));
        assert!(Ring::get(&ring, &[Publication(1)]).is_some());
    }

    #[test]
    fn bundle_ring_wrap_waits_for_every_list() {
        let ring = Ring::new(10, 5);
        let a = [Publication(1), Publication(2)];
        let first = Ring::get(&ring, &a).unwrap();
        let second = Ring::get(&ring, &a).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let tail = Ring::get(&ring, &[NullRaw; 3]).unwrap();
        assert_eq!(tail.first, 12);
        drop(first);
        assert!(Ring::get(&ring, &[NullRaw; 2]).is_none());
        BundleRefs(vec![second]).clear();
        assert_eq!(Ring::get(&ring, &[NullRaw; 2]).unwrap().first, 10);
        assert!(Ring::get(&ring, &[Publication(3); 3]).is_none());
        drop(tail);
        assert!(Ring::get(&ring, &[NullRaw; 5]).is_some());
    }

    #[test]
    fn bundle_portable_frame_fits_without_reclaiming_live_tables() {
        let size = super::super::PORTABLE_VIEWS;
        let start = super::super::title_end(size) + 1 + super::super::SINGLES + STAGING;
        let ring = Ring::new(start, size - 1 - start);
        let mut lists = [BundleRefs::default(), BundleRefs::default()];
        for i in 0..8000 {
            let key = [Publication(i); 20];
            for list in &mut lists {
                let run = Ring::get(&ring, &key).unwrap();
                assert!(run.first + 20 < size);
                list.0.push(run);
            }
        }
        let r = ring.lock().unwrap();
        assert_eq!((r.copies, r.reused), (8000, 8000));
    }

    #[test]
    fn bundle_fallback_releases_only_the_uncommitted_draw() {
        let ring = Ring::new(0, 6);
        let mut committed = recording(Ring::get(&ring, &[NullRaw; 2]).unwrap());
        let mut draw = BundleRefs(vec![
            Ring::get(&ring, &[NullRaw; 2]).unwrap(),
            Ring::get(&ring, &[Publication(1); 3]).unwrap(),
        ]);
        assert!(Ring::get(&ring, &[Publication(2); 2]).is_none());
        draw.clear();
        assert_eq!(ring.lock().unwrap().live, 2);
        assert_eq!(Ring::get(&ring, &[Publication(3); 4]).unwrap().first, 2);
        committed.retire();
        assert_eq!(ring.lock().unwrap().live, 0);
    }

    #[test]
    fn bundle_frames_retire_at_three_in_flight() {
        let size = super::super::PORTABLE_VIEWS;
        let start = super::super::title_end(size) + 1 + super::super::SINGLES + STAGING;
        let ring = Ring::new(start, size - 1 - start);
        let mut frames = [
            ListBundles::default(),
            ListBundles::default(),
            ListBundles::default(),
        ];
        for frame in 0..12 {
            let list = &mut frames[frame % 3];
            list.retire();
            assert_eq!(ring.lock().unwrap().live, frame.min(2) * 48000);
            for draw in 0..8000 {
                let key = [Publication((frame * 8000 + draw) as u64); 6];
                list.commit(&mut BundleRefs(vec![Ring::get(&ring, &key).unwrap()]));
            }
            assert_eq!(ring.lock().unwrap().live, (frame + 1).min(3) * 48000);
        }
        drop(frames);
        let r = ring.lock().unwrap();
        assert_eq!((r.low, r.high, r.live), (0, 144000, 0));
        assert!(r.tables.is_empty());
    }

    #[test]
    fn bundle_content_includes_resource_range_and_order() {
        let ring = Ring::new(100, 8);
        let a = Buffer(1, 39, 0, 8, 0, 1);
        let b = Constant(256, 256);
        let first = Ring::get(&ring, &[a, b]).unwrap();
        assert!(Arc::ptr_eq(&first, &Ring::get(&ring, &[a, b]).unwrap()));
        for key in [
            [b, a],
            [Buffer(2, 39, 0, 8, 0, 1), b],
            [Buffer(1, 39, 1, 8, 0, 1), b],
        ] {
            assert_ne!(first.first, Ring::get(&ring, &key).unwrap().first);
        }
    }
}
