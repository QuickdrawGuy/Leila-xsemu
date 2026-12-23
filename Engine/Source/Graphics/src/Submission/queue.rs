#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

static NEXT_PIX_OWNER: AtomicU64 = AtomicU64::new(1);

fn next_pix_owner() -> u64 {
    NEXT_PIX_OWNER.fetch_add(1, Ordering::Relaxed)
}

#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
    held: std::sync::Mutex<VecDeque<Held>>,
    pix_owner: u64,
    pix_active: AtomicBool,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

impl Queue {
    fn record_pix_begin(&self, begin: impl FnOnce(u64) -> crate::pix::BeginOutcome) {
        if begin(self.pix_owner).is_tracked() {
            self.pix_active.store(true, Ordering::Release);
        }
    }

    fn record_pix_end(&self, end: impl FnOnce(u64)) {
        if self.pix_active.load(Ordering::Acquire) {
            end(self.pix_owner);
        }
    }

    fn drop_pix_owner(&mut self, drop_owner: impl FnOnce(u64, u32)) {
        if std::mem::replace(self.pix_active.get_mut(), false) {
            drop_owner(self.pix_owner, self.kind);
        }
    }

    fn drop_pix_with_cell(&mut self, cell: &std::sync::OnceLock<Option<crate::host::Host>>) {
        self.drop_pix_owner(|owner, kind| {
            if let Some(host) = crate::host::initialized(cell) {
                host.queue_pix_drop_owner(kind, owner);
            }
        });
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.drop_pix_with_cell(crate::host::host_cell());
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PixOp {
    SetMarker(String),
    BeginEvent(String),
    EndEvent,
}

enum Held {
    Wait(crate::fence::FenceRef, u64),
    Value(crate::list::ValueWait),
    Run(Vec<crate::list::Detached>, Vec<usize>, [u64; 2]),
    Signal(crate::fence::FenceRef, u64),
    Pix(PixOp),
}

static WAITING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
static WAITING_NONEMPTY: AtomicBool = AtomicBool::new(false);

fn waiting_add(q: usize) {
    let mut waiting = lock(&WAITING);
    if !waiting.contains(&q) {
        waiting.push(q);
    }
    WAITING_NONEMPTY.store(true, Ordering::SeqCst);
}

fn waiting_remove(q: usize) {
    let mut waiting = lock(&WAITING);
    waiting.retain(|&w| w != q);
    WAITING_NONEMPTY.store(!waiting.is_empty(), Ordering::SeqCst);
}

static RELEASING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
static RECHECK: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
pub(crate) enum Releaser {
    Queue = 0,
    Present = 1,
    Fence = 2,
    Helper = 3,
    Watcher = 4,
}

static RELEASE_WAITED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn releasing(by: Releaser) -> std::sync::MutexGuard<'static, Vec<usize>> {
    let waiting = std::time::Instant::now();
    let one = lock(&RELEASING);
    RELEASE_WAITED[by as usize].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    one
}

pub(crate) fn release_waited() -> [u64; 5] {
    RELEASE_WAITED.each_ref().map(|w| w.swap(0, Ordering::Relaxed))
}

static STANDS_AT_VALUE: (std::sync::Mutex<bool>, std::sync::Condvar) =
    (std::sync::Mutex::new(false), std::sync::Condvar::new());

const VALUE_WATCH: std::time::Duration = std::time::Duration::from_micros(100);
const VALUE_YIELD_BUDGET: std::time::Duration = std::time::Duration::from_micros(300);

fn any_value_wait_met() -> bool {
    if !WAITING_NONEMPTY.load(Ordering::SeqCst) {
        return false;
    }
    WAITING.try_lock().is_ok_and(|waiting| {
        waiting.iter().any(|&q| {
            let held = unsafe { &(*(q as *const Queue)).held };
            held.try_lock()
                .is_ok_and(|held| matches!(held.front(), Some(Held::Value(wait)) if wait.met()))
        })
    })
}

fn poll_with_yield(
    mut check: impl FnMut() -> bool,
    mut still_waiting: impl FnMut() -> bool,
    yield_budget: std::time::Duration,
) -> bool {
    if check() {
        return true;
    }
    if yield_budget.is_zero() {
        return false;
    }
    let deadline = std::time::Instant::now() + yield_budget;
    loop {
        std::thread::yield_now();
        if check() {
            return true;
        }
        if !still_waiting() || std::time::Instant::now() >= deadline {
            return false;
        }
    }
}

fn watch_values() {
    crate::host::frame_thread();
    let mut yield_next = false;
    loop {
        {
            let mut stands = lock(&STANDS_AT_VALUE.0);
            while !*stands {
                yield_next = true;
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                stands = STANDS_AT_VALUE.1.wait(stands).unwrap_or_else(|e| e.into_inner());
            }
        }
        let met = if yield_next {
            yield_next = false;
            poll_with_yield(
                any_value_wait_met,
                || WAITING_NONEMPTY.load(Ordering::SeqCst),
                VALUE_YIELD_BUDGET,
            )
        } else {
            std::thread::sleep(VALUE_WATCH);
            any_value_wait_met()
        };
        if met {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            let seen = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
            if seen <= 4 || seen.is_power_of_two() {
                tracing::debug!(
                    times = seen,
                    "queues: a memory value a queue stood at was stored with no call behind it; the queues are looked at"
                );
            }
            release_held(false, Releaser::Watcher);
        }
    }
}

fn stands_at_value(stands: bool) {
    let mut now = lock(&STANDS_AT_VALUE.0);
    if *now == stands {
        return;
    }
    *now = stands;
    drop(now);
    if stands {
        static WATCHER: std::sync::Once = std::sync::Once::new();
        WATCHER.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("leila-value-wait".into()).spawn(watch_values) {
                tracing::warn!(error = %e, "queues: no thread to watch the memory values they wait for");
            }
        });
        STANDS_AT_VALUE.1.notify_one();
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn submit_cut(this: This, lists: &[This], split: bool) {
    let Some(host) = crate::host::host() else {
        return;
    };
    if crate::submitahead::on() {
        let began = std::time::Instant::now();
        let ahead = Ahead::take(this, lists);
        crate::dlssfg::submitted(lists);
        crate::submitahead::push_lists(ahead, began);
        return;
    }
    let first = if lock(&queue(this).held).is_empty() {
        lists
            .iter()
            .position(|&l| crate::list::cut_list(l))
            .unwrap_or(lists.len())
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list_made(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} held {} lists {named:?} (the first {first} run at once, the rest part by part)",
            Some(queue(this).kind),
            first < lists.len()
        )
    });
    if first > 0 && crate::host::late() {
        crate::host::sendprep::execute(host, &lists[..first], crate::queues::for_kind(queue(this).kind), split);
    } else if first > 0 {
        let now: Vec<_> = lists[..first]
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&now);
        crate::list::tables_done(&lists[..first]);
    }
    crate::dlssfg::submitted(lists);
    if first < lists.len() {
        let parts = crate::list::detach_parts(&lists[first..]);
        #[cfg(feature = "diagnostics")]
        {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(
                    kind = queue(this).kind,
                    lists = lists.len(),
                    run_at_once = first,
                    parts = parts.len(),
                    waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                    "queues: a submission is given to its queue part by part (its lists wait for memory values)"
                );
            }
        }
        {
            let mut held = lock(&queue(this).held);
            for (waits, taken, order) in parts {
                held.extend(waits.into_iter().map(Held::Value));
                held.push_back(Held::Run(taken, order, [0; 2]));
            }
        }
        waiting_add(this as usize);
    }
    release_held(false, Releaser::Queue);
}

pub(crate) struct Early {
    host: &'static crate::host::Host,
    queue: This,
    to: usize,
    left: u64,
    lists: usize,
    tries: EarlyTries,
    cut: Option<crate::host::sendprep::EarlyCut>,
}

const EARLY_TRIES: usize = 3;

#[derive(Default)]
struct EarlyTries {
    at: usize,
    open: usize,
}

impl EarlyTries {
    fn again(&self, ready: usize) -> bool {
        ready > self.at && self.open < EARLY_TRIES
    }

    fn note(&mut self, ready: usize, open: bool) {
        self.at = ready;
        self.open += usize::from(open);
    }
}

impl Early {
    fn new(this: This, host: &'static crate::host::Host, lists: &[This]) -> Option<Early> {
        let left = crate::feed::early()?;
        if this.is_null() || lists.len() < 2 {
            return None;
        }
        let to = crate::queues::for_kind(queue(this).kind);
        if !crate::feed::may_cut(to, lists.len()) || (1..lists.len()).any(|i| lists[..i].contains(&lists[i])) {
            return None;
        }
        Some(Early { host, queue: this, to, left, lists: lists.len(), tries: EarlyTries::default(), cut: None })
    }

    pub(crate) fn wants(&self, ready: usize) -> bool {
        self.cut.is_none()
            && self.tries.again(ready)
            && self.host.runs_dry(self.left)
            && lock(&queue(self.queue).held).is_empty()
    }

    pub(crate) fn send(&mut self, first: &[This], later: &[This]) -> usize {
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
        let end = first.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(first.len());
        let (now, behind) = first.split_at(end);
        let later: Vec<This> = behind.iter().chain(later).copied().collect();
        let sending = || {
            #[cfg(feature = "diagnostics")]
            {
                crate::passes::submitted(
                    self.queue as usize,
                    queue(self.queue).kind,
                    now.iter().flat_map(|&l| crate::list::host_parts(l)),
                );
                crate::capture::op(self.queue as usize, || {
                    format!("SUBMIT queue kind {:?} the first {end} of {} lists, sent early", queue(self.queue).kind, self.lists)
                });
            }
        };
        let sent = crate::host::sendprep::send_early(self.host, now, &later, self.to, sending);
        use crate::host::sendprep::EarlySend;
        self.tries.note(first.len(), matches!(sent, EarlySend::Open));
        match sent {
            EarlySend::Light => {
                crate::feed::add(crate::feed::LIGHT, 1);
                return 0;
            }
            EarlySend::Open => {
                crate::feed::add(crate::feed::REFUSED, 1);
                return 0;
            }
            EarlySend::Sent(cut) => self.cut = Some(cut),
        }
        crate::dlssfg::submitted(now);
        crate::feed::add(crate::feed::SENT, 1);
        crate::feed::add(crate::feed::SENT_LISTS, end as u64);
        release_held(false, Releaser::Queue);
        end
    }

    fn finish(self, rest: &[This]) -> bool {
        let Some(cut) = self.cut else {
            return false;
        };
        if !cut.closed(rest) {
            let began = std::time::Instant::now();
            crate::host::sendprep::land_all(self.host);
            crate::feed::found_open(self.to, self.lists, began.elapsed().as_micros() as u64);
        }
        true
    }
}

pub(crate) struct Ahead {
    queue: usize,
    to: usize,
    head: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    tail: crate::list::Parts,
    lists: usize,
}

unsafe impl Send for Ahead {}

impl Ahead {
    fn take(this: This, lists: &[This]) -> Ahead {
        let cut = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
        let duplicate = cut > 0 && lists[..cut].iter().any(|l| !l.is_null() && lists[cut..].contains(l));
        let (head, tail) = if duplicate {
            (Vec::new(), crate::list::detach_parts(lists))
        } else {
            let head = if cut > 0 { vec![crate::list::detach(&lists[..cut])] } else { Vec::new() };
            let tail = if cut < lists.len() { crate::list::detach_parts(&lists[cut..]) } else { Vec::new() };
            (head, tail)
        };
        Ahead {
            queue: this as usize,
            to: crate::queues::for_kind(queue(this).kind),
            head,
            tail,
            lists: lists.len(),
        }
    }

    pub(crate) fn lists(&self) -> usize {
        self.lists
    }

    pub(crate) fn run(self) {
        let Some(host) = crate::host::host() else {
            return;
        };
        let this = self.queue as This;
        let (now, behind) = if lock(&queue(this).held).is_empty() {
            (self.head, Vec::new())
        } else {
            (Vec::new(), self.head)
        };
        for (taken, order) in now {
            host.execute_late(taken, order, self.to, [0; 2]);
        }
        let mut pushed = false;
        {
            let mut held = lock(&queue(this).held);
            for (taken, order) in behind {
                held.push_back(Held::Run(taken, order, [0; 2]));
                pushed = true;
            }
            for (waits, taken, order) in self.tail {
                held.extend(waits.into_iter().map(Held::Value));
                held.push_back(Held::Run(taken, order, [0; 2]));
                pushed = true;
            }
        }
        if pushed {
            waiting_add(this as usize);
        }
        release_held(false, Releaser::Queue);
    }
}

fn hold(this: This, what: impl FnOnce() -> Held) -> bool {
    if this.is_null() {
        return false;
    }
    let mut held = lock(&queue(this).held);
    if held.is_empty() {
        return false;
    }
    held.push_back(what());
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Passing {
    None,
    All,
    Only(usize),
}

impl Passing {
    fn forces(self, q: usize) -> bool {
        match self {
            Passing::None => false,
            Passing::All => true,
            Passing::Only(presenting) => presenting == q,
        }
    }
}

fn drain_held(passing: Passing, queues: &mut Vec<usize>) {
    drain_held_with(passing, queues, emit_pix_op);
}

fn drain_held_with(passing: Passing, queues: &mut Vec<usize>, mut on_pix: impl FnMut(&Queue, PixOp)) {
    let mut at_value;
    loop {
        at_value = false;
        {
            let waiting = lock(&WAITING);
            queues.clear();
            queues.extend_from_slice(&waiting);
        }
        let mut moved = false;
        for &q in queues.iter() {
            let force = passing.forces(q);
            let held = unsafe { &(*(q as *const Queue)).held };
            let mut held = lock(held);
            loop {
                let met = match held.front() {
                    None => break,
                    Some(Held::Wait(fence, value))
                        if !force && crate::fence::value(fence.as_this()) < *value =>
                    {
                        break;
                    }
                    Some(Held::Value(wait)) => match value_met(wait) {
                        None if !force => {
                            at_value = true;
                            break;
                        }
                        met => met,
                    },
                    Some(_) => None,
                };
                let Some(next) = held.pop_front() else {
                    break;
                };
                match next {
                    Held::Wait(..) => {}
                    Held::Value(wait) => {
                        if let Some(after) = met
                            && let Some(Held::Run(_, _, behind)) = held.iter_mut().find(|h| matches!(h, Held::Run(..)))
                        {
                            for (b, a) in behind.iter_mut().zip(after) {
                                *b = (*b).max(a);
                            }
                        }
                        if force && met.is_none() {
                            static SEEN: AtomicU64 = AtomicU64::new(0);
                            if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
                                tracing::warn!(
                                    queue = format_args!("{q:#x}"),
                                    ?wait,
                                    "queues: a wait for a memory value was not met at a present; the queue runs on"
                                );
                            }
                        }
                    }
                    Held::Run(lists, order, after) => {
                        #[cfg(feature = "diagnostics")]
                        let _released = crate::heapfeed::Released::part();
                        #[cfg(feature = "diagnostics")]
                        crate::capture::op(q, || {
                            format!(
                                "RUN held submission of {} lists (forced {force})",
                                order.len()
                            )
                        });
                        #[cfg(feature = "diagnostics")]
                        {
                            let waits = held.iter().take_while(|h| matches!(h, Held::Value(_))).count();
                            if waits > 0
                                && matches!(held.get(waits), Some(Held::Run(..)))
                                && held.iter().take(waits).all(|h| matches!(h, Held::Value(w) if w.met()))
                            {
                                crate::copystat::add(crate::copystat::C::PartsTogether, 1);
                            }
                        }
                        if crate::host::late()
                            && let Some(host) = crate::host::host()
                        {
                            let kind = unsafe { (*(q as *const Queue)).kind };
                            host.execute_late(lists, order, crate::queues::for_kind(kind), after);
                        } else {
                            let _ = after;
                            let ran = {
                                let runs: Vec<&crate::host::HostList> =
                                    order.iter().map(|&i| lists[i].host()).collect();
                                match crate::host::host() {
                                    Some(host) => {
                                        host.execute(&runs);
                                        true
                                    }
                                    None => false,
                                }
                            };
                            if ran {
                                crate::list::recycle(lists, &order);
                            }
                        }
                        if force {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::Forced, 1);
                            static ONCE: AtomicBool = AtomicBool::new(false);
                            if !ONCE.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "queues: a queue still held a submission at a present; its fence was not reached"
                                );
                            }
                        }
                    }
                    Held::Signal(fence, value) => {
                        if !crate::host::late_signal(fence.as_this(), value) {
                            crate::fence::set(fence.as_this(), value);
                        }
                    }
                    Held::Pix(op) => {
                        let q_ref = unsafe { &*(q as *const Queue) };
                        on_pix(q_ref, op);
                    }
                }
                moved = true;
            }
            if held.is_empty() {
                waiting_remove(q);
            }
        }
        if !moved {
            break;
        }
    }
    stands_at_value(at_value);
}

pub(crate) fn release_held(all: bool, by: Releaser) {
    if !WAITING_NONEMPTY.load(Ordering::SeqCst) {
        return;
    }
    let opt = crate::perf_flags::opt_release_held();
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    let mut guard = if opt && !all && !matches!(by, Releaser::Fence | Releaser::Present) {
        RECHECK.store(true, Ordering::SeqCst);
        match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        }
    } else {
        releasing(by)
    };
    loop {
        RECHECK.store(false, Ordering::SeqCst);
        drain_held(if all { Passing::All } else { Passing::None }, &mut guard);
        drop(guard);
        if !crate::perf_flags::opt_release_held() || !RECHECK.load(Ordering::SeqCst) {
            break;
        }
        guard = match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => break,
        };
    }
}

fn scoped_present_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_SCOPED_PRESENT_WAIT");
        if on {
            tracing::info!(
                "queues: a present releases only its own queue past unmet waits (LEILA_SCOPED_PRESENT_WAIT)"
            );
        }
        on
    })
}

fn release_held_at_present(presenting: This, late: bool) {
    if !WAITING_NONEMPTY.load(Ordering::SeqCst) {
        return;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    let mut guard = releasing(Releaser::Present);
    RECHECK.store(false, Ordering::SeqCst);
    if late {
        drain_held(Passing::None, &mut guard);
    }
    let passing = if scoped_present_wait() {
        Passing::Only(presenting as usize)
    } else {
        Passing::All
    };
    drain_held(passing, &mut guard);
    drop(guard);
    if crate::perf_flags::opt_release_held() && RECHECK.load(Ordering::SeqCst) {
        release_held(false, Releaser::Present);
    }
}

pub(crate) fn held_report() -> Vec<String> {
    let Ok(waiting) = WAITING.try_lock() else {
        return vec!["queues: the list of waiting queues is locked".into()];
    };
    let mut lines = Vec::new();
    for &q in waiting.iter() {
        let queue = unsafe { &*(q as *const Queue) };
        let Ok(held) = queue.held.try_lock() else {
            lines.push(format!("queue {q:#x} kind {}: what it holds is locked", queue.kind));
            continue;
        };
        let stands = match held.front() {
            None => "nothing".to_string(),
            Some(Held::Wait(fence, value)) => {
                format!(
                    "a wait for the fence {:#x} to reach {value} (now {})",
                    fence.addr(),
                    crate::fence::value(fence.as_this())
                )
            }
            Some(Held::Value(wait)) => format!("{wait:?} (in memory now: {:?})", wait.now()),
            Some(Held::Run(_, order, _)) => format!("a submission of {} lists", order.len()),
            Some(Held::Signal(fence, value)) => format!("a signal of the fence {:#x} to {value}", fence.addr()),
            Some(Held::Pix(op)) => match op {
                PixOp::SetMarker(name) => format!("a PIX marker ({name})"),
                PixOp::BeginEvent(name) => format!("a PIX event ({name})"),
                PixOp::EndEvent => "a PIX event end".to_string(),
            },
        };
        let count = |f: fn(&Held) -> bool| held.iter().filter(|h| f(h)).count();
        let signals: Vec<String> = held
            .iter()
            .filter_map(|h| match h {
                Held::Signal(fence, value) => {
                    Some(format!("{:#x} to {value} (now {})", fence.addr(), crate::fence::value(fence.as_this())))
                }
                _ => None,
            })
            .take(4)
            .collect();
        lines.push(format!(
            "queue {q:#x} kind {} stands at {stands}; behind it {} fence waits, {} value waits, {} submissions, {} signals {signals:?}",
            queue.kind,
            count(|h| matches!(h, Held::Wait(..))),
            count(|h| matches!(h, Held::Value(_))),
            count(|h| matches!(h, Held::Run(..))),
            count(|h| matches!(h, Held::Signal(..))),
        ));
    }
    lines
}

fn value_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    if wait.met() {
        return Some([0; 2]);
    }
    if crate::host::late() { crate::host::late_met(wait) } else { None }
}

fn queue<'a>(this: This) -> &'a Queue {
    unsafe { &*this.cast::<Queue>() }
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "queues: command queue made");
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
        held: Default::default(),
        pix_owner: next_pix_owner(),
        pix_active: AtomicBool::new(false),
    });
    object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out)
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    kind: u32,
    flags: u32,
    engine_or_pipe: u32,
    queue: u32,
}

pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(desc = ?x, "queues: console command queue made");
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    create(this, &desc, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    let mut held_releasing = false;
    let count = object::release_boxed_held::<Queue, _>(this, || {
        crate::submitahead::drain(crate::submitahead::Drain::Release);
        let one = releasing(Releaser::Queue);
        held_releasing = true;
        let mut waiting = lock(&WAITING);
        waiting.retain(|&q| q != this as usize);
        WAITING_NONEMPTY.store(!waiting.is_empty(), Ordering::SeqCst);
        (one, waiting)
    });
    if held_releasing && RECHECK.load(Ordering::SeqCst) {
        release_held(false, Releaser::Queue);
    }
    count
}

extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _timed = crate::framewaits::call(crate::framewaits::Call::Execute);
    if let Some(host) = crate::host::host() {
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        let made;
        let mut split = true;
        let lists = if crate::list::thin_on() {
            let mut early = Early::new(this, host, lists);
            made = crate::list::thin_submitted(lists, early.as_mut());
            split = !early.is_some_and(|early| early.finish(&made));
            &made[..]
        } else {
            lists
        };
        leila_tracy::title_thread_name("title: submits");
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
        #[cfg(feature = "diagnostics")]
        crate::passes::submitted(
            this as usize,
            if this.is_null() { u32::MAX } else { queue(this).kind },
            lists.iter().flat_map(|&l| crate::list::host_parts(l)),
        );
        if !this.is_null() {
            submit_cut(this, lists, split);
            return;
        }
        crate::submitahead::drain(crate::submitahead::Drain::Other);
        let kept = hold(this, || {
            let (taken, order) = crate::list::detach(lists);
            Held::Run(taken, order, [0; 2])
        });
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let kind = (!this.is_null()).then(|| queue(this).kind);
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list_made(l) {
                    Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                    None => format!("title {l:?}"),
                })
                .collect();
            format!("SUBMIT queue kind {kind:?} held {kept} lists {named:?}")
        });
        if kept {
            return;
        }
        let host_lists: Vec<_> = lists
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&host_lists);
        crate::list::tables_done(lists);
        release_held(false, Releaser::Queue);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "queues: command lists submitted with no host device to run them");
    }
}

#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
    _source: *const u8,
    _placement: *const u8,
    colour_space: u32,
    _rest: [u32; 7],
}
const _: () = assert!(std::mem::size_of::<Plane>() == 72);
const HDR10_COLOUR_SPACE: u32 = 12;
extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}
extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence, value)
}
fn pix_op_from(marker: crate::pix::DecodedMarker) -> PixOp {
    match marker.kind {
        crate::pix::EventKind::SetMarker => PixOp::SetMarker(marker.name),
        crate::pix::EventKind::BeginEvent => PixOp::BeginEvent(marker.name),
        crate::pix::EventKind::EndEvent => PixOp::EndEvent,
    }
}

fn emit_pix_op(q: &Queue, op: PixOp) {
    let Some(host) = crate::host::host() else {
        return;
    };
    match op {
        PixOp::SetMarker(name) => host.queue_pix_set_marker(q.kind, &name),
        PixOp::BeginEvent(name) => {
            q.record_pix_begin(|owner| host.queue_pix_begin_event(q.kind, owner, &name));
        }
        PixOp::EndEvent => {
            q.record_pix_end(|owner| host.queue_pix_end_event(q.kind, owner));
        }
    }
}

fn apply_pix_marker(this: This, marker: crate::pix::DecodedMarker) {
    apply_pix_marker_with(this, marker, crate::pix::forward_enabled(), emit_pix_op);
}

fn apply_pix_marker_with(
    this: This,
    marker: crate::pix::DecodedMarker,
    forward: bool,
    emit_now: impl FnOnce(&Queue, PixOp),
) {
    crate::pix::log_marker("queue", &marker);
    if !forward || this.is_null() {
        return;
    }
    let q = queue(this);
    let op = pix_op_from(marker);
    let mut held = lock(&q.held);
    if !held.is_empty() {
        held.push_back(Held::Pix(op));
        return;
    }
    drop(held);
    emit_now(q, op);
}

extern "system" fn set_marker(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::SetMarker, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn begin_event(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::BeginEvent, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn end_event(this: This) {
    if crate::pix::enabled() {
        apply_pix_marker(this, crate::pix::DecodedMarker::end_event());
    }
}

extern "system" fn insert_gpu_marker(
    this: This,
    opcode: u8,
    data: *const std::ffi::c_void,
    size: u32,
) {
    if let Some(decoded) = unsafe { crate::pix::decode_gpu_marker_ptr(opcode, data, size) } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn insert_timing_marker(_this: This, opcode: u8) {
    if crate::pix::enabled() {
        crate::pix::log_timing_marker("queue", opcode);
    }
}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Signal);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Signal);
    crate::framewaits::signalled(fence as usize, value);
    if !this.is_null() && crate::submitahead::busy() {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_call(move || {
            let _ = signal_now(queue as This, fence.as_this(), value);
        });
        return S_OK;
    }
    signal_now(this, fence, value)
}

fn signal_now(this: This, fence: This, value: u64) -> HRESULT {
    if hold(this, || Held::Signal(crate::fence::FenceRef::retain(fence), value)) {
        return S_OK;
    }
    if crate::host::late_signal(fence, value) {
        return S_OK;
    }
    let _ = this;
    crate::fence::signal(fence, value)
}
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Wait);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Wait);
    if !this.is_null() && crate::submitahead::busy() {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_call(move || wait_now(queue as This, fence.as_this(), value));
        return S_OK;
    }
    wait_now(this, fence, value);
    S_OK
}

fn wait_now(this: This, fence: This, value: u64) {
    if !this.is_null() {
        let now = crate::fence::value(fence);
        #[cfg(feature = "diagnostics")]
        {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(kind = queue(this).kind, now, value, "queues: a queue is told to wait for a fence");
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || format!("WAIT queue kind {} for fence {fence:?} value {value} (now {now})", queue(this).kind));
        let behind = {
            let mut held = lock(&queue(this).held);
            let behind = !held.is_empty() || now < value;
            if behind {
                held.push_back(Held::Wait(crate::fence::FenceRef::retain(fence), value));
            }
            behind
        };
        if behind {
            #[cfg(feature = "diagnostics")]
            {
                static SEEN: AtomicU64 = AtomicU64::new(0);
                if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                    tracing::debug!(
                        kind = queue(this).kind,
                        now,
                        value,
                        "queues: a queue waits for a fence not reached yet"
                    );
                }
            }
        }
        if behind {
            waiting_add(this as usize);
            release_held(false, Releaser::Queue);
        }
    }
    let _ = (this, value);
}
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    GpuTimestamp,
    SystemTimestamp,
    Mapped(usize),
    Answer(usize),
    Own(u64),
    Add(usize),
}

impl Written {
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        let own = || {
            unsafe { &*at.cast::<std::sync::atomic::AtomicU64>() }
        };
        match self {
            Written::Own(v) => {
                own().store(v, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            Written::Add(from) => {
                let n = unsafe { std::ptr::read_volatile(from as *const u64) };
                own().fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            _ => {}
        }
        let value = match self {
            Written::Value(v) => v,
            Written::GpuTimestamp => {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
                (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64
            }
            Written::SystemTimestamp => system_timestamp(),
            Written::Mapped(from) => unsafe { std::ptr::read_volatile(from as *const u64) },
            Written::Answer(from) => crate::query::landed(from),
            Written::Own(_) | Written::Add(_) => return,
        };
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::pieces::ours(at as usize, bytes, crate::pieces::Ours::BottomOfPipe);
        crate::heapfeed::layer_wrote(at as usize, bytes);
    }
}

fn system_timestamp() -> u64 {
    let mut count = 0;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
    count as u64
}

static FRAMES: AtomicU64 = AtomicU64::new(0);

static ON_PRESENT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

pub fn on_present(hook: fn()) {
    let _ = ON_PRESENT.set(hook);
}

pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

fn base_plane(planes: &[Plane]) -> usize {
    planes
        .iter()
        .position(|plane| {
            plane.colour_space == HDR10_COLOUR_SPACE
                && plane.count > 0
                && !plane.resources.is_null()
        })
        .unwrap_or(0)
}

extern "system" fn present(
    this: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    leila_tracy::title_thread_name("title: presents");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Present);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Present);
    crate::submitahead::drain(crate::submitahead::Drain::Present);
    #[cfg(feature = "diagnostics")]
    crate::copystat::present_begins();
    #[cfg(feature = "diagnostics")]
    crate::passrec::present_begins();
    release_held_at_present(this, crate::host::late());
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if cfg!(feature = "diagnostics") && frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        tracing::debug!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "present: draws and dispatches since the last line, and those run on the host"
        );
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::debug!(hits, misses, "shaders: from the cache and translated so far");
        }
    }
    crate::capture::frame_drew(frame, crate::draw::drawn());
    #[cfg(feature = "diagnostics")]
    if crate::capture::listed(frame) {
        crate::capture::dump_targets(frame);
    }
    let all: &[Plane] = if planes > 0 && !plane_parameters.is_null() {
        unsafe { std::slice::from_raw_parts(plane_parameters, planes as usize) }
    } else {
        &[]
    };
    let base = base_plane(all);
    if base != 0 {
        static ONCE: AtomicBool = AtomicBool::new(false);
        if !ONCE.swap(true, Ordering::Relaxed) {
            tracing::info!(
                base,
                planes,
                "present: the plane in the HDR10 colour space is the base, the others are laid over it (said once)"
            );
        }
    }
    if let Some(plane) = all.get(base)
        && plane.count > 0
        && !plane.resources.is_null()
        && let resource = unsafe { *plane.resources }
        && let Some(texture) = crate::resource::host_copy(resource)
        && let Some(host) = crate::host::host()
    {
        #[cfg(feature = "diagnostics")]
        if crate::capture::listed(frame) {
            tracing::debug!(frame, resource = ?resource, layouts = ?texture.layouts(), "present: a captured frame's picture");
        }
        let over: Vec<_> = all
            .iter()
            .enumerate()
            .filter(|&(i, plane)| i != base && plane.count > 0 && !plane.resources.is_null())
            .filter_map(|(_, plane)| crate::resource::host_copy(unsafe { *plane.resources }))
            .collect();
        let reflex = crate::reflex::present_begin();
        let shown = host.present(&texture, &over, frame);
        crate::reflex::present_end(reflex);
        #[cfg(feature = "diagnostics")]
        blinks(frame, resource, shown);
        #[cfg(not(feature = "diagnostics"))]
        let _ = shown;
    }
    #[cfg(feature = "diagnostics")]
    crate::passrec::presented(frame);
    if let Some(hook) = ON_PRESENT.get() {
        hook();
    }
    leila_tracy::frame_mark();
    S_OK
}
#[cfg(feature = "diagnostics")]
fn blinks(frame: u64, resource: This, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::debug!(
            frame,
            resource = ?resource,
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "present: a black frame after a frame that was not"
        );
        for d in draws {
            tracing::trace!("present: black frame {frame}, draw: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::debug!(frame, levels = ?crate::capture::recent_levels(), "present: levels six frames after the black frame");
    }
    *last = (black, drawn, last.2);
}

extern "system" fn suspend(_: This) -> HRESULT {
    crate::submitahead::drain(crate::submitahead::Drain::Release);
    crate::host::settle_for_suspend();
    S_OK
}

extern "system" fn resume(_: This) -> HRESULT {
    S_OK
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        unsafe { out.write(queue(this).desc) };
    }
}

const METHODS: [(usize, *const ()); 16] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()),
    (10, execute as *const ()),
    (11, set_marker as *const ()),
    (12, begin_event as *const ()),
    (13, end_event as *const ()),
    (14, signal as *const ()),
    (15, wait as *const ()),
    (16, timestamp_frequency as *const ()),
    (21, suspend as *const ()),
    (22, resume as *const ()),
    (26, desc as *const ()),
    (30, present as *const ()),
    (33, execute_x as *const ()),
    (32, signal2_x as *const ()),
];

const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

const NEWER_METHODS: [(usize, *const ()); 2] = [
    (14, insert_gpu_marker as *const ()),
    (15, insert_timing_marker as *const ()),
];

const fn queue_table(newer: bool) -> [*const (); 38] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 38>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

static FUNCTIONS: Table<38> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<38> = Table(queue_table(true));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_front_uses_up_no_try_and_an_open_cut_does() {
        let mut tries = EarlyTries::default();
        assert!(!tries.again(0));
        for ready in 1..20 {
            assert!(tries.again(ready));
            tries.note(ready, false);
            assert!(!tries.again(ready));
        }
        for ready in 20..20 + EARLY_TRIES {
            assert!(tries.again(ready));
            tries.note(ready, true);
        }
        assert!(!tries.again(100));
    }

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    const SRGB: u32 = 0;

    fn plane(colour_space: u32, resource: &This) -> Plane {
        Plane {
            token: 0,
            count: 1,
            resources: resource,
            _source: std::ptr::null(),
            _placement: std::ptr::null(),
            colour_space,
            _rest: [0; 7],
        }
    }

    #[test]
    fn the_first_plane_is_the_base_in_sdr() {
        let resource: This = std::ptr::null();
        assert_eq!(
            base_plane(&[plane(SRGB, &resource), plane(SRGB, &resource)]),
            0
        );
        assert_eq!(base_plane(&[plane(SRGB, &resource)]), 0);
    }

    #[test]
    fn the_hdr10_scene_is_the_base_when_the_interface_comes_first() {
        let resource: This = std::ptr::null();
        let planes = [plane(SRGB, &resource), plane(HDR10_COLOUR_SPACE, &resource)];
        assert_eq!(base_plane(&planes), 1);
    }

    #[test]
    fn an_hdr10_scene_given_first_stays_the_base() {
        let resource: This = std::ptr::null();
        let planes = [plane(HDR10_COLOUR_SPACE, &resource), plane(SRGB, &resource)];
        assert_eq!(base_plane(&planes), 0);
        assert_eq!(base_plane(&[plane(HDR10_COLOUR_SPACE, &resource)]), 0);
    }

    #[test]
    fn an_hdr10_plane_without_a_resource_is_not_the_base() {
        let resource: This = std::ptr::null();
        let mut empty = plane(HDR10_COLOUR_SPACE, &resource);
        empty.count = 0;
        assert_eq!(base_plane(&[plane(SRGB, &resource), empty]), 0);
        let mut unlisted = plane(HDR10_COLOUR_SPACE, &resource);
        unlisted.resources = std::ptr::null();
        assert_eq!(base_plane(&[plane(SRGB, &resource), unlisted]), 0);
    }

    #[test]
    fn no_plane_gives_the_first() {
        assert_eq!(base_plane(&[]), 0);
    }

    #[test]
    fn suspend_and_resume_are_in_the_newer_table() {
        let newer = queue_table(true);
        assert_eq!(newer[0xb8 / 8], suspend as *const ());
        assert_eq!(newer[0xc0 / 8], resume as *const ());
        assert_eq!(resume(std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn old_and_newer_queue_marker_slots_match_title_layout() {
        let older = queue_table(false);
        assert_eq!(older[11], set_marker as *const ());
        assert_eq!(older[12], begin_event as *const ());
        assert_eq!(older[13], end_event as *const ());
        assert_eq!(older[14], signal as *const ());
        assert_eq!(older[15], wait as *const ());

        let newer = queue_table(true);
        assert_eq!(newer[11], set_marker as *const ());
        assert_eq!(newer[12], begin_event as *const ());
        assert_eq!(newer[13], end_event as *const ());
        assert_eq!(newer[14], insert_gpu_marker as *const ());
        assert_eq!(newer[15], insert_timing_marker as *const ());
        assert_eq!(newer[16], signal as *const ());
        assert_eq!(newer[17], wait as *const ());
    }

    #[test]
    fn two_same_kind_queues_interleave_pix_begin_end_and_drop_safely() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        let mut q2 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        assert_eq!(q1.kind, 0);
        assert_eq!(q2.kind, 0);
        assert_eq!(
            crate::queues::for_kind(q1.kind),
            crate::queues::for_kind(q2.kind)
        );
        assert_ne!(q1.pix_owner, q2.pix_owner);

        let mut stack = crate::pix::QueueEventStack::default();
        let emitted: std::cell::RefCell<Vec<&'static str>> = std::cell::RefCell::new(Vec::new());
        let on_begin = |n: &str| {
            emitted.borrow_mut().push(match n {
                "Frame" => "B:Frame",
                "Compute" => "B:Compute",
                "Shadows" => "B:Shadows",
                _ => unreachable!(),
            });
        };
        let on_end = || emitted.borrow_mut().push("E");

        q1.record_pix_begin(|owner| stack.begin(owner, "Frame", on_begin));
        q2.record_pix_begin(|owner| stack.begin(owner, "Compute", on_begin));
        q1.record_pix_begin(|owner| stack.begin(owner, "Shadows", on_begin));
        assert!(q1.pix_active.load(Ordering::Acquire));
        assert!(q2.pix_active.load(Ordering::Acquire));

        q2.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(
            *emitted.borrow(),
            vec!["B:Frame", "B:Compute", "B:Shadows", "E", "E", "B:Shadows"]
        );
        assert_eq!(stack.depth(), 2);

        q2.record_pix_begin(|owner| stack.begin(owner, "Compute", on_begin));
        assert_eq!(stack.depth(), 3);
        let mut closed_q1 = 0;
        q1.drop_pix_owner(|owner, _| {
            closed_q1 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q1, 2);
        assert_eq!(stack.depth(), 1);

        let mut closed_q2 = 0;
        q2.drop_pix_owner(|owner, _| {
            closed_q2 = stack.drop_owner(
                owner,
                |_| unreachable!("no remaining scopes after q2 drops"),
                on_end,
            );
        });
        assert_eq!(closed_q2, 1);
        assert_eq!(stack.depth(), 0);

        let log = emitted.borrow();
        let begins = log.iter().filter(|op| op.starts_with("B:")).count();
        let ends = log.iter().filter(|op| **op == "E").count();
        assert_eq!(begins, ends);
    }

    #[test]
    fn same_kind_queues_track_overflow_begin_end_and_drop_without_corrupting_peer_scopes() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        let mut q2 = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(false),
        };
        assert_eq!(q1.kind, 0);
        assert_eq!(q2.kind, 0);
        assert_eq!(
            crate::queues::for_kind(q1.kind),
            crate::queues::for_kind(q2.kind)
        );
        assert_ne!(q1.pix_owner, q2.pix_owner);

        let mut stack = crate::pix::QueueEventStack::default();
        let host_begins = std::cell::Cell::new(0usize);
        let host_ends = std::cell::Cell::new(0usize);
        let on_begin = |_: &str| host_begins.set(host_begins.get() + 1);
        let on_end = || host_ends.set(host_ends.get() + 1);

        for i in 0..crate::pix::MAX_QUEUE_EVENT_DEPTH {
            let name = format!("q1-{i}");
            q1.record_pix_begin(|owner| {
                let out = stack.begin(owner, &name, on_begin);
                assert_eq!(out, crate::pix::BeginOutcome::Pushed);
                out
            });
        }
        assert!(q1.pix_active.load(Ordering::Acquire));
        assert!(!q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), 0);

        q1.record_pix_begin(|owner| {
            let out = stack.begin(owner, "q1-overflow", on_begin);
            assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
            out
        });
        assert_eq!(stack.overflow_count(q1.pix_owner), 1);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        q1.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(stack.overflow_count(q1.pix_owner), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        q2.record_pix_begin(|owner| {
            let out = stack.begin(owner, "q2-overflow-1", on_begin);
            assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
            out
        });
        assert!(q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.overflow_count(q2.pix_owner), 1);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);

        q2.record_pix_end(|owner| {
            assert!(stack.end(owner, on_begin, on_end));
        });
        assert_eq!(stack.overflow_count(q2.pix_owner), 0);
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        for _ in 0..2 {
            q2.record_pix_begin(|owner| {
                let out = stack.begin(owner, "q2-overflow-leaked", on_begin);
                assert_eq!(out, crate::pix::BeginOutcome::Overflowed);
                out
            });
        }
        assert_eq!(stack.overflow_count(q2.pix_owner), 2);
        let mut closed_q2 = usize::MAX;
        q2.drop_pix_owner(|owner, _| {
            closed_q2 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q2, 0);
        assert!(!q2.pix_active.load(Ordering::Acquire));
        assert_eq!(stack.overflow_count(q2.pix_owner), 0);
        assert_eq!(stack.overflow_owners(), 0);
        assert_eq!(stack.depth(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.top(), Some((q1.pix_owner, "q1-1023")));
        assert_eq!(host_ends.get(), 0);

        let mut closed_q1 = 0;
        q1.drop_pix_owner(|owner, _| {
            closed_q1 = stack.drop_owner(owner, on_begin, on_end);
        });
        assert_eq!(closed_q1, crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(stack.depth(), 0);
        assert_eq!(host_begins.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
        assert_eq!(host_ends.get(), crate::pix::MAX_QUEUE_EVENT_DEPTH);
    }

    #[test]
    fn dropping_pix_active_queue_without_host_never_initializes_d3d12() {
        let empty: std::sync::OnceLock<Option<crate::host::Host>> = std::sync::OnceLock::new();
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q = Queue {
            object: Object::new(&FUNCTIONS),
            kind: desc.kind,
            desc,
            held: Default::default(),
            pix_owner: next_pix_owner(),
            pix_active: AtomicBool::new(true),
        };
        q.drop_pix_with_cell(&empty);
        assert!(empty.get().is_none());
        assert!(!q.pix_active.load(std::sync::atomic::Ordering::Relaxed));
        drop(q);
    }

    #[test]
    fn held_pix_drains_in_strict_order_behind_fence_waits_and_signals() {
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use crate::pix::{DecodedMarker, EventKind, MarkerColor};

        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release_com = |obj: This| {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj);
        };

        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q: This = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q),
            S_OK
        );
        let gate1 = make_fence(0);
        let gate2 = make_fence(0);
        let progress = make_fence(0);

        let mk = |kind: EventKind, name: &str| DecodedMarker {
            kind,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        };

        assert_eq!(wait(q, gate1, 1), S_OK);
        apply_pix_marker_with(q, mk(EventKind::BeginEvent, "Frame"), true, |_, _| {
            panic!("must be held behind gate1");
        });
        assert_eq!(signal(q, progress, 10), S_OK);
        apply_pix_marker_with(q, mk(EventKind::SetMarker, "AfterTen"), true, |_, _| {
            panic!("must be held behind gate1");
        });
        assert_eq!(wait(q, gate2, 2), S_OK);
        apply_pix_marker_with(q, DecodedMarker::end_event(), true, |_, _| {
            panic!("must be held behind gate2");
        });
        assert_eq!(signal(q, progress, 20), S_OK);

        let mut drained: Vec<(PixOp, u64)> = Vec::new();
        {
            let mut guard = releasing(Releaser::Fence);

            drain_held_with(Passing::None, &mut guard, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
            assert!(drained.is_empty());
            assert_eq!(crate::fence::value(progress), 0);

            crate::fence::set(gate1, 1);
            drain_held_with(Passing::None, &mut guard, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
            assert_eq!(
                drained,
                vec![
                    (PixOp::BeginEvent("Frame".to_owned()), 0),
                    (PixOp::SetMarker("AfterTen".to_owned()), 10),
                ]
            );
            assert_eq!(crate::fence::value(progress), 10);

            crate::fence::set(gate2, 2);
            drain_held_with(Passing::None, &mut guard, |_, op| {
                drained.push((op, crate::fence::value(progress)));
            });
        }

        assert_eq!(
            drained,
            vec![
                (PixOp::BeginEvent("Frame".to_owned()), 0),
                (PixOp::SetMarker("AfterTen".to_owned()), 10),
                (PixOp::EndEvent, 10),
            ]
        );
        assert_eq!(crate::fence::value(progress), 20);
        assert!(!lock(&WAITING).contains(&(q as usize)));

        release_com(q);
        release_com(gate1);
        release_com(gate2);
        release_com(progress);
    }

    #[test]
    fn queued_wait_and_signal_retain_fence_until_drained_or_queue_released() {
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let make_queue = || -> This {
            let desc = QueueDesc {
                kind: 0,
                priority: 0,
                flags: 0,
                nodes: 0,
            };
            let mut q: This = std::ptr::null();
            assert_eq!(
                create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q),
                S_OK
            );
            q
        };
        let release_com = |obj: This| -> u32 {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj)
        };
        let refs = |obj: This| -> u32 {
            object::add_ref(obj);
            release_com(obj)
        };

        let (q, gate, signalled) = (make_queue(), make_fence(0), make_fence(0));
        assert_eq!(refs(gate), 1);
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2, "held wait must retain its fence");
        assert_eq!(signal(q, signalled, 3), S_OK);
        assert_eq!(refs(signalled), 2, "held signal must retain its fence");

        assert_eq!(release_com(gate), 1);
        assert_eq!(crate::fence::value(gate), 0);

        crate::fence::set(gate, 1);
        {
            let mut guard = releasing(Releaser::Fence);
            drain_held_with(Passing::None, &mut guard, |_, _| {});
        }
        assert_eq!(crate::fence::value(signalled), 3);
        assert_eq!(refs(signalled), 1, "drained signal must drop its fence reference");
        assert!(lock(&queue(q).held).is_empty());
        assert_eq!(release_com(signalled), 0);
        assert_eq!(release_com(q), 0);

        let (q, gate) = (make_queue(), make_fence(0));
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2);
        assert_eq!(release_com(q), 0);
        assert_eq!(refs(gate), 1, "releasing the queue must drop held fence references");
        assert_eq!(release_com(gate), 0);
    }

    #[test]
    #[ignore = "requires a D3D12 adapter"]
    fn suspend_returns_once_the_flights_in_the_air_have_landed() {
        use std::time::{Duration, Instant};
        const LANDING: Duration = Duration::from_millis(150);
        crate::host::host().expect("a D3D12 device");
        assert!(crate::host::late(), "flights are settled only with late submission (LEILA_GPU_TIMING unset)");
        crate::host::set_line_landing(true);
        let landed = std::thread::spawn(|| {
            std::thread::sleep(LANDING);
            crate::host::set_line_landing(false);
        });
        let asked = Instant::now();
        assert_eq!(suspend(std::ptr::null_mut()), S_OK);
        assert!(asked.elapsed() >= LANDING, "suspend returned while a flight was still landing");
        landed.join().unwrap();
        let asked = Instant::now();
        assert_eq!(suspend(std::ptr::null_mut()), S_OK);
        assert!(asked.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn passing_forces_only_the_presenting_queue_when_scoped() {
        assert!(!Passing::None.forces(7));
        assert!(Passing::All.forces(7));
        assert!(Passing::All.forces(8));
        assert!(Passing::Only(7).forces(7));
        assert!(!Passing::Only(7).forces(8));
    }

    #[test]
    fn a_scoped_present_forces_only_its_own_queue_past_an_unmet_wait() {
        let _test_guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use crate::pix::{DecodedMarker, EventKind, MarkerColor};
        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(
                    std::ptr::null(),
                    initial,
                    0,
                    &crate::fence::FENCE_IIDS[0],
                    &mut out,
                ),
                S_OK
            );
            out
        };
        let release_com = |obj: This| {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj);
        };
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q1: This = std::ptr::null();
        let mut q2: This = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q1),
            S_OK
        );
        assert_eq!(
            create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q2),
            S_OK
        );
        let gate1 = make_fence(0);
        let gate2 = make_fence(0);
        assert_eq!(wait(q1, gate1, 1), S_OK);
        assert_eq!(wait(q2, gate2, 1), S_OK);
        let mk = |name: &str| DecodedMarker {
            kind: EventKind::BeginEvent,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        };
        apply_pix_marker_with(q1, mk("Q1"), true, |_, _| panic!("held behind Q1's gate"));
        apply_pix_marker_with(q2, mk("Q2"), true, |_, _| panic!("held behind Q2's gate"));

        crate::fence::set(gate1, 1);
        let mut drained = Vec::new();
        {
            let mut guard = releasing(Releaser::Present);
            drain_held_with(Passing::Only(q1 as usize), &mut guard, |_, op| drained.push(op));
        }
        assert_eq!(drained, vec![PixOp::BeginEvent("Q1".to_owned())]);
        assert!(lock(&queue(q2).held).iter().any(|h| matches!(h, Held::Pix(_))));

        let mut drained2 = Vec::new();
        {
            let mut guard = releasing(Releaser::Present);
            drain_held_with(Passing::All, &mut guard, |_, op| drained2.push(op));
        }
        assert_eq!(drained2, vec![PixOp::BeginEvent("Q2".to_owned())]);

        release_com(q1);
        release_com(q2);
        release_com(gate1);
        release_com(gate2);
    }

    #[test]
    fn poll_with_yield_observes_immediate_delayed_and_cancelled_gates() {
        let mut checks = 0usize;
        assert!(poll_with_yield(
            || {
                checks += 1;
                true
            },
            || true,
            VALUE_YIELD_BUDGET,
        ));
        assert_eq!(checks, 1);

        assert!(!poll_with_yield(|| false, || false, std::time::Duration::from_secs(1)));

        let mut zero_checks = 0usize;
        assert!(!poll_with_yield(
            || {
                zero_checks += 1;
                false
            },
            || true,
            std::time::Duration::ZERO,
        ));
        assert_eq!(zero_checks, 1);

        let gate = AtomicU64::new(0);
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            s.spawn(|| {
                ready.wait();
                let target = std::time::Instant::now() + std::time::Duration::from_micros(50);
                while std::time::Instant::now() < target {
                    std::hint::spin_loop();
                }
                gate.store(1, Ordering::Release);
            });
            ready.wait();
            assert!(poll_with_yield(
                || gate.load(Ordering::Acquire) == 1,
                || true,
                std::time::Duration::from_millis(50),
            ));
        });
    }

    #[test]
    fn waiting_nonempty_tracks_add_remove_and_empty_fast_path() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut w = lock(&WAITING);
            w.clear();
            WAITING_NONEMPTY.store(false, Ordering::SeqCst);
        }
        assert!(!WAITING_NONEMPTY.load(Ordering::SeqCst));

        {
            let _hold_releasing = lock(&RELEASING);
            let _hold_waiting = lock(&WAITING);
            release_held(false, Releaser::Queue);
            release_held(true, Releaser::Present);
            release_held_at_present(std::ptr::null_mut(), true);
            assert!(!any_value_wait_met());
        }

        waiting_add(0x1000);
        waiting_add(0x1000);
        waiting_add(0x2000);
        assert!(WAITING_NONEMPTY.load(Ordering::SeqCst));
        assert_eq!(lock(&WAITING).as_slice(), &[0x1000, 0x2000]);

        waiting_remove(0x1000);
        assert!(WAITING_NONEMPTY.load(Ordering::SeqCst));
        assert_eq!(lock(&WAITING).as_slice(), &[0x2000]);

        waiting_remove(0x2000);
        assert!(!WAITING_NONEMPTY.load(Ordering::SeqCst));
        assert!(lock(&WAITING).is_empty());
    }

    #[test]
    fn held_vecdeque_preserves_fifo_wait_and_signal_order() {
        let mut fence: This = std::ptr::null();
        assert_eq!(
            crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence),
            S_OK
        );
        let mut held: VecDeque<Held> = VecDeque::new();
        for i in 0..32u64 {
            held.push_back(Held::Wait(crate::fence::FenceRef::retain(fence), i));
            held.push_back(Held::Signal(crate::fence::FenceRef::retain(fence), i + 100));
        }
        assert_eq!(held.len(), 64);
        for i in 0..32u64 {
            match held.pop_front() {
                Some(Held::Wait(f, v)) => {
                    assert_eq!(f.as_this(), fence);
                    assert_eq!(v, i);
                }
                _ => panic!("expected Wait at index {i}"),
            }
            match held.pop_front() {
                Some(Held::Signal(f, v)) => {
                    assert_eq!(f.as_this(), fence);
                    assert_eq!(v, i + 100);
                }
                _ => panic!("expected Signal at index {i}"),
            }
        }
        assert!(held.is_empty());
        let release_com = |obj: This| {
            let rel: extern "system" fn(This) -> u32 =
                unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj)
        };
        assert_eq!(release_com(fence), 0);
    }
}
