#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::{Arc, Mutex};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

#[cfg(windows)]
mod behind;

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

#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
    #[cfg(windows)]
    held: Arc<QueueLine>,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

#[cfg(windows)]
enum Held {
    Wait(crate::fence::FenceRef, u64),
    Value(crate::list::ValueWait),
    Run(Vec<crate::list::Detached>, Vec<usize>),
    Signal(crate::fence::FenceRef, u64),
}

#[cfg(windows)]
unsafe impl Send for Held {}

#[cfg(windows)]
#[derive(Default)]
struct QueueLine {
    commands: Mutex<Vec<Held>>,
    retired: AtomicBool,
}

#[cfg(windows)]
static WAITING: Mutex<Vec<(usize, Arc<QueueLine>)>> = Mutex::new(Vec::new());

#[cfg(windows)]
fn register(this: This) {
    let line = &queue(this).held;
    let mut waiting = lock(&WAITING);
    if !waiting.iter().any(|(_, other)| Arc::ptr_eq(other, line)) {
        waiting.push((this as usize, line.clone()));
    }
}

#[cfg(windows)]
fn unregister(line: &Arc<QueueLine>) {
    lock(&WAITING).retain(|(_, other)| !Arc::ptr_eq(other, line));
}

#[cfg(windows)]
impl Drop for Queue {
    fn drop(&mut self) {
        self.held.retired.store(true, Ordering::Release);
        unregister(&self.held);
    }
}

#[cfg(windows)]
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
fn waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUEUE_WAIT").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
fn split() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_SPLIT_WAITS").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
pub(crate) fn cuts() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    waits() && split() && *ON.get_or_init(|| std::env::var_os("LEILA_CUT_WAITS").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
fn forces() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_WAIT_FORCE").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
fn submit_cut(this: This, lists: &[This]) {
    let Some(host) = crate::host::host() else {
        return;
    };
    let first = if lock(&queue(this).held.commands).is_empty() {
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
            .map(|&l| match crate::list::host_list(l) {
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
        let (taken, order) = crate::list::detach(&lists[..first]);
        crate::host::two_queues::for_title(Some(queue(this).kind), 0, || host.execute_late(taken, order));
    } else if first > 0 {
        let now: Vec<_> = lists[..first]
            .iter()
            .filter_map(|&l| crate::list::host_list(l))
            .collect();
        host.execute(&now);
        crate::list::tables_done(&lists[..first]);
    }
    if first < lists.len() {
        let parts = crate::list::detach_parts(&lists[first..]);
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::info!(
                kind = queue(this).kind,
                lists = lists.len(),
                run_at_once = first,
                parts = parts.len(),
                waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                "a submission is given to its queue part by part (its lists wait for memory values)"
            );
        }
        {
            let mut held = lock(&queue(this).held.commands);
            for (waits, taken, order) in parts {
                held.extend(waits.into_iter().map(Held::Value));
                held.push(Held::Run(taken, order));
            }
        }
        register(this);
    }
    release_held(false);
}

#[cfg(windows)]
fn submit_split(this: This, lists: &[This]) {
    let Some(host) = crate::host::host() else {
        return;
    };
    let by = crate::list::waits_by_list(lists);
    let cut = if lock(&queue(this).held.commands).is_empty() {
        (0..lists.len())
            .find(|&i| by[i].iter().any(|w| !w.met()))
            .unwrap_or(lists.len())
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} held {} lists {named:?} (the first {cut} run at once)",
            Some(queue(this).kind),
            cut < lists.len()
        )
    });
    if cut > 0 {
        let now: Vec<_> = lists[..cut]
            .iter()
            .filter_map(|&l| crate::list::host_list(l))
            .collect();
        host.execute(&now);
        crate::list::tables_done(&lists[..cut]);
    }
    if cut < lists.len() {
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::info!(
                kind = queue(this).kind,
                lists = lists.len(),
                run_at_once = cut,
                waits = ?by[cut],
                "lists of a submission are held for a memory value"
            );
        }
        let rest = &lists[cut..];
        let twice = rest.iter().enumerate().any(|(i, l)| rest[..i].contains(l));
        let mut pieces: Vec<Held> = Vec::new();
        let mut from = cut;
        while from < lists.len() {
            let to = if twice {
                lists.len()
            } else {
                (from + 1..lists.len())
                    .find(|&i| !by[i].is_empty())
                    .unwrap_or(lists.len())
            };
            let waits: Vec<crate::list::ValueWait> = by[from..to].concat();
            pieces.extend(waits.into_iter().map(Held::Value));
            let (taken, order) = crate::list::detach(&lists[from..to]);
            pieces.push(Held::Run(taken, order));
            from = to;
        }
        lock(&queue(this).held.commands).extend(pieces);
        register(this);
    }
    release_held(false);
}

#[cfg(windows)]
fn hold(this: This, what: impl FnOnce() -> Held) -> bool {
    if this.is_null() {
        return false;
    }
    let mut held = lock(&queue(this).held.commands);
    if held.is_empty() {
        return false;
    }
    held.push(what());
    true
}

#[cfg(windows)]
pub(crate) fn release_held(all: bool) {
    release_where(&|_| all);
}

#[cfg(windows)]
static PROGRESS: std::sync::Mutex<Option<std::collections::HashMap<usize, u64>>> = std::sync::Mutex::new(None);
#[cfg(windows)]
static AT_PRESENT: std::sync::Mutex<Option<std::collections::HashMap<usize, u64>>> = std::sync::Mutex::new(None);

#[cfg(windows)]
fn progress(q: usize) -> u64 {
    lock(&PROGRESS).as_ref().and_then(|p| p.get(&q).copied()).unwrap_or(0)
}

#[cfg(windows)]
fn release_at_present(this: This) {
    if !forces() {
        return;
    }
    let presenting = !this.is_null() && !lock(&queue(this).held.commands).is_empty();
    if presenting {
        release_held(true);
    } else {
        let before = lock(&AT_PRESENT).take().unwrap_or_default();
        let waiting: Vec<usize> = lock(&WAITING).iter().map(|(q, _)| *q).collect();
        let stuck = stuck_since(&before, &waiting, progress);
        if !stuck.is_empty() {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::info!(
                    queues = stuck.len(),
                    "a present runs what queues held since the present before (their waits were not met)"
                );
            }
            release_where(&|q| stuck.contains(&q));
        }
    }
    let now = lock(&WAITING).iter().map(|&(q, _)| (q, progress(q))).collect();
    *lock(&AT_PRESENT) = Some(now);
}

fn stuck_since(
    before: &std::collections::HashMap<usize, u64>,
    waiting: &[usize],
    progress: impl Fn(usize) -> u64,
) -> Vec<usize> {
    waiting.iter().copied().filter(|&q| before.get(&q) == Some(&progress(q))).collect()
}

#[cfg(windows)]
fn release_where(force: &dyn Fn(usize) -> bool) {
    if behind::on() {
        behind::wake();
        return;
    }
    static RELEASING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if lock(&WAITING).is_empty() {
        return;
    }
    let _looking = crate::timeline::span("looking at what queues hold");
    let _one = lock(&RELEASING);
    loop {
        let queues = lock(&WAITING).clone();
        let mut moved = false;
        for (q, line) in queues {
            let all = force(q);
            let mut held = lock(&line.commands);
            while !line.retired.load(Ordering::Acquire) {
                match held.first() {
                    None => break,
                    Some(Held::Wait(fence, value))
                        if !all && crate::fence::completed(fence.as_this()) < *value =>
                    {
                        break;
                    }
                    Some(Held::Value(wait)) if !all && !value_met(wait) => break,
                    Some(_) => {}
                }
                *lock(&PROGRESS).get_or_insert_with(Default::default).entry(q).or_default() += 1;
                match held.remove(0) {
                    Held::Wait(..) => {}
                    Held::Value(wait) => {
                        if all && !value_met(&wait) {
                            static SEEN: AtomicU64 = AtomicU64::new(0);
                            if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
                                tracing::warn!(
                                    queue = format_args!("{q:#x}"),
                                    ?wait,
                                    "a wait for a memory value was not met at a present: the queue runs on"
                                );
                            }
                        }
                    }
                    Held::Run(lists, order) => {
                        #[cfg(feature = "diagnostics")]
                        crate::capture::op(q, || {
                            format!(
                                "RUN held submission of {} lists (forced {all})",
                                order.len()
                            )
                        });
                        #[cfg(feature = "diagnostics")]
                        {
                            let waits = held.iter().take_while(|h| matches!(h, Held::Value(_))).count();
                            if waits > 0
                                && matches!(held.get(waits), Some(Held::Run(..)))
                                && held[..waits].iter().all(|h| matches!(h, Held::Value(w) if w.met()))
                            {
                                crate::copystat::add(crate::copystat::C::PartsTogether, 1);
                            }
                        }
                        if crate::host::late()
                            && let Some(host) = crate::host::host()
                        {
                            crate::host::two_queues::for_title(kind_of(q), 0, || host.execute_late(lists, order));
                        } else {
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
                        if all {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::Forced, 1);
                            static ONCE: AtomicBool = AtomicBool::new(false);
                            if !ONCE.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "a queue still held a submission at a present: its fence was not reached"
                                );
                            }
                        }
                    }
                    Held::Signal(fence, value) => {
                        if !crate::host::late_signal(fence.as_this(), value) {
                            crate::fence::set(fence.as_this(), value);
                        }
                    }
                }
                moved = true;
            }
            if held.is_empty() {
                unregister(&line);
            }
        }
        if !moved {
            break;
        }
    }
}

#[cfg(windows)]
fn line_force() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LINE_FORCE").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
pub(crate) fn force_held() {
    if behind::on() {
        if line_force() {
            behind::force();
        } else {
            behind::wake();
        }
    } else if forces() {
        release_held(true);
    }
}

#[cfg(windows)]
pub(crate) fn before_sync() {
    if behind::on() {
        behind::drain();
    }
}

#[cfg(windows)]
pub(crate) fn line_on() -> bool {
    behind::on()
}

#[cfg(windows)]
pub(crate) fn line_moved() {
    behind::wake();
}

#[cfg(windows)]
pub(crate) fn no_drain_here() {
    behind::no_drain_here();
}

#[cfg(windows)]
pub(crate) fn waiting_ranges(after: u64, most: usize) -> Vec<(u64, Vec<(usize, usize)>)> {
    behind::waiting_ranges(after, most)
}

#[cfg(windows)]
pub(crate) fn queued() -> u64 {
    behind::queued()
}

#[cfg(windows)]
pub(crate) fn behind_line(frames: f64) {
    census_line(frames);
    if behind::on() {
        crate::list::thin::line(frames);
        behind::line(frames);
    }
}

fn census() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_QUEUE_CENSUS").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
static CENSUS: std::sync::Mutex<Vec<(usize, u32, u64, u64)>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
fn count_submission(this: This, lists: u32) {
    let mut rows = lock(&CENSUS);
    let at = this as usize;
    match rows.iter_mut().find(|r| r.0 == at) {
        Some(row) => {
            row.2 += 1;
            row.3 += u64::from(lists);
        }
        None => rows.push((at, queue(this).kind, 1, u64::from(lists))),
    }
}

fn kind_name(kind: u32) -> String {
    match kind {
        0 => "direct".into(),
        2 => "compute".into(),
        3 => "copy".into(),
        k => format!("kind {k}"),
    }
}

#[cfg(windows)]
fn census_line(frames: f64) {
    if !census() {
        return;
    }
    let mut rows = lock(&CENSUS);
    let each: Vec<String> = rows
        .iter_mut()
        .enumerate()
        .map(|(i, r)| {
            let (submissions, lists) = (std::mem::take(&mut r.2), std::mem::take(&mut r.3));
            format!(
                "{} {i} {:.1} submissions {:.1} lists",
                kind_name(r.1),
                submissions as f64 / frames,
                lists as f64 / frames
            )
        })
        .collect();
    tracing::info!("the title's queues per frame (LEILA_QUEUE_CENSUS=1): {}", each.join(", "));
}

#[cfg(windows)]
fn value_met(wait: &crate::list::ValueWait) -> bool {
    wait.met() || (crate::host::late() && crate::host::late_met(wait))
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
    tracing::debug!(?desc, "command queue");
    #[cfg(windows)]
    let kind = desc.kind;
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
        #[cfg(windows)]
        held: Default::default(),
    });
    let made = object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out);
    #[cfg(windows)]
    if made == S_OK
        && let Some(&queue_at) = unsafe { out.as_ref() }
    {
        let mut kinds = lock(&KINDS);
        kinds.retain(|k| k.0 != queue_at as usize);
        kinds.push((queue_at as usize, kind));
    }
    made
}

#[cfg(windows)]
static KINDS: std::sync::Mutex<Vec<(usize, u32)>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
pub(crate) fn kind_of(queue: usize) -> Option<u32> {
    lock(&KINDS).iter().find(|k| k.0 == queue).map(|k| k.1)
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
    if census() {
        tracing::info!(kind = %kind_name(x.kind), engine_or_pipe = x.engine_or_pipe, queue = x.queue, flags = x.flags, "the title makes a queue (all run on our one direct queue)");
    } else {
        tracing::debug!(desc = ?x, "console command queue");
    }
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
    let left = object::release_boxed::<Queue>(this);
    #[cfg(windows)]
    if left == 0 {
        lock(&KINDS).retain(|k| k.0 != this as usize);
    }
    left
}

extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _called = crate::timeline::span("the title's ExecuteCommandLists");
    #[cfg(windows)]
    if census() && !this.is_null() {
        count_submission(this, count);
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::title_thread();
    #[cfg(windows)]
    if let Some(host) = crate::host::host() {
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        crate::list::check_put(lists, "ExecuteCommandLists");
        crate::heap_twin::title_submits(lists);
        if behind::on() && !this.is_null() {
            behind::submit(this, lists);
            return;
        }
        if cuts() && !this.is_null() {
            submit_cut(this, lists);
            return;
        }
        if waits() && split() && !this.is_null() {
            submit_split(this, lists);
            return;
        }
        if waits() && !this.is_null() {
            let unmet = crate::list::unmet_waits(lists);
            if !unmet.is_empty() {
                static SEEN: AtomicU64 = AtomicU64::new(0);
                if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                    tracing::info!(kind = queue(this).kind, ?unmet, "a submission is held for a memory value");
                }
                lock(&queue(this).held.commands).extend(unmet.into_iter().map(Held::Value));
                register(this);
            }
        }
        let kept = hold(this, || {
            let (taken, order) = crate::list::detach(lists);
            Held::Run(taken, order)
        });
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let kind = (!this.is_null()).then(|| queue(this).kind);
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list(l) {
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
            .filter_map(|&l| crate::list::host_list(l))
            .collect();
        host.execute(&host_lists);
        crate::list::tables_done(lists);
        release_held(false);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "command lists submitted; no host GPU runs them");
    }
}

#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
}
#[cfg(windows)]
#[repr(C)]
struct RetailPlane {
    prefix: Plane,
    source_rects: *const (),
    destination: *const (),
    color_space: u32,
    options: [u32; 7],
}
#[cfg(windows)]
const _: () = assert!(size_of::<RetailPlane>() == 72);

#[cfg(windows)]
fn placement(parameters: *const Plane, index: usize, texture: This) -> crate::compose::Placement {
    let mut whole = crate::compose::Placement::WHOLE;
    let at = parameters.cast::<RetailPlane>().wrapping_add(index).cast::<u8>();
    let mut bytes = [0; size_of::<RetailPlane>()];
    if parameters.is_null() || !crate::host::read_into(at, &mut bytes) {
        return whole;
    }
    let plane = unsafe { bytes.as_ptr().cast::<RetailPlane>().read_unaligned() };
    let size = crate::resource::host_resource(texture).map(|t| {
        let d = unsafe { t.GetDesc() };
        (d.Width, d.Height)
    });
    if !plane.source_rects.is_null()
        && let Some((width, height)) = size
    {
        let mut rect = [0; 16];
        if crate::host::read_into(plane.source_rects.cast(), &mut rect) {
            let r: [i32; 4] = std::array::from_fn(|i| i32::from_ne_bytes(rect[i * 4..i * 4 + 4].try_into().unwrap()));
            whole.source = source_rect(r, width, height);
        }
    }
    if !plane.destination.is_null() {
        let mut rect = [0; 16];
        if crate::host::read_into(plane.destination.cast(), &mut rect) {
            let r: [f32; 4] = std::array::from_fn(|i| f32::from_ne_bytes(rect[i * 4..i * 4 + 4].try_into().unwrap()));
            whole.dest = dest_rect(r);
        }
    }
    whole
}

fn source_rect([l, t, r, b]: [i32; 4], width: u64, height: u32) -> Option<[i32; 4]> {
    let inside = 0 <= l && l < r && i64::from(r) <= width as i64 && 0 <= t && t < b && b as u32 <= height;
    inside.then_some([l, t, r, b])
}

fn dest_rect([l, t, r, b]: [f32; 4]) -> Option<[f32; 4]> {
    let unit = |v: f32| (0.0..=1.0).contains(&v);
    let inside = [l, t, r, b].into_iter().all(unit) && l < r && t < b;
    inside.then_some([l, t, r, b])
}

#[cfg(windows)]
fn plane_color_space(parameters: *const Plane, index: usize) -> Option<u32> {
    if parameters.is_null() {
        return None;
    }
    let at = parameters
        .cast::<RetailPlane>()
        .wrapping_add(index)
        .cast::<u8>()
        .wrapping_add(std::mem::offset_of!(RetailPlane, color_space));
    let mut bytes = [0; size_of::<u32>()];
    crate::host::read_into(at, &mut bytes).then(|| u32::from_ne_bytes(bytes))
}

#[cfg(windows)]
fn plane_order(parameters: *const Plane, planes: u32) -> [usize; 2] {
    if planes < 2 {
        return [0, 1];
    }
    let spaces = [plane_color_space(parameters, 0), plane_color_space(parameters, 1)];
    static LAST: std::sync::Mutex<Option<[Option<u32>; 2]>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last != Some(spaces) {
        *last = Some(spaces);
        tracing::info!(?spaces, "the colour spaces of the title's present planes");
    }
    let hdr = |c: Option<u32>| matches!(c, Some(12 | 1));
    if hdr(spaces[1]) && !hdr(spaces[0]) { [1, 0] } else { [0, 1] }
}

#[cfg(windows)]
fn plane_resource(parameters: *const Plane, index: usize) -> Option<This> {
    let second = parameters.cast::<RetailPlane>().wrapping_add(index).cast::<u8>();
    let mut prefix = [0; size_of::<Plane>()];
    if !crate::host::read_into(second, &mut prefix) {
        return None;
    }
    let plane = unsafe { prefix.as_ptr().cast::<Plane>().read_unaligned() };
    let mut pointer = [0; size_of::<This>()];
    if plane.count == 0
        || plane.resources.is_null()
        || !crate::host::read_into(plane.resources.cast(), &mut pointer)
    {
        return None;
    }
    let resource = usize::from_ne_bytes(pointer) as This;
    crate::resource::is_resource(resource).then_some(resource)
}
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
extern "system" fn marker(_: This) {}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's queue Signal");
    #[cfg(windows)]
    if behind::on() && !this.is_null() {
        behind::signal(this, fence, value);
        return S_OK;
    }
    #[cfg(windows)]
    if hold(this, || Held::Signal(crate::fence::FenceRef::retain(fence), value)) {
        return S_OK;
    }
    #[cfg(windows)]
    if crate::host::late_signal(fence, value) {
        return S_OK;
    }
    let _ = this;
    crate::fence::signal(fence, value)
}

extern "system" fn wait_x(this: This, fence: This, value: u64, _top_of_pipe: *const ()) -> HRESULT {
    wait(this, fence, value)
}

extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's queue Wait");
    #[cfg(windows)]
    if !this.is_null() {
        let now = crate::fence::completed(fence);
        {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::info!(kind = queue(this).kind, now, value, "a queue is told to wait for a fence");
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || format!("WAIT queue kind {} for fence {fence:?} value {value} (now {now})", queue(this).kind));
        if behind::on() && waits() {
            behind::wait(this, fence, value);
            return S_OK;
        }
        let behind = {
            let mut held = lock(&queue(this).held.commands);
            let behind = !held.is_empty() || now < value;
            if behind && waits() {
                held.push(Held::Wait(crate::fence::FenceRef::retain(fence), value));
            }
            behind
        };
        if behind {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::info!(
                    kind = queue(this).kind,
                    now,
                    value,
                    held = waits(),
                    "a queue waits for a fence not reached yet"
                );
            }
        }
        if behind && waits() {
            register(this);
            release_held(false);
        }
    }
    let _ = (this, value);
    S_OK
}
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

fn gpu_clock() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
    (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64
}

extern "system" fn clock_calibration(_: This, gpu: *mut u64, cpu: *mut u64) -> HRESULT {
    if gpu.is_null() || cpu.is_null() {
        return E_INVALIDARG;
    }
    unsafe {
        gpu.write(gpu_clock());
        cpu.write(system_timestamp());
    }
    S_OK
}

extern "system" fn suspend_x(_: This, flags: u32) -> HRESULT {
    tracing::info!(flags, "the title suspends a queue");
    #[cfg(windows)]
    {
        before_sync();
        if crate::host::late() {
            crate::host::settle_for_fence();
        }
        release_held(false);
    }
    S_OK
}

extern "system" fn resume_x(_: This) -> HRESULT {
    tracing::info!("the title resumes a queue");
    S_OK
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    #[cfg(windows)]
    OcclusionFallback(u64),
    #[cfg(windows)]
    InvalidateOcclusion,
    #[cfg(windows)]
    PublishOcclusion { address: usize, kind: u32 },
    #[cfg(windows)]
    ResolveOcclusion { slot: usize, kind: u32, visible: u64 },
    GpuTimestamp,
    SystemTimestamp,
    From(u64),
}

impl Written {
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        let value = match self {
            Written::From(src) => {
                #[cfg(windows)]
                crate::host::copy_mapped(at, src as *const u8, bytes, true);
                #[cfg(not(windows))]
                unsafe {
                    std::ptr::copy(src as *const u8, at, bytes)
                };
                return;
            }
            Written::Value(v) => v,
            #[cfg(windows)]
            Written::OcclusionFallback(v) => {
                crate::query::note_result(false);
                v
            }
            #[cfg(windows)]
            Written::InvalidateOcclusion => {
                unsafe { &*at.cast::<crate::query::Slot>() }.invalidate();
                return;
            }
            #[cfg(windows)]
            Written::PublishOcclusion { address, kind } => {
                let healthy = crate::host::host_made().is_some_and(|host| {
                    unsafe { host.device.GetDeviceRemovedReason() }.is_ok()
                });
                if healthy {
                    let value = unsafe { (address as *const u64).read() };
                    unsafe { &*at.cast::<crate::query::Slot>() }.publish(kind, value);
                }
                return;
            }
            #[cfg(windows)]
            Written::ResolveOcclusion { slot, kind, visible } => {
                let measured = unsafe { &*(slot as *const crate::query::Slot) }.result(kind);
                crate::query::note_result(measured.is_some());
                measured.unwrap_or(visible)
            }
            Written::GpuTimestamp => {
                let now = gpu_clock();
                #[cfg(all(windows, feature = "diagnostics"))]
                crate::host::spans::stamped(at as usize, now);
                as_loaded(now, at as usize, gpu_load())
            }
            Written::SystemTimestamp => system_timestamp(),
        };
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::timeline::told("written when its list had run", at as usize, value);
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
            #[cfg(windows)]
            windows_sys::Win32::System::Threading::WakeByAddressAll(at.cast());
        }
        crate::fence::written(at as usize, bytes);
    }
}

fn gpu_load() -> u64 {
    static LOAD: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LOAD.get_or_init(|| {
        let ms = std::env::var("LEILA_GPU_LOAD_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
        ms * (TIMESTAMP_FREQUENCY / 1000)
    })
}

fn as_loaded(now: u64, at: usize, load: u64) -> u64 {
    if at & 8 != 0 {
        now.saturating_sub(load).max(1)
    } else {
        now
    }
}

fn system_timestamp() -> u64 {
    #[cfg(windows)]
    {
        let mut count = 0;
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
        count as u64
    }
    #[cfg(not(windows))]
    0
}

static FRAMES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

pub(crate) fn frame_count() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

extern "system" fn present(
    this: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    #[cfg(not(windows))]
    let _ = this;
    let _bench = crate::bench::TitlePresent::enter();
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::copystat::present_begins();
    let called = crate::timeline::span("the title's Present");
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::title_thread();
    #[cfg(windows)]
    if behind::on() {
    } else if crate::host::late() && !crate::host::late_free_present() {
        crate::host::settle_for_present();
        release_held(false);
        crate::host::settle_for_present();
    } else if crate::host::late() {
        release_held(false);
    }
    #[cfg(windows)]
    if !behind::on() {
        release_at_present(this);
    }
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    #[cfg(windows)]
    crate::texture::ahead::presented();
    #[cfg(windows)]
    crate::chain::present_called(frame);
    #[cfg(windows)]
    crate::remote::presented(frame);
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::capture::poll_request(frame);
    #[cfg(windows)]
    crate::world_frame(crate::draw::drawn());
    #[cfg(all(windows, feature = "diagnostics"))]
    planes_seen(frame, planes, plane_parameters);
    if frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        #[cfg(windows)]
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        #[cfg(not(windows))]
        let (drawn, dispatched) = (0, 0);
        tracing::info!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "frame presented (since the last line: draws and dispatches, and those run on the host)"
        );
        #[cfg(windows)]
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::info!(hits, misses, "shaders from the cache and translated so far");
            let [given, off, exports] = leila_shader::emit::early_depth_counts();
            if given + off + exports > 0 {
                tracing::info!(
                    given,
                    off,
                    exports,
                    "pixel programs translated so far whose console code tests depth before them: given the host's early test (LEILA_EARLY_DEPTH=1), left with the late test (switch off), left with it as they write depth, stencil or coverage"
                );
            }
        }
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        crate::capture::frame_drew(frame, crate::draw::drawn());
        if crate::capture::listed(frame) {
            before_sync();
            crate::capture::dump_targets(frame);
        }
    }
    #[cfg(windows)]
    let order = plane_order(plane_parameters, planes);
    #[cfg(windows)]
    if behind::on() && !this.is_null() {
        const COPY_SOURCE: u32 = 0x800;
        let first = if planes > 0
            && let Some(plane) = unsafe { plane_parameters.as_ref() }
            && plane.count > 0
            && !plane.resources.is_null()
        {
            Some(unsafe { *plane.resources })
        } else {
            None
        };
        let base_res = if order[0] == 0 { first } else { first.and(plane_resource(plane_parameters, order[0])) };
        let take_copy = |resource: This| {
            crate::resource::host_copy(resource).map(|copy| {
                let state = crate::resource::host_transition(resource, COPY_SOURCE).map_or(COPY_SOURCE, |(_, before)| before);
                crate::resource::host_transition(resource, state);
                let state = if crate::list::thin::wanted() { u32::MAX } else { state };
                (resource as usize, copy, state)
            })
        };
        let texture = base_res.and_then(take_copy);
        let over_res = (planes > 1 && !plane_parameters.is_null())
            .then(|| if order[1] == 0 { first } else { plane_resource(plane_parameters, order[1]) })
            .flatten()
            .filter(|&over_res| base_res != Some(over_res));
        let overlay = over_res.and_then(take_copy);
        let resource = texture.as_ref().map_or(0, |t| t.0);
        let video = crate::streamline::take_movie_plane(frame);
        let placement = base_res.map_or([crate::compose::Placement::WHOLE; 2], |base| {
            placements(plane_parameters, order, base, over_res.filter(|_| overlay.is_some()))
        });
        behind::present(
            this,
            texture.map(|(_, copy, state)| (copy, state)),
            overlay.map(|(_, copy, state)| (copy, state)),
            Shown { frame, resource, video, placement, color_space: plane_color_space(plane_parameters, order[0]) },
        );
        called.end();
        #[cfg(feature = "diagnostics")]
        frame_ends();
        #[cfg(all(feature = "ab", not(feature = "diagnostics")))]
        ab_frame_ends();
        crate::frame::pace_pause_idle();
        return S_OK;
    }
    #[cfg(windows)]
    if planes > 0
        && let Some(plane) = unsafe { plane_parameters.as_ref() }
        && plane.count > 0
        && !plane.resources.is_null()
        && let first = unsafe { *plane.resources }
        && let Some(resource) = if order[0] == 0 { Some(first) } else { plane_resource(plane_parameters, order[0]) }
        && let Some(texture) = crate::resource::host_resource(resource)
        && let Some(host) = crate::host::host()
    {
        const COPY_SOURCE: u32 = 0x800;
        let state = crate::resource::host_transition(resource, COPY_SOURCE)
            .map_or(COPY_SOURCE, |(_, before)| before);
        let overlay = (planes > 1)
            .then(|| if order[1] == 0 { Some(first) } else { plane_resource(plane_parameters, order[1]) })
            .flatten()
            .filter(|&over_res| over_res != resource)
            .and_then(|over_res| {
                crate::resource::host_resource(over_res).map(|over_tex| {
                    let over_state = crate::resource::host_transition(over_res, COPY_SOURCE)
                        .map_or(COPY_SOURCE, |(_, before)| before);
                    (over_res, over_tex, over_state)
                })
            });
        let video = crate::streamline::take_movie_plane(frame);
        let placement = placements(plane_parameters, order, resource, overlay.as_ref().map(|(over_res, ..)| *over_res));
        show_planes(
            texture,
            state,
            overlay.as_ref().map(|(_, tex, st)| (*tex, *st)),
            Shown { frame, resource: resource as usize, video, placement, color_space: plane_color_space(plane_parameters, order[0]) },
        );
        crate::resource::host_transition(resource, state);
        if let Some((over_res, _, over_state)) = overlay {
            crate::resource::host_transition(over_res, over_state);
        }
        let _ = host;
    }
    #[cfg(not(windows))]
    let _ = (planes, plane_parameters);
    called.end();
    #[cfg(all(windows, feature = "diagnostics"))]
    frame_ends();
    #[cfg(all(windows, feature = "ab", not(feature = "diagnostics")))]
    ab_frame_ends();
    #[cfg(windows)]
    crate::frame::pace_pause_idle();
    S_OK
}

#[cfg(all(windows, feature = "ab", not(feature = "diagnostics")))]
fn ab_frame_ends() {
    crate::ab::presented(|switch, was, will| {
        if switch == "LEILA_ASYNC_SUBMIT" && was && !will {
            behind::leave();
        }
    });
}

#[cfg(all(windows, feature = "diagnostics"))]
fn planes_seen(frame: u64, planes: u32, at: *const Plane) {
    static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
    if LAST.swap(planes, Ordering::Relaxed) == planes || at.is_null() || planes == 0 {
        return;
    }
    let n = planes.min(4) as usize;
    let raw = unsafe { std::slice::from_raw_parts(at.cast::<u64>(), n * 9) };
    let words: Vec<String> = raw.iter().map(|w| format!("{w:x}")).collect();
    let mut seen = Vec::new();
    for i in 0..n {
        let (count, resources) = (raw[i * 9 + 1] as u32, raw[i * 9 + 2] as *const This);
        if !(1..=8).contains(&count) || resources.is_null() || !resources.is_aligned() {
            seen.push(format!("plane {i}: not read"));
            continue;
        }
        let first = unsafe { *resources };
        seen.push(match crate::resource::host_resource(first) {
            Some(r) => {
                let d = unsafe { r.GetDesc() };
                format!("plane {i}: {count} resources, the first {}x{} format {}", d.Width, d.Height, d.Format.0)
            }
            None => format!("plane {i}: {count} resources, the first not on the host"),
        });
    }
    tracing::info!(frame, planes, raw = words.join(" "), seen = seen.join("; "), "the title's present passes another number of planes (only the first plane's first resource is shown)");
}

#[cfg(all(windows, feature = "diagnostics"))]
fn frame_ends() {
    crate::timeline::presented();
    crate::faultbook::frame();
    crate::ab::presented(|switch, was, will| {
        if switch == "LEILA_ASYNC_SUBMIT" && was && !will {
            behind::leave();
        }
    });
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct Shown {
    frame: u64,
    resource: usize,
    video: bool,
    placement: [crate::compose::Placement; 2],
    color_space: Option<u32>,
}

#[cfg(windows)]
fn placements(parameters: *const Plane, order: [usize; 2], base: This, overlay: Option<This>) -> [crate::compose::Placement; 2] {
    [
        placement(parameters, order[0], base),
        overlay.map_or(crate::compose::Placement::WHOLE, |o| placement(parameters, order[1], o)),
    ]
}

#[cfg(windows)]
fn show_planes(
    texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    state: u32,
    overlay: Option<(&windows::Win32::Graphics::Direct3D12::ID3D12Resource, u32)>,
    what: Shown,
) {
    let Some(host) = crate::host::host() else {
        return;
    };
    if held(what.frame) {
        return;
    }
    crate::host::set_plane_color_space(what.color_space);
    let shown = host.present_placed(texture, state, overlay, what.placement, what.frame, what.video);
    #[cfg(feature = "diagnostics")]
    blinks(what.frame, what.resource as This, state, shown);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (shown, what.resource);
}

#[cfg(windows)]
fn held(frame: u64) -> bool {
    use std::time::{Duration, Instant};
    static MOST: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var_os("LEILA_HOLD_DROPPED").is_some_and(|v| v == "1").then(|| {
            let millis = std::env::var("LEILA_HOLD_DROPPED_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2_000);
            tracing::info!(millis, "frames with dropped draws are held after a whole one");
            Duration::from_millis(millis)
        })
    });
    let Some(most) = most else {
        return false;
    };
    static LAST: std::sync::Mutex<(u64, bool, Option<(Instant, u64)>)> = std::sync::Mutex::new((0, false, None));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let all = crate::draw::dropped_all();
    let dropped = all - last.0;
    last.0 = all;
    if dropped == 0 || !last.1 {
        if let Some((began, frames)) = last.2.take() {
            tracing::info!(frame, frames, ms = began.elapsed().as_millis() as u64, whole = dropped == 0, "frames with dropped draws held");
        }
        last.1 = dropped == 0;
        return false;
    }
    let (began, frames) = last.2.get_or_insert((Instant::now(), 0));
    if began.elapsed() < most {
        *frames += 1;
        return true;
    }
    tracing::info!(frame, frames = *frames, ms = began.elapsed().as_millis() as u64, "frames with dropped draws held to the limit; shown again as they are");
    last.2 = None;
    last.1 = false;
    false
}

#[cfg(all(windows, feature = "diagnostics"))]
fn blinks(frame: u64, resource: This, state: u32, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::warn!(
            frame,
            resource = ?resource,
            state = format_args!("{state:#x}"),
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "a black frame after a frame that was not"
        );
        for d in draws {
            tracing::warn!("black frame {frame}: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::warn!(frame, levels = ?crate::capture::recent_levels(), "levels after the black frame");
    }
    *last = (black, drawn, last.2);
}

#[repr(C)]
pub(crate) struct PageRange {
    kind: u32,
    start: u32,
    count: u32,
}

#[repr(C)]
pub(crate) struct PageBatch {
    destination: u64,
    count: u32,
    ranges: *const PageRange,
}

const PAGE: u64 = 64 << 10;

#[cfg_attr(not(windows), allow(dead_code))]
fn remapped_spans(destination: u64, ranges: &[PageRange]) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    let mut at = destination;
    for r in ranges {
        let len = u64::from(r.count) * PAGE;
        if r.kind <= 2 && len > 0 {
            match out.last_mut() {
                Some((start, slen)) if start.saturating_add(*slen) == at => {
                    *slen = slen.saturating_add(len);
                }
                _ => out.push((at, len)),
            }
        }
        at = at.saturating_add(len);
    }
    out
}

#[cfg(windows)]
fn remap_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_REMAP_SYNC").is_some_and(|v| v == "1"))
}

extern "system" fn copy_page_mappings(
    _: This,
    count: u32,
    batches: *const PageBatch,
    pool: u64,
    pool_pages: u32,
    _flags: u32,
) -> HRESULT {
    let Some(map) = crate::resource::page_mapper() else {
        return E_INVALIDARG;
    };
    if batches.is_null() && count > 0 {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's CopyPageMappings");
    static TRACE_REMAP: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var_os("LEILA_REMAP_TIMING").is_some_and(|v| v == "1")
    });
    let started = TRACE_REMAP.then(std::time::Instant::now);
    #[cfg(windows)]
    if remap_sync() {
        before_sync();
    }
    let synced = started.map(|_| std::time::Instant::now());
    let batches = (count > 0).then(|| {
        unsafe { std::slice::from_raw_parts(batches, count as usize) }
    });
    #[cfg(windows)]
    for b in batches.into_iter().flatten() {
        if b.ranges.is_null() {
            continue;
        }
        let ranges = unsafe { std::slice::from_raw_parts(b.ranges, b.count as usize) };
        for (start, len) in remapped_spans(b.destination, ranges) {
            crate::host::land_before_remap(start, len);
        }
    }
    let landed = started.map(|_| std::time::Instant::now());
    let mut ok = true;
    let many = crate::resource::many_page_mapper();
    let mut gathered: Vec<(u64, u64, u64)> = Vec::new();
    let mut map = |to: u64, from: u64, len: u64| match many {
        Some(_) => {
            gathered.push((to, from, len));
            true
        }
        None => map(to, from, len),
    };
    for b in batches.into_iter().flatten() {
        if b.ranges.is_null() {
            continue;
        }
        let ranges = unsafe { std::slice::from_raw_parts(b.ranges, b.count as usize) };
        let mut at = b.destination;
        for r in ranges {
            let len = u64::from(r.count) * PAGE;
            let inside = |pages: u32| r.start.checked_add(pages).is_some_and(|e| e <= pool_pages);
            let source = pool + u64::from(r.start) * PAGE;
            ok &= match r.kind {
                0 if inside(r.count) => map(at, source, len),
                1 if inside(1) => (0..u64::from(r.count)).all(|k| map(at + k * PAGE, source, PAGE)),
                2 => map(at, 0, len),
                3 => true,
                _ => false,
            };
            at += len;
        }
    }
    if let Some(many) = many {
        ok &= many(&gathered);
    }
    if let (Some(started), Some(synced), Some(landed)) = (started, synced, landed) {
        let finished = std::time::Instant::now();
        let total = finished.duration_since(started);
        if total >= std::time::Duration::from_millis(5) {
            tracing::info!(
                batches = count,
                ok,
                total_us = total.as_micros() as u64,
                queue_sync_us = synced.duration_since(started).as_micros() as u64,
                land_us = landed.duration_since(synced).as_micros() as u64,
                map_us = finished.duration_since(landed).as_micros() as u64,
                "slow page-mapping copy"
            );
        }
    }
    if !ok {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(pool = format_args!("{pool:#x}"), "a page mapping failed"));
    }
    S_OK
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        unsafe { out.write(queue(this).desc) };
    }
}

const METHODS: [(usize, *const ()); 18] = [
    (17, clock_calibration as *const ()),
    (21, suspend_x as *const ()),
    (22, resume_x as *const ()),
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()),
    (10, execute as *const ()),
    (11, marker as *const ()),
    (12, marker as *const ()),
    (13, marker as *const ()),
    (14, signal as *const ()),
    (15, wait as *const ()),
    (16, timestamp_frequency as *const ()),
    (26, desc as *const ()),
    (29, copy_page_mappings as *const ()),
    (30, present as *const ()),
    (33, execute_x as *const ()),
    (32, signal2_x as *const ()),
];

const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

const fn queue_table(newer: bool) -> [*const (); 46] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 46>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[23] = suspend_x as *const ();
        f[24] = resume_x as *const ();
        f[37] = wait_x as *const ();
    }
    f
}

static FUNCTIONS: Table<46> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<46> = Table(queue_table(true));
const _: () = assert!(object::slots(&FUNCTIONS) >= object::console_slots::QUEUE);
const _: () = assert!(object::slots(&NEWER_FUNCTIONS) >= object::console_slots::QUEUE);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        crate::object::assert_room::<QUEUE, 46>(&super::FUNCTIONS, 38);
    }

    #[test]
    fn the_newer_queue_table_has_room_after_its_last_method() {
        crate::object::assert_room::<QUEUE, 46>(&super::NEWER_FUNCTIONS, 38);
    }

    #[test]
    fn present_rectangles_are_kept_only_when_they_make_sense() {
        assert_eq!(source_rect([0, 0, 1280, 720], 1920, 1080), Some([0, 0, 1280, 720]));
        assert_eq!(source_rect([0, 0, 1920, 1080], 1920, 1080), Some([0, 0, 1920, 1080]));
        for bad in [[0, 0, 1921, 1080], [0, 0, 1920, 1081], [-1, 0, 10, 10], [10, 0, 10, 10], [0, 10, 10, 5]] {
            assert_eq!(source_rect(bad, 1920, 1080), None, "{bad:?}");
        }
        assert_eq!(dest_rect([0.0, 0.0, 1.0, 1.0]), Some([0.0, 0.0, 1.0, 1.0]));
        assert_eq!(dest_rect([0.125, 0.0, 0.875, 1.0]), Some([0.125, 0.0, 0.875, 1.0]));
        for bad in [[0.0, 0.0, 1.5, 1.0], [-0.1, 0.0, 1.0, 1.0], [0.5, 0.0, 0.5, 1.0], [f32::NAN, 0.0, 1.0, 1.0]] {
            assert_eq!(dest_rect(bad), None, "{bad:?}");
        }
        assert_eq!(size_of::<RetailPlane>(), 72);
        assert_eq!(std::mem::offset_of!(RetailPlane, source_rects), 0x18);
        assert_eq!(std::mem::offset_of!(RetailPlane, destination), 0x20);
        assert_eq!(std::mem::offset_of!(RetailPlane, color_space), 0x28);
    }

    #[test]
    fn queue_tables_cover_every_console_slot() {
        for (table, offsets) in [(&FUNCTIONS, &[0x120, 0x128][..]), (&NEWER_FUNCTIONS, &[0x120][..])] {
            for &offset in offsets {
                let f: extern "system" fn() -> HRESULT =
                    unsafe { std::mem::transmute(table.0[offset / 8]) };
                assert_eq!(f(), object::E_NOTIMPL, "{offset:#x}");
            }
        }
        let at = |offset: usize| NEWER_FUNCTIONS.0[offset / 8];
        #[rustfmt::skip]
        let slots = [
            (0x08, object::add_ref as *const (), "AddRef"),
            (0x10, release as *const (), "Release"),
            (0x50, execute as *const (), "ExecuteCommandLists"),
            (0x80, signal as *const (), "Signal"),
            (0x88, wait as *const (), "Wait"),
            (0x90, timestamp_frequency as *const (), "GetTimestampFrequency"),
            (0xe0, desc as *const (), "GetDesc"),
            (0xf8, copy_page_mappings as *const (), "CopyPageMappingsBatchX"),
            (0x100, present as *const (), "PresentX"),
            (0x110, signal2_x as *const (), "Signal2X"),
            (0x118, execute_x as *const (), "ExecuteCommandLists2X"),
            (0x128, wait_x as *const (), "WaitX"),
        ];
        for (offset, method, name) in slots {
            assert_eq!(at(offset), method, "{name} at {offset:#x}");
        }
    }

    fn signal_slot(q: This) -> usize {
        let table = unsafe { *q.cast::<*const *const ()>() };
        if table == NEWER_FUNCTIONS.0.as_ptr() {
            0x80
        } else {
            0x70
        }
    }

    #[test]
    fn a_queue_is_stuck_when_it_gave_up_nothing_between_presents() {
        let before: std::collections::HashMap<usize, u64> = [(1, 4), (2, 9)].into();
        let now = |q: usize| match q {
            1 => 4,
            2 => 10,
            _ => 0,
        };
        assert_eq!(stuck_since(&before, &[1, 2, 3], now), [1]);
    }

    #[cfg(windows)]
    #[test]
    fn a_present_keeps_another_queues_wait_for_one_frame() {
        let null = std::ptr::null();
        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 0 };
        let compute = QueueDesc { kind: 2, ..desc };
        let (mut presenting, mut other) = (null, null);
        assert_eq!(create(null, &desc, &QUEUE_IIDS[0], &mut presenting), S_OK);
        assert_eq!(create(null, &compute, &QUEUE_IIDS[0], &mut other), S_OK);
        let fence = || {
            let mut f = null;
            assert_eq!(crate::fence::create(null, 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), S_OK);
            f
        };
        let (never, done) = (fence(), fence());
        let value = |f: This| slot::<extern "system" fn(This) -> u64>(f, 0x40)(f);
        let wait = slot::<extern "system" fn(This, This, u64) -> HRESULT>(other, signal_slot(other) + 8);
        let signal = slot::<extern "system" fn(This, This, u64) -> HRESULT>(other, signal_slot(other));

        assert_eq!(wait(other, never, 1), S_OK);
        assert_eq!(signal(other, done, 5), S_OK);
        assert_eq!(value(done), 0, "held behind the wait");
        release_at_present(presenting);
        assert_eq!(value(done), 0, "kept across one present");
        release_at_present(presenting);
        assert_eq!(value(done), 5, "run at the next");

        assert_eq!(wait(other, never, 1), S_OK);
        assert_eq!(signal(other, done, 6), S_OK);
        release_at_present(other);
        assert_eq!(value(done), 6);
    }

    #[test]
    fn queue_signals_complete_at_once() {
        let null = std::ptr::null();
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut q = null;
        assert_eq!(create(null, &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        assert_eq!(unsafe { q.cast::<u8>().add(0x10).cast::<u32>().read() }, 0);
        let mut fence = null;
        let fence_iid = &crate::fence::FENCE_IIDS[0];
        assert_eq!(
            crate::fence::create(null, 0, 0, fence_iid, &mut fence),
            S_OK
        );
        let signal = slot::<extern "system" fn(This, This, u64) -> HRESULT>(q, signal_slot(q));
        assert_eq!(signal(q, fence, 7), S_OK);
        assert_eq!(
            slot::<extern "system" fn(This) -> u64>(fence, 0x40)(fence),
            7
        );
        assert_eq!(slot::<extern "system" fn(This) -> u32>(q, 0x10)(q), 0);
    }

    #[test]
    fn console_queues_are_created_as_on_pc() {
        let null = std::ptr::null();
        let desc = QueueDescX {
            kind: 2,
            flags: 0,
            engine_or_pipe: 1,
            queue: 0,
        };
        let mut q = null;
        assert_eq!(create_x(null, &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        assert_eq!(queue(q).desc.kind, 2);
        let none = std::ptr::null();
        assert_eq!(create_x(null, none, &QUEUE_IIDS[0], &mut q), E_INVALIDARG);
    }

    #[test]
    fn newer_queues_have_their_methods_two_slots_later() {
        let (old, new) = (queue_table(false), queue_table(true));
        assert_eq!(old[10], new[10]);
        assert_eq!(old[14], new[16]);
        assert_eq!(old[30], new[32]);
        assert_eq!(new[35], execute_x as *const ());
        assert_eq!(new[0x98 / 8], clock_calibration as *const ());
        assert_eq!(new[0xb8 / 8], suspend_x as *const ());
        assert_eq!(new[0xc0 / 8], resume_x as *const ());
        assert_eq!(new[37], wait_x as *const ());
    }

    #[test]
    fn calibration_and_suspension_are_answered() {
        let (mut gpu, mut cpu) = (0, 0);
        assert_eq!(
            clock_calibration(std::ptr::null(), &mut gpu, &mut cpu),
            S_OK
        );
        let mut later = 0;
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(
            clock_calibration(std::ptr::null(), &mut later, &mut cpu),
            S_OK
        );
        assert!(later > gpu);
        #[cfg(windows)]
        assert!(cpu > 0);
        assert_eq!(
            clock_calibration(std::ptr::null(), std::ptr::null_mut(), &mut cpu),
            E_INVALIDARG
        );
        assert_eq!(suspend_x(std::ptr::null(), 0), S_OK);
        assert_eq!(resume_x(std::ptr::null()), S_OK);
    }

    #[test]
    fn a_pair_of_timestamps_shows_the_load_it_is_given() {
        let (start, end) = (0x000d_0419_6698, 0x000d_0419_6690);
        assert_eq!(as_loaded(5_000_000, end, 4_000_000) - as_loaded(5_000_000, start, 4_000_000), 4_000_000);
        assert_eq!(as_loaded(5_000_000, start, 0), 5_000_000);
        assert_eq!(as_loaded(5, start, 100), 1);
    }

    #[test]
    fn a_copy_behind_the_list_takes_its_source() {
        let src = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut dst = [0u8; 8];
        Written::From(src.as_ptr() as u64).write(dst.as_mut_ptr(), 8);
        assert_eq!(dst, src);
    }

    #[test]
    fn timestamps_and_values_are_written() {
        let mut at = [0u64; 2];
        Written::Value(0x1_0000_0002).write(at.as_mut_ptr().cast(), 4);
        assert_eq!(at[0], 2);
        Written::GpuTimestamp.write(at[1..].as_mut_ptr().cast(), 8);
        let first = at[1];
        std::thread::sleep(std::time::Duration::from_millis(2));
        Written::GpuTimestamp.write(at[1..].as_mut_ptr().cast(), 8);
        assert!(at[1] > first);
    }

    fn new_queue() -> This {
        let null = std::ptr::null();
        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 1 };
        let mut q = null;
        assert_eq!(create(null, &desc, &QUEUE_IIDS[0], &mut q), S_OK);
        q
    }

    fn new_fence() -> This {
        let null = std::ptr::null();
        let mut f = null;
        assert_eq!(crate::fence::create(null, 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), S_OK);
        f
    }

    fn title_release(object: This) -> u32 {
        slot::<extern "system" fn(This) -> u32>(object, 0x10)(object)
    }

    fn refs(object: This) -> u32 {
        let counted = crate::object::add_ref(object);
        title_release(object);
        counted - 1
    }

    #[cfg(windows)]
    #[test]
    fn a_line_in_hand_outlives_its_queue_and_is_retired() {
        let q = new_queue();
        lock(&queue(q).held.commands).push(Held::Run(vec![], vec![]));
        register(q);
        register(q);
        let worker = {
            let waiting = lock(&WAITING);
            let mut matches = waiting.iter().filter(|(_, line)| Arc::ptr_eq(line, &queue(q).held));
            let line = matches.next().expect("registered").1.clone();
            assert!(matches.next().is_none(), "registered once");
            line
        };
        assert!(!worker.retired.load(Ordering::Acquire));
        assert_eq!(title_release(q), 0);
        assert!(worker.retired.load(Ordering::Acquire));
        assert!(!lock(&WAITING).iter().any(|(_, line)| Arc::ptr_eq(line, &worker)));
        assert!(matches!(&lock(&worker.commands)[..], [Held::Run(..)]), "what it held is still there to read");
    }

    #[cfg(windows)]
    #[test]
    fn a_retired_line_is_not_run() {
        let q = new_queue();
        let gate = new_fence();
        wait(q, gate, 1);
        let line = queue(q).held.clone();
        assert_eq!(lock(&line.commands).len(), 1);
        crate::fence::set(gate, 1);
        line.retired.store(true, Ordering::Release);
        release_held(false);
        assert_eq!(lock(&line.commands).len(), 1, "left as it was");
        line.retired.store(false, Ordering::Release);
        release_held(false);
        assert!(lock(&line.commands).is_empty(), "run once it is not retired");
        assert_eq!(title_release(q), 0);
        title_release(gate);
    }

    #[cfg(windows)]
    #[test]
    fn a_queued_wait_or_signal_keeps_its_fence() {
        let (q, gate, signalled) = (new_queue(), new_fence(), new_fence());
        assert_eq!(refs(gate), 1);
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2, "the queue holds the fence it waits for");
        assert_eq!(signal(q, signalled, 3), S_OK);
        assert_eq!(refs(signalled), 2, "and the fence it will signal");
        assert_eq!(title_release(gate), 1);
        assert_eq!(crate::fence::completed(gate), 0);
        crate::fence::set(gate, 1);
        release_held(false);
        assert_eq!(crate::fence::completed(signalled), 3);
        assert_eq!(refs(signalled), 1, "the signal has run: only the title's");
        assert!(lock(&queue(q).held.commands).is_empty());
        title_release(signalled);
        title_release(q);

        let (q, gate) = (new_queue(), new_fence());
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2);
        assert_eq!(title_release(q), 0);
        assert_eq!(refs(gate), 1, "the queue is gone and took its reference with it");
        title_release(gate);
    }

    #[cfg(windows)]
    #[test]
    fn a_fence_reference_is_counted_and_cloned() {
        let f = new_fence();
        let held = crate::fence::FenceRef::retain(f);
        assert_eq!(held.as_this(), f);
        assert_eq!(refs(f), 2);
        let again = held.clone();
        assert_eq!(refs(f), 3);
        drop(again);
        drop(held);
        assert_eq!(refs(f), 1);
        let none = crate::fence::FenceRef::none();
        let _also = none.clone();
        drop(none);
        title_release(f);
    }

    #[test]
    fn remapped_spans_skips_untouched_ranges_and_joins_adjacent_ones() {
        let base = 0x5_0000_0000;
        let ranges = [
            PageRange { kind: 3, start: 0, count: 1024 },
            PageRange { kind: 0, start: 10, count: 2 },
            PageRange { kind: 1, start: 12, count: 3 },
            PageRange { kind: 3, start: 0, count: 500 },
            PageRange { kind: 2, start: 0, count: 4 },
        ];
        assert_eq!(
            remapped_spans(base, &ranges),
            vec![
                (base + 1024 * PAGE, 5 * PAGE),
                (base + (1024 + 5 + 500) * PAGE, 4 * PAGE),
            ]
        );
    }
}
