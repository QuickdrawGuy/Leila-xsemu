use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::FastMap;

type List = Option<ID3D12CommandList>;

pub(super) const LEAST: u64 = 3;
const MOST: u32 = 4;

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_JOIN_STARTS");
        tracing::info!(on, "graphics queue: submissions joined into one call while the card has enough to run (LEILA_JOIN_STARTS)");
        on
    })
}

pub(super) fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::JOIN_STARTS)
}

pub(super) fn always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    cfg!(test) && *ON.get_or_init(|| std::env::var_os("JOIN_TEST").is_some())
}

static JOINED: AtomicU64 = AtomicU64::new(0);
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn line(frames: f64) {
    let [kept, joined, early] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    if kept > 0.0 {
        tracing::info!(
            "graphics submissions per frame (LEILA_JOIN_STARTS): {kept:.1} kept back, {joined:.1} of them sent in the \
             call of the one before; {early:.1} calls went early for something else on the queue"
        );
    }
}

#[cfg(test)]
pub(crate) fn joined() -> u64 {
    JOINED.load(Relaxed)
}

pub(crate) fn flip_idle(more: u64) -> Option<&'static str> {
    (more & crate::flip::JOIN_STARTS != 0 && JOINED.load(Relaxed) == 0)
        .then_some("no two submissions were joined, the card never had enough to run")
}

pub(super) type Named = FastMap<usize, bool>;

fn apart(named: &Named, first: &Named) -> bool {
    first.iter().any(|(key, before_none)| named.get(key).is_some_and(|after_none| *after_none || *before_none))
}

#[derive(Default)]
struct Kept {
    lists: Vec<List>,
    submissions: u32,
    named: Named,
    signals: Vec<(ID3D12Fence, u64, bool)>,
}

#[derive(Default)]
pub(super) struct Joined {
    any: AtomicBool,
    kept: Mutex<Kept>,
}

pub(super) struct Sending<'a> {
    pub(super) calls: Vec<&'a [List]>,
    pub(super) first: &'a Named,
    pub(super) last: &'a Named,
}

impl Joined {
    pub(super) fn any(&self) -> bool {
        self.any.load(Relaxed)
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn go(&self, kept: &mut Kept, queue: &ID3D12CommandQueue) {
        if !kept.lists.is_empty() {
            crate::waits::executed(kept.lists.len());
            unsafe { queue.ExecuteCommandLists(&kept.lists) };
        }
        kept.lists.clear();
        kept.named.clear();
        kept.submissions = 0;
        for (fence, value, _) in kept.signals.drain(..) {
            if let Err(e) = unsafe { queue.Signal(&fence, value) } {
                super::fail(format_args!("a kept submission could not be followed by its signal ({e})"));
            }
        }
        self.any.store(false, Relaxed);
    }

    pub(super) fn send(&self, queue: &ID3D12CommandQueue) {
        if self.any() {
            COUNTS[2].fetch_add(1, Relaxed);
            self.go(&mut self.lock(), queue);
        }
    }

    pub(super) fn keep(&self, queue: &ID3D12CommandQueue, sending: &Sending, wait: List) {
        let mut kept = self.lock();
        for (i, call) in sending.calls.iter().enumerate() {
            let join = i == 0
                && wait.is_some()
                && !kept.lists.is_empty()
                && kept.submissions < MOST
                && !apart(&kept.named, sending.first);
            if join {
                JOINED.fetch_add(1, Relaxed);
                COUNTS[1].fetch_add(1, Relaxed);
                kept.lists.push(wait.clone());
            } else {
                self.go(&mut kept, queue);
            }
            kept.lists.extend(call.iter().cloned());
            self.any.store(true, Relaxed);
        }
        if sending.calls.len() > 1 {
            kept.named.clear();
        }
        for (&key, &after_none) in sending.last {
            *kept.named.entry(key).or_insert(false) |= after_none;
        }
        kept.submissions += 1;
        COUNTS[0].fetch_add(1, Relaxed);
    }

    pub(super) fn signal(&self, fence: &ID3D12Fence, value: u64, own: bool) -> bool {
        if !self.any() {
            return false;
        }
        let mut kept = self.lock();
        if kept.lists.is_empty() {
            return false;
        }
        kept.signals.push((fence.clone(), value, own));
        true
    }

    pub(super) fn first_value(&self) -> Option<u64> {
        if !self.any() {
            return None;
        }
        self.lock().signals.iter().find(|(_, _, own)| *own).map(|&(_, value, _)| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Joined {
        fn counts(&self) -> (usize, u32) {
            let kept = self.lock();
            (kept.lists.len(), kept.submissions)
        }
    }

    #[test]
    fn a_use_with_no_wait_keeps_two_submissions_apart() {
        let map = |uses: &[(usize, bool)]| uses.iter().copied().collect::<Named>();
        assert!(!apart(&map(&[(1, false)]), &map(&[(1, false), (2, true)])));
        assert!(apart(&map(&[(1, false)]), &map(&[(1, true)])));
        assert!(apart(&map(&[(1, true)]), &map(&[(1, false)])));
        assert!(!apart(&map(&[(1, true)]), &map(&[(2, true)])));
    }

    #[test]
    fn what_is_kept_goes_in_order_with_its_signals_before_anything_else() {
        let Some(host) = crate::host::host() else { return };
        let device = &host.device;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut allocators = Vec::new();
            let mut list = || -> List {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.Close().unwrap();
                allocators.push(allocator);
                Some(windows::core::Interface::cast(&list).unwrap())
            };
            let joined = Joined::default();
            let named = |uses: &[(usize, bool)]| uses.iter().copied().collect::<Named>();
            let keep = |lists: &[List], first: &Named, wait: List| {
                joined.keep(&queue, &Sending { calls: vec![lists], first, last: first }, wait);
            };
            assert!(!joined.signal(&fence, 1, true), "nothing kept: the caller signals");
            let (a, b, c, wait) = ([list()], [list()], [list()], list());
            let use_one = named(&[(1, false)]);
            keep(&a, &use_one, None);
            assert!(joined.signal(&fence, 1, true));
            keep(&b, &use_one, wait);
            assert!(joined.signal(&fence, 2, true));
            assert_eq!(joined.counts(), (3, 2));
            assert_eq!((joined.first_value(), fence.GetCompletedValue()), (Some(1), 0));
            keep(&c, &named(&[(1, true)]), list());
            assert_eq!((joined.counts().0, joined.first_value()), (1, None));
            assert!(joined.signal(&fence, 3, true));
            joined.send(&queue);
            assert!(!joined.any());
            let since = std::time::Instant::now();
            while fence.GetCompletedValue() < 3 {
                assert!(since.elapsed().as_secs() < 10, "the queue did not run");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn no_more_than_a_few_submissions_share_a_call() {
        let Some(host) = crate::host::host() else { return };
        let queue: ID3D12CommandQueue = unsafe {
            host.device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap()
        };
        let list = || -> List {
            unsafe {
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList =
                    host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                list.Close().unwrap();
                std::mem::forget(allocator);
                Some(windows::core::Interface::cast(&list).unwrap())
            }
        };
        let (joined, none) = (Joined::default(), Named::default());
        let submissions: Vec<[List; 1]> = (0..MOST + 1).map(|_| [list()]).collect();
        for one in &submissions {
            joined.keep(&queue, &Sending { calls: vec![one], first: &none, last: &none }, list());
        }
        assert_eq!(joined.counts(), (1, 1));
        joined.send(&queue);
        unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, Default::default()).unwrap();
        }
    }
}
