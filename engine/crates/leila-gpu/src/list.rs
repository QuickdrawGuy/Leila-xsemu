#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

#[cfg(windows)]
pub(crate) mod thin;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    put: [u64; 5],
    reserved: [u32; 64],
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    newer: [u32; 256],
    uploads: std::sync::Mutex<Vec<Upload>>,
    closed: AtomicBool,
    #[cfg(windows)]
    host: Option<crate::host::HostList>,
    #[cfg(windows)]
    state: std::sync::Mutex<crate::draw::State>,
    #[cfg(windows)]
    earlier: Vec<Part>,
    #[cfg(windows)]
    gate: Vec<ValueWait>,
    #[cfg(windows)]
    thin: thin::Front,
}

#[cfg(windows)]
struct Part {
    waits: Vec<ValueWait>,
    host: crate::host::HostList,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

#[cfg(windows)]
pub(crate) fn with_state(
    this: This,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    with_state_on(host_list(this), this, std::any::type_name_of_val(&f), f);
}

#[cfg(windows)]
fn with_binding(this: This, f: impl FnOnce(&mut crate::draw::State)) {
    with_state_on(host_list_held(this), this, std::any::type_name_of_val(&f), |_, s| f(s));
}

#[cfg(windows)]
fn with_set_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    let list = host_list_held(this);
    if let Some(list) = list {
        list.title_call_keeping_mesh();
    }
    with_state_on(list, this, std::any::type_name_of_val(&f), f);
}

#[cfg(windows)]
fn with_state_on(
    list: Option<&crate::host::HostList>,
    this: This,
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))] method: &'static str,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    let Some(list) = list else { return };
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let state = unsafe { &(*this.cast::<List>()).state };
    f(list, &mut state.lock().unwrap_or_else(|e| e.into_inner()));
    #[cfg(feature = "diagnostics")]
    {
        crate::copystat::recorded(started);
        crate::copystat::by_method(method, started);
    }
}

#[cfg(windows)]
pub(crate) type External = Box<dyn FnOnce(&crate::host::HostList) -> bool + Send>;

#[cfg(windows)]
pub(crate) fn external(this: This, work: External) -> bool {
    if this.is_null() {
        return false;
    }
    let work = match thin::put_external(this, work) {
        Ok(()) => return true,
        Err(work) => work,
    };
    if host_list(this).is_none() {
        return false;
    }
    run_external(this, work);
    true
}

#[cfg(windows)]
pub(crate) fn record_hwrt(this: This, op: crate::hwrt::HwRtOp) {
    external(this, Box::new(move |host| crate::hwrt::execute_op(host, op)));
}

#[cfg(windows)]
fn run_external(this: This, work: External) {
    with_state(this, |host, state| {
        if crate::alias_rt::layer(crate::alias_rt::Site::External, || work(host)) {
            state.replay(host);
        }
    });
}

#[cfg(windows)]
pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        let list = unsafe { &*this.cast::<List>() };
        if list.earlier.is_empty() {
            list.state.lock().unwrap_or_else(|e| e.into_inner()).tables_done(false);
        }
    }
}

#[cfg(windows)]
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let list = host_list_held(this)?;
    list.title_call();
    Some(list)
}

#[cfg(windows)]
pub(crate) fn host_list_held<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    unsafe { (*this.cast::<List>()).host.as_ref() }
}

#[cfg(windows)]
pub(crate) struct Detached {
    host: crate::host::HostList,
    _uploads: Vec<Upload>,
    _state: crate::draw::State,
}

#[cfg(windows)]
impl Detached {
    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }

    pub(crate) fn release_landed_slots(&mut self) {
        self._state.release_landed_slots();
    }

    pub(crate) fn release_tables(&mut self) {
        self._state.tables_done(true);
    }

    pub(crate) fn release_scratch(&self) {
        self.host.release_scratch();
    }
}

#[cfg(windows)]
struct Idle(crate::host::HostList, u64, u64);

#[cfg(windows)]
unsafe impl Send for Idle {}

#[cfg(windows)]
static IDLE: std::sync::Mutex<(Vec<Idle>, u64)> = std::sync::Mutex::new((Vec::new(), 0));

#[cfg(windows)]
const IDLE_MOST: (usize, u64) = (512, 256 << 20);

#[cfg(all(windows, test))]
pub(crate) fn idle() -> (usize, u64) {
    let idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
    (idle.0.len(), idle.1)
}

#[cfg(windows)]
pub(crate) fn trim_idle(now: u64) {
    const WARM: usize = 16;
    const REST_MS: u64 = 2_000;
    let retired = {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let n = stale(idle.0.iter().map(|entry| entry.2), now, REST_MS)
            .min(idle.0.len().saturating_sub(WARM));
        let retired: Vec<Idle> = idle.0.drain(..n).collect();
        idle.1 -= retired.iter().map(|entry| entry.1).sum::<u64>();
        retired
    };
    TRIMMED_LISTS.fetch_add(retired.len() as u64, std::sync::atomic::Ordering::Relaxed);
    drop(retired);
}

#[cfg(windows)]
pub(crate) static TRIMMED_LISTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
fn idle_trim() -> Option<u64> {
    static S: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        std::env::var("LEILA_LIST_POOL_IDLE_S")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .filter(|&s| s > 0)
            .or_else(crate::host::allocator_trim)
    })
}

#[cfg(windows)]
fn stale(pushed_at: impl Iterator<Item = u64>, now: u64, max_age: u64) -> usize {
    pushed_at.take_while(|&t| now.saturating_sub(t) > max_age).count()
}

#[cfg(windows)]
fn pools() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_LIST_POOL").is_none_or(|v| v != "0"))
}

#[cfg(windows)]
fn lazy() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_LIST_LAZY").is_some_and(|v| v == "1");
        if on {
            tracing::info!("submitted lists keep no host list until their reset (LEILA_LIST_LAZY)");
        }
        on
    })
}

#[cfg(windows)]
fn fresh_list() -> Option<crate::host::HostList> {
    let idle = {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let taken = idle.0.pop();
        if let Some(Idle(_, bytes, _)) = &taken {
            idle.1 -= bytes;
        }
        taken
    };
    match idle {
        Some(Idle(list, _, _)) => Some(list),
        None => crate::host::host().and_then(|h| h.new_list().ok()),
    }
}

#[cfg(windows)]
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    if !pools() {
        for &i in ran {
            if let Some(item) = lists.get(i) {
                item.host.recycle_read_backs();
            }
        }
        return;
    }
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        drop(_state);
        drop(_uploads);
        if !ran.contains(&i) {
            continue;
        }
        if IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len() >= IDLE_MOST.0 {
            host.give_prelude();
            host.recycle_read_backs();
            continue;
        }
        host.reset();
        let bytes = host.scratch_kept();
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if idle.0.len() < IDLE_MOST.0 && idle.1 + bytes <= IDLE_MOST.1 {
            let now = crate::host::now_ms();
            idle.0.push(Idle(host, bytes, now));
            idle.1 += bytes;
            if let Some(secs) = idle_trim() {
                let n = stale(idle.0.iter().map(|i| i.2), now, secs * 1000);
                let gone: Vec<Idle> = idle.0.drain(..n).collect();
                idle.1 -= gone.iter().map(|i| i.1).sum::<u64>();
                TRIMMED_LISTS.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                drop(idle);
                drop(gone);
            }
        }
    }
}

#[cfg(windows)]
fn cut(this: This, wait: ValueWait) {
    if this.is_null() {
        return;
    }
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = fresh_list() else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("no host list for the part after a wait: the wait moves to the part's start"));
        list.gate.push(wait);
        return;
    };
    current.close();
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::info!(parts = list.earlier.len() + 2, "a list is cut at a wait for a memory value");
    }
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
    }
    if let Some(host) = list.host.as_ref() {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
    }
}

#[cfg(windows)]
pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let list = unsafe { &*this.cast::<List>() };
    !list.earlier.is_empty() || !list.gate.is_empty()
}

#[cfg(windows)]
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

#[cfg(windows)]
type ListMap<T> = std::collections::HashMap<
    This,
    T,
    std::hash::BuildHasherDefault<crate::host::AddressHash>,
>;

#[cfg(windows)]
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    let mut seen: ListMap<Option<(usize, usize)>> =
        ListMap::with_capacity_and_hasher(lists.len(), Default::default());
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(&at) = seen.get(&this) {
            match at {
                Some((entry, place)) if entry + 1 == parts.len() => parts[entry].2.push(place),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!("a list named twice by a submission that waits for memory values runs once")
                    });
                }
            }
            continue;
        }
        let spare = if lazy() {
            None
        } else {
            let Some(fresh) = fresh_list() else {
                continue;
            };
            fresh.leave_open();
            Some(fresh)
        };
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(host) = std::mem::replace(&mut list.host, spare) else {
            continue;
        };
        host.close_if_left_open();
        let earlier = std::mem::take(&mut list.earlier);
        let gate = std::mem::take(&mut list.gate);
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let state = std::mem::take(&mut *list.state.lock().unwrap_or_else(|e| e.into_inner()));
        let single = earlier.is_empty() && gate.is_empty();
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: Default::default(),
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
            },
        ));
        let mut last = None;
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            last = Some((entry, place));
        }
        seen.insert(this, if single { last } else { None });
    }
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

#[cfg(windows)]
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut taken: Vec<(This, Detached)> = Vec::new();
    let mut at: ListMap<usize> = ListMap::with_capacity_and_hasher(lists.len(), Default::default());
    let mut order = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(&i) = at.get(&this) {
            order.push(i);
            continue;
        }
        let spare = if lazy() {
            None
        } else {
            let Some(fresh) = fresh_list() else {
                continue;
            };
            fresh.leave_open();
            Some(fresh)
        };
        let list = this.cast_mut().cast::<List>();
        let (host, uploads, state) = unsafe {
            let Some(host) = std::mem::replace(&mut (*list).host, spare) else {
                continue;
            };
            host.close_if_left_open();
            let uploads =
                std::mem::take(&mut *(*list).uploads.lock().unwrap_or_else(|e| e.into_inner()));
            let state =
                std::mem::take(&mut *(*list).state.lock().unwrap_or_else(|e| e.into_inner()));
            (host, uploads, state)
        };
        let place = taken.len();
        at.insert(this, place);
        order.push(place);
        taken.push((
            this,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
            },
        ));
    }
    (taken.into_iter().map(|(_, d)| d).collect(), order)
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list(kind, allocator, pipeline, iid, out)
}

#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console command list");
    new_list(desc.kind, allocator, pipeline, iid, out)
}

fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command list");
    #[cfg(windows)]
    if thin::on() {
        let mut list = boxed(kind, pipeline, true);
        list.thin.begin(kind, pipeline);
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    object::hand_out(LIST, boxed(kind, pipeline, false), iid, &LIST_IIDS, out)
}

fn boxed(kind: u32, pipeline: This, thin: bool) -> Box<List> {
    #[cfg(not(windows))]
    let _ = thin;
    let list = Box::new(List {
        object: match (crate::device::newer(), thin) {
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, false) => Object::new(&LIST_FUNCTIONS),
            #[cfg(windows)]
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
            #[cfg(windows)]
            (false, true) => Object::new(&THIN_FUNCTIONS),
            #[cfg(not(windows))]
            _ => Object::new(&LIST_FUNCTIONS),
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        closed: AtomicBool::new(false),
        #[cfg(windows)]
        host: crate::host::host().filter(|_| !thin).and_then(|h| match h.new_list() {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "no host command list");
                None
            }
        }),
        #[cfg(windows)]
        state: {
            let mut state = crate::draw::State::default();
            state.set_pipeline(pipeline);
            std::sync::Mutex::new(state)
        },
        #[cfg(windows)]
        earlier: Vec::new(),
        #[cfg(windows)]
        gate: Vec::new(),
        #[cfg(windows)]
        thin: Default::default(),
    });
    #[cfg(not(windows))]
    let _ = pipeline;
    list
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}
extern "system" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}
extern "system" fn list_type(this: This) -> u32 {
    unsafe { (*this.cast::<List>()).kind }
}
fn put_check() -> u8 {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("LEILA_LIST_PUT_CHECK").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

#[inline(never)]
pub(crate) fn check_put(lists: &[This], at: &str) {
    let on = put_check();
    if on == 0 {
        return;
    }
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    for &this in lists {
        if this.is_null() {
            continue;
        }
        let list = this.cast_mut().cast::<List>();
        let put = unsafe { std::ptr::read_volatile(&raw const (*list).put) };
        if put == [0; 5] {
            continue;
        }
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&(this as usize)) {
            seen.push(this as usize);
            tracing::warn!(
                at,
                list = ?this,
                kind = unsafe { (*list).kind },
                put = format_args!("{:#x?}", put),
                caller = crate::object::caller(2),
                zeroed = on == 2,
                "a list's put pointer or limit is not zero"
            );
        }
        if on == 2 {
            unsafe { std::ptr::write_volatile(&raw mut (*list).put, [0; 5]) };
        }
    }
}

extern "system" fn close(this: This) -> HRESULT {
    let _called = crate::timeline::span("the title's Close");
    check_put(&[this], "Close");
    if !this.is_null() {
        unsafe { &*this.cast::<List>() }
            .closed
            .store(true, Ordering::Relaxed);
    }
    #[cfg(windows)]
    if let Some(host) = host_list(this) {
        host.close();
    }
    S_OK
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's list Reset");
    check_put(&[this], "Reset");
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&(list, _)| list != this as usize);
    unsafe { &(*this.cast::<List>()).uploads }
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    #[cfg(windows)]
    {
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.earlier.clear();
        list.gate.clear();
        if list.host.is_none()
            && let Some(fresh) = fresh_list()
        {
            fresh.leave_open();
            list.host = Some(fresh);
        }
    }
    #[cfg(windows)]
    with_state(this, |host, state| {
        host.reset();
        state.reset(pipeline);
    });
    unsafe { &*this.cast::<List>() }
        .closed
        .store(false, Ordering::Relaxed);
    crate::pipeline::bound(pipeline);
    S_OK
}

extern "system" fn clear_state(this: This, pipeline: This) {
    const DIRECT: u32 = 0;
    const COMPUTE: u32 = 2;
    if this.is_null() {
        return;
    }
    let list = unsafe { &*this.cast::<List>() };
    if !matches!(list.kind, DIRECT | COMPUTE) || list.closed.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(windows)]
    with_state(this, |host, state| {
        unsafe { host.list.ClearState(None) };
        state.clear_state(pipeline);
    });
    crate::pipeline::bound(pipeline);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

#[cfg(windows)]
fn host_barrier(list: &crate::host::HostList, b: &Barrier) -> Option<Barrier> {
    use windows::core::Interface;
    let host = |r: This| crate::resource::host_resource(r).map(|h| h.as_raw().cast_const().cast());
    match b.kind {
        0 => {
            const BEGIN_ONLY: u32 = 1;
            if b.flags & BEGIN_ONLY != 0 {
                return None;
            }
            let wanted = crate::host::texture_state(b.last as u32);
            let (texture, before) =
                crate::alias_rt::via(crate::alias_rt::Via::Barrier, || list.transition(b.first, wanted))?;
            Some(Barrier {
                kind: 0,
                flags: 0,
                first: texture.as_raw().cast_const().cast(),
                second: 0xffff_ffff | (u64::from(before) << 32),
                last: u64::from(crate::host::legal_state(texture, wanted)),
            })
        }
        1 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                host(b.first)?
            },
            second: if b.second == 0 {
                0
            } else {
                host(b.second as This)? as u64
            },
            ..*b
        }),
        2 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                match crate::resource::twin_resource(b.first) {
                    Some(twin) => twin.as_raw().cast_const().cast(),
                    None => host(b.first)?,
                }
            },
            ..*b
        }),
        _ => None,
    }
}

const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

#[cfg(windows)]
fn wait_needed(this: This) -> bool {
    let mut needed = true;
    with_state(this, |list, state| needed = state.wait_needed(list));
    needed
}

#[cfg(windows)]
fn title_wait(this: This, global: bool) {
    if crate::barstat::on() {
        with_state(this, |_, state| state.bar.wait(global));
    }
}

fn wait_share() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_WAIT_SHARE").as_deref() == Ok("1"))
}

thread_local! {
    static QUIET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(windows)]
fn wait_shared(list: &crate::host::HostList) -> bool {
    use windows::core::Interface;
    let at = list.list.as_raw() as usize;
    match QUIET.get() {
        Some(q) if q == at => {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsLeftOut, 1);
            true
        }
        Some(_) => {
            QUIET.set(Some(at));
            false
        }
        None => false,
    }
}

pub(crate) fn uav_fold() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_UAV_FOLD").as_deref() == Ok("1"))
}

fn fold_uavs(host: &mut [Barrier], wrote: bool, all: bool) -> (usize, bool) {
    let all = wrote && (all || host.iter().any(|b| b.kind == 2 && b.first.is_null()));
    let mut n = 0;
    for i in 0..host.len() {
        if host[i].kind == 2 && (all || !wrote) {
            continue;
        }
        host[n] = host[i];
        n += 1;
    }
    (n, all)
}

#[cfg(feature = "diagnostics")]
fn uav_census(host: &[Barrier], buffers: bool, wrote: bool) {
    use crate::copystat::{C, add};
    let globals = host.iter().filter(|b| b.kind == 2 && b.first.is_null()).count() as u64;
    let named = host.iter().filter(|b| b.kind == 2 && !b.first.is_null()).count() as u64;
    add(C::UavGlobals, globals);
    add(C::UavOnResources, named);
    let waits = globals + named + u64::from(buffers);
    if !wrote {
        add(C::UavQuiet, waits);
    } else if globals > 0 || buffers {
        add(C::UavFolded, waits - 1);
    }
}

#[cfg(windows)]
fn uav_waits(this: This, list: &crate::host::HostList, host: &mut [Barrier], on_buffers: bool) -> (usize, bool) {
    let named = on_buffers || host.iter().any(|b| b.kind == 2);
    let mut wrote = true;
    if named && (uav_fold() || cfg!(feature = "diagnostics")) {
        with_state(this, |list, state| wrote = state.wrote_since_wait(list));
    }
    #[cfg(feature = "diagnostics")]
    if named {
        uav_census(host, on_buffers, wrote);
    }
    if !uav_fold() {
        let all = on_buffers && wait_needed(this) && (!host.is_empty() || !wait_shared(list));
        #[cfg(feature = "diagnostics")]
        if all {
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
        }
        return (host.len(), all);
    }
    let (n, all) = fold_uavs(host, wrote, on_buffers);
    let all = all && (n > 0 || !wait_shared(list));
    if all {
        with_state(this, |_, state| state.waited());
        #[cfg(feature = "diagnostics")]
        if on_buffers {
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
        }
    }
    (n, all)
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && !barriers.is_null()
    {
        if count > 0 {
            with_state(this, |_, state| state.synced());
        }
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        let on_buffers = barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        });
        let submit = |slice: &[Barrier]| {
            if slice.iter().any(|h| h.kind == 2) {
                title_wait(this, slice.iter().any(|h| h.kind == 2 && h.first.is_null()));
            }
            if slice.is_empty() {
                return;
            }
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            let host = unsafe {
                std::slice::from_raw_parts(
                    slice.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    slice.len(),
                )
            };
            unsafe { crate::barstat::rb(&list.list, host) };
        };
        if crate::host::place::narrow_legacy() {
            let mut host: Vec<Barrier> = barriers
                .iter()
                .filter_map(|b| host_barrier(list, b))
                .collect();
            use std::sync::atomic::Ordering::Relaxed;
            use windows::Win32::Graphics::Direct3D12::*;
            use windows::core::Interface;
            const BEGIN_ONLY: u32 = 1;
            let enhanced = crate::host::host().is_some_and(crate::host::place::enhanced_barriers);
            let (mut skipped, mut narrowed, mut need_global) = (0u64, 0u64, false);
            let mut enhanced_bufs: Vec<D3D12_BUFFER_BARRIER> = Vec::new();
            let mut seen_bufs: Vec<This> = Vec::new();
            for b in barriers {
                if b.kind == 1 || b.first.is_null() {
                    continue;
                }
                let Some((data, size)) = crate::resource::buffer_bytes(b.first) else {
                    continue;
                };
                if b.kind == 0
                    && (b.flags & BEGIN_ONLY != 0
                        || !buffer_transition_needs_uav((b.second >> 32) as u32, b.last as u32))
                {
                    skipped += 1;
                    continue;
                }
                let shadows = crate::shadow::peek_overlapping(data as u64, size);
                if !shadows.is_empty() {
                    for shadow in shadows {
                        let raw = shadow.buffer.as_raw().cast_const().cast();
                        if enhanced {
                            if !seen_bufs.contains(&raw) {
                                seen_bufs.push(raw);
                                list.keep(&shadow.buffer);
                                enhanced_bufs.push(D3D12_BUFFER_BARRIER {
                                    SyncBefore: D3D12_BARRIER_SYNC_ALL,
                                    SyncAfter: D3D12_BARRIER_SYNC_ALL,
                                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                                    pResource: std::mem::ManuallyDrop::new(Some(shadow.buffer.clone())),
                                    Offset: 0,
                                    Size: u64::MAX,
                                });
                            }
                        } else if !host.iter().any(|h| h.kind == 2 && h.first == raw) {
                            list.keep(&shadow.buffer);
                            host.push(Barrier {
                                kind: 2,
                                flags: 0,
                                first: raw,
                                second: 0,
                                last: 0,
                            });
                        }
                    }
                    narrowed += 1;
                } else {
                    need_global = true;
                }
            }
            if skipped > 0 {
                crate::host::place::NARROW_STATS[4].fetch_add(skipped, Relaxed);
            }
            if narrowed > 0 {
                crate::host::place::NARROW_STATS[5].fetch_add(narrowed, Relaxed);
            }
            if !enhanced_bufs.is_empty() {
                let emitted = if let Some(list7) = list.list7() {
                    let group = [D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_BUFFER,
                        NumBarriers: enhanced_bufs.len() as u32,
                        Anonymous: D3D12_BARRIER_GROUP_0 {
                            pBufferBarriers: enhanced_bufs.as_ptr(),
                        },
                    }];
                    unsafe { list7.Barrier(&group) };
                    true
                } else {
                    false
                };
                for b in &mut enhanced_bufs {
                    unsafe { std::mem::ManuallyDrop::drop(&mut b.pResource) };
                }
                if !emitted {
                    need_global = true;
                }
            }
            if need_global {
                host.push(UAV_BARRIER);
                crate::host::place::NARROW_STATS[6].fetch_add(1, Relaxed);
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
            }
            submit(&host);
        } else {
            let mut host: Vec<Barrier> = barriers
                .iter()
                .filter_map(|b| host_barrier(list, b))
                .collect();
            let (kept, all) = uav_waits(this, list, &mut host, on_buffers);
            host.truncate(kept);
            if all {
                host.push(UAV_BARRIER);
            }
            submit(&host);
        }
        list.flush_activations();
    }
    0
}

#[cfg(windows)]
pub(crate) fn ensure_state(list: &crate::host::HostList, resource: This, state: u32) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
    if let Some((texture, before)) = list.transition(resource, state) {
        let state = crate::host::legal_state(texture, state);
        let barrier = crate::host::transition(texture, State(before as i32), State(state as i32));
        unsafe { crate::barstat::rb(&list.list, &[barrier]) };
    }
    list.flush_activations();
}

#[cfg(windows)]
const COPY_DEST: u32 = 0x400;
#[cfg(windows)]
const COPY_SOURCE: u32 = 0x800;

#[cfg(windows)]
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copy outside its buffer");
        return None;
    }
    Some(unsafe { data.add(offset as usize) })
}

#[cfg(windows)]
fn buffer_copy(this: This, list: &crate::host::HostList, to: *mut u8, from: *const u8, len: usize) {
    if len == 0 {
        return;
    }
    let placed = list.place_copy(to as usize, from as usize, len);
    let late = !placed && crate::host::place::late_size_copy(to as usize, from as usize, len);
    if placed {
        with_state(this, |_, state| state.copied());
    } else if late {
        list.defer_write(to, Written::From(from as u64), len);
    } else {
        list.defer_copy(to, from, len);
    }
}

extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
    {
        buffer_copy(this, list, to, from, len as usize);
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_offset, src, src_offset, len);
}

#[cfg(windows)]
fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copy between a stand-in target and title-format texels skipped")
        });
    }
    unlike
}

#[cfg(windows)]
pub(crate) static SELF_COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) static TWIN_ACROSS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
#[derive(Clone, Copy)]
enum TwinPlan {
    Direct,
    Retag(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT),
    Through {
        footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        bytes: u64,
        twin: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    },
    Left,
}

#[cfg(windows)]
fn twin_plan(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    twin: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    from: &windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION,
    from_desc: Option<&windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC>,
) -> TwinPlan {
    use windows::Win32::Graphics::Direct3D12::*;
    let buffer = from.Type == D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    let format = match (buffer, from_desc) {
        (true, _) => unsafe { from.Anonymous.PlacedFootprint.Footprint.Format },
        (false, Some(desc)) => desc.Format,
        (false, None) => return TwinPlan::Direct,
    };
    let (a, b) = (format.0 as u32, twin.0 as u32);
    use crate::resource::{element, family};
    let planar = |f: u32| matches!(f, 19..=22 | 44..=47 | 68 | 69 | 118..=120);
    if a == b || family(a) == family(b) || element(a).is_none() || element(a) != element(b) || planar(a) || planar(b) {
        return TwinPlan::Direct;
    }
    if buffer {
        return TwinPlan::Retag(twin);
    }
    let Some(desc) = from_desc else { return TwinPlan::Direct };
    let sub = unsafe { from.Anonymous.SubresourceIndex };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut bytes = 0;
    unsafe { device.GetCopyableFootprints(desc, sub, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes)) };
    if bytes == 0 || bytes == u64::MAX {
        return TwinPlan::Left;
    }
    TwinPlan::Through { footprint, bytes, twin }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
unsafe fn twin_record(
    list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    barrier: &mut dyn FnMut(&[windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER]),
    to: &windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION,
    at: [u32; 3],
    from: &windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION,
    region: Option<*const windows::Win32::Graphics::Direct3D12::D3D12_BOX>,
    plan: TwinPlan,
    buffer: Option<&windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
) {
    use windows::Win32::Graphics::Direct3D12::*;
    let [x, y, z] = at;
    match (plan, buffer) {
        (TwinPlan::Direct, _) => unsafe { list.CopyTextureRegion(to, x, y, z, from, region) },
        (TwinPlan::Retag(format), _) => {
            let mut from = unsafe { std::ptr::read(from) };
            from.Anonymous.PlacedFootprint.Footprint.Format = format;
            unsafe { list.CopyTextureRegion(to, x, y, z, &from, region) }
        }
        (TwinPlan::Through { footprint, twin, .. }, Some(buffer)) => {
            let middle = |format| {
                let mut part = footprint;
                part.Footprint.Format = format;
                D3D12_TEXTURE_COPY_LOCATION {
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: part },
                }
            };
            use crate::host::transition;
            barrier(&[transition(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            unsafe { list.CopyTextureRegion(&middle(footprint.Footprint.Format), 0, 0, 0, from, None) };
            barrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let block = crate::resource::element(twin.0 as u32).map_or(1, |(_, w)| w as u32);
            let region = region.and_then(|b| unsafe { b.as_ref() }).map(|b| D3D12_BOX {
                right: b.right.next_multiple_of(block).min(footprint.Footprint.Width.max(b.right)),
                bottom: b.bottom.next_multiple_of(block).min(footprint.Footprint.Height.max(b.bottom)),
                ..*b
            });
            unsafe { list.CopyTextureRegion(to, x, y, z, &middle(twin), region.as_ref().map(std::ptr::from_ref)) };
            barrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        }
        (TwinPlan::Through { .. }, None) | (TwinPlan::Left, _) => {}
    }
}

#[cfg(all(windows, feature = "diagnostics"))]
struct CopyLaps {
    began: std::time::Instant,
    at: std::time::Instant,
    us: [u64; 5],
}

#[cfg(all(windows, feature = "diagnostics"))]
impl CopyLaps {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Self { began: now, at: now, us: [0; 5] }
    }

    fn lap(&mut self, step: usize) {
        let now = std::time::Instant::now();
        self.us[step] += (now - self.at).as_micros() as u64;
        self.at = now;
    }

    fn done(&self, what: impl FnOnce() -> String) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let us = self.began.elapsed().as_micros() as u64;
        if us < 4000 {
            return;
        }
        static SLOW: AtomicU64 = AtomicU64::new(0);
        let n = SLOW.fetch_add(1, Relaxed) + 1;
        if n <= 32 || n.is_multiple_of(256) {
            let [back, source, first, levels, record] = self.us;
            tracing::info!(slow = n, us, back, source, first, levels, record, what = %what(), "a slow texture copy");
        }
    }
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    #[cfg(windows)]
    with_state(this, |_, state| state.wrote());
    #[cfg(windows)]
    {
        let Some(list) = host_list(this) else {
            return;
        };
        if let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        ) {
            if unlike(dst, src) {
                return;
            }
            let same = windows::core::Interface::as_raw(to) == windows::core::Interface::as_raw(from);
            if crate::texture::title_written(from) {
                crate::texture::upload(list, src, from);
            }
            list.twin_use(dst, false, true);
            list.twin_use(src, false, false);
            crate::texture::card_writes(list, dst, to, None);
            crate::texture::host_written(dst);
            crate::texture::host_write_listed(list, dst);
            if same {
                SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::info!(
                        ?dst,
                        ?src,
                        "a copy between two title textures that share one host texture is left out: the first one"
                    );
                });
                return;
            }
            ensure_state(list, dst, COPY_DEST);
            ensure_state(list, src, COPY_SOURCE);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
            { let _m = crate::marks::copy(&*list.list, "title: copy resource"); unsafe { list.list.CopyResource(to, from) }; }
            for (twin, twin_levels) in crate::resource::placed_twins(dst) {
                let same = crate::resource::texture_memory(dst).zip(crate::resource::texture_memory(twin)).is_some_and(|((_, a), (_, b))| {
                    let (a, b) = unsafe {
                        (std::ptr::from_ref(&a).cast::<[u32; 14]>().read_unaligned(), std::ptr::from_ref(&b).cast::<[u32; 14]>().read_unaligned())
                    };
                    a[7] >> 16 == twin_levels
                        && crate::resource::family(crate::resource::pc_format(a[8])) == crate::resource::family(crate::resource::pc_format(b[8]))
                });
                if !same {
                    continue;
                }
                if !crate::texture::host_wrote(twin as usize) {
                    crate::resource::want_level(twin, 0);
                }
                let Some(other) = crate::resource::host_resource(twin) else { continue };
                let (a, b) = unsafe { (from.GetDesc(), other.GetDesc()) };
                let alike = (a.Width, a.Height, a.DepthOrArraySize, a.MipLevels) == (b.Width, b.Height, b.DepthOrArraySize, b.MipLevels);
                let pairs = if alike { Vec::new() } else { crate::resource::whole_copy_pairs(twin, other, src, from) };
                if !alike && pairs.is_empty() {
                    crate::resource::twin_copy_left_out(twin, u32::MAX, "whole copy, no level held alike");
                    continue;
                }
                crate::texture::host_written_view(twin);
                crate::texture::host_write_listed(list, twin);
                ensure_state(list, twin, COPY_DEST);
                if alike {
                    { let _m = crate::marks::copy(&*list.list, "title: copy resource, placed twin"); unsafe { list.list.CopyResource(other, from) }; }
                    continue;
                }
                use windows::Win32::Graphics::Direct3D12::{
                    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                };
                let at = |texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
                    pResource: unsafe { std::mem::transmute_copy(texture) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: index },
                };
                for (to_sub, from_sub) in pairs {
                    let (dest, source) = (at(other, to_sub), at(from, from_sub));
                    unsafe { list.list.CopyTextureRegion(&dest, 0, 0, 0, &source, None) };
                }
            }
        } else if let (Some((to, a)), Some((from, b))) = (
            crate::resource::buffer_bytes(dst),
            crate::resource::buffer_bytes(src),
        ) {
            buffer_copy(this, list, to, from, a.min(b) as usize);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, src);
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    #[cfg(windows)]
    with_state(this, |_, state| state.wrote());
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
        use windows::core::Interface;
        const FOOTPRINT: u32 = 1;
        let (Some(list), Some(&dst), Some(&src)) =
            (host_list(this), unsafe { dst.as_ref() }, unsafe {
                src.as_ref()
            })
        else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        let mut laps = CopyLaps::new();
        let Some(to) = crate::resource::host_resource(dst.resource) else {
            static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let made = read_back(list, dst, x, y, z, src, source_box);
            #[cfg(feature = "diagnostics")]
            {
                laps.lap(0);
                laps.done(|| format!("read back from {:?}, {made:?}", src.resource));
            }
            if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
                static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                    return;
                }
                let source = crate::resource::host_resource(src.resource).map(|r| {
                    let d = unsafe { r.GetDesc() };
                    format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
                });
                tracing::info!(
                    copies = n,
                    made = ?made,
                    source = ?source,
                    source_kind = src.kind,
                    destination_kind = dst.kind,
                    destination_offset = dst.footprint.offset,
                    destination_bytes = ?dst.footprint.bytes(),
                    "a texture to buffer copy (a read back)"
                );
            }
            return;
        };
        if unlike(dst.resource, src.resource) {
            return;
        }
        let mut from = src;
        let mut source_texture = None;
        let mut same = false;
        let _upload;
        #[cfg(feature = "diagnostics")]
        let mut read = None;
        if src.kind == FOOTPRINT {
            let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
                return;
            };
            let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
                return;
            };
            let buffer = match list.place_source(data as usize, bytes as usize) {
                Some(buffer) => buffer,
                None => {
                    let Some((buffer, staging)) = list.upload(host, bytes) else {
                        return;
                    };
                    list.defer_fill_buffer(&buffer, staging, data, bytes as usize);
                    buffer
                }
            };
            from.resource = buffer.as_raw().cast_const().cast();
            from.footprint.offset = 0;
            #[cfg(feature = "diagnostics")]
            {
                read = Some((unsafe { buffer.GetGPUVirtualAddress() }, bytes));
            }
            _upload = buffer;
        } else {
            let Some(texture) = crate::resource::host_resource(src.resource) else {
                return;
            };
            source_texture = Some(texture);
            same = texture.as_raw() == to.as_raw()
                && src.kind != FOOTPRINT
                && dst.kind != FOOTPRINT
                && src.footprint.offset as u32 == dst.footprint.offset as u32;
            list.twin_use(src.resource, false, false);
            if crate::texture::title_written(texture) {
                crate::texture::upload(list, src.resource, texture);
            }
            if !same {
                ensure_state(list, src.resource, COPY_SOURCE);
            }
            from.resource = texture.as_raw().cast_const().cast();
        }
        #[cfg(feature = "diagnostics")]
        laps.lap(1);
        list.twin_use(dst.resource, false, true);
        static OVER: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        let over = *OVER.get_or_init(|| match std::env::var("LEILA_COPY_OVER_TITLE").as_deref() {
            Ok("0") => 0,
            Ok("title") => 1,
            _ => 2,
        });
        if over != 0 && crate::texture::title_written(to) && !crate::texture::host_wrote(dst.resource as usize) {
            if over == 2 && !list.used(dst.resource as usize) && !crate::texture::is_staged(dst.resource) {
                if let Some(host) = crate::host::host() {
                    ensure_state(list, dst.resource, COPY_DEST);
                    let _ = list.first_use(dst.resource as usize);
                    crate::texture::zeros(list, host, to);
                }
            } else {
                crate::texture::upload(list, dst.resource, to);
            }
            if list.used(dst.resource as usize) {
                ensure_state(list, dst.resource, COPY_SOURCE);
            }
        }
        #[cfg(feature = "diagnostics")]
        laps.lap(2);
        crate::texture::card_writes(list, dst.resource, to, Some(dst.footprint.offset as u32));
        crate::texture::host_written(dst.resource);
        #[cfg(feature = "diagnostics")]
        laps.lap(3);
        crate::texture::host_write_listed(list, dst.resource);
        if same {
            SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        ensure_state(list, dst.resource, COPY_DEST);
        let mut to_location = dst;
        to_location.resource = to.as_raw().cast_const().cast();
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        #[cfg(feature = "diagnostics")]
        {
            let text = || {
                let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
                format!(
                    "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                    dst.resource,
                    d.Width,
                    d.Height,
                    d.Format.0,
                    dst.kind,
                    src.resource,
                    src.kind,
                    (src.kind == FOOTPRINT).then_some(src.footprint)
                )
            };
            match read {
                Some(range) => list.note_read(text, range),
                None => list.note_op(text),
            }
        }
        const _: () =
            assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        unsafe {
            list.list.CopyTextureRegion(
                (&raw const to_location).cast(),
                x,
                y,
                z,
                (&raw const from).cast(),
                host_box,
            )
        };
        let dst_levels = crate::resource::texture_memory(dst.resource).map_or(1, |(_, d)| {
            (unsafe { std::ptr::from_ref(&d).cast::<[u32; 14]>().read_unaligned() }[7] >> 16).max(1)
        });
        for (twin, twin_levels) in crate::resource::placed_twins(dst.resource) {
            let sub = dst.footprint.offset as u32;
            let (level, layer) = (sub % dst_levels, sub / dst_levels);
            if level >= twin_levels.max(1) {
                continue;
            }
            if !crate::texture::host_wrote(twin as usize) {
                crate::resource::want_level(twin, 0);
            }
            let twin_sub = level + layer * twin_levels.max(1);
            let Some((other, host_sub)) = crate::resource::host_target(twin, twin_sub) else {
                crate::resource::twin_copy_left_out(twin, twin_sub, "level not held");
                continue;
            };
            let Some(host) = crate::host::host() else { continue };
            let twin_format = unsafe { other.GetDesc() }.Format;
            let from_desc = source_texture.map(|t| unsafe { t.GetDesc() });
            let from_location: D3D12_TEXTURE_COPY_LOCATION = unsafe { std::ptr::read((&raw const from).cast()) };
            let plan = twin_plan(&host.device, twin_format, &from_location, from_desc.as_ref());
            let middle = match plan {
                TwinPlan::Through { bytes, .. } => match list.copy_scratch(bytes) {
                    Some(buffer) => Some(buffer),
                    None => {
                        crate::resource::twin_copy_left_out(twin, twin_sub, "no buffer for a copy across format families");
                        continue;
                    }
                },
                TwinPlan::Left => {
                    crate::resource::twin_copy_left_out(twin, twin_sub, "across format families, no layout for a buffer");
                    continue;
                }
                _ => None,
            };
            if !matches!(plan, TwinPlan::Direct) {
                let n = TWIN_ACROSS[usize::from(matches!(plan, TwinPlan::Retag(_)))].fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!(
                        copies = n,
                        source = from_desc.map_or_else(|| unsafe { from_location.Anonymous.PlacedFootprint.Footprint.Format.0 as u32 }, |d| d.Format.0 as u32),
                        twin = twin_format.0 as u32,
                        through_a_buffer = middle.is_some(),
                        "a copy into a placed twin of another format family (#452)"
                    );
                }
            }
            crate::texture::host_written_view(twin);
            crate::texture::host_write_listed(list, twin);
            ensure_state(list, twin, COPY_DEST);
            let mut location = dst;
            location.resource = other.as_raw().cast_const().cast();
            location.footprint.offset = u64::from(host_sub);
            let to_location: D3D12_TEXTURE_COPY_LOCATION = unsafe { std::ptr::read((&raw const location).cast()) };
            let mut barrier = |b: &[_]| unsafe { crate::barstat::rb(&list.list, b) };
            unsafe {
                twin_record(
                    &list.list,
                    &mut barrier,
                    &to_location,
                    [x, y, z],
                    &from_location,
                    host_box,
                    plan,
                    middle.as_ref(),
                )
            };
        }
        #[cfg(feature = "diagnostics")]
        {
            laps.lap(4);
            laps.done(|| format!("copy to {:?} kind {} from {:?} kind {}", dst.resource, dst.kind, src.resource, src.kind));
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, x, y, z, src, source_box);
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn read_back(
    list: &crate::host::HostList,
    dst: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("LEILA_READ_BACK").is_none_or(|v| v != "0")) {
        return Err("switched off");
    }
    if dst.kind != FOOTPRINT || src.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    let host = crate::host::host().ok_or("no host")?;
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    let extent = if let Some(&[left, top, front, right, bottom, back]) = unsafe { source_box.as_ref() } {
        if right <= left || bottom <= top || back <= front { return Ok(()); }
        [right - left, bottom - top, back - front]
    } else {
        let mut layout = windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0;
        let sub = src.footprint.offset as u32;
        let desc = unsafe { texture.GetDesc() };
        unsafe { host.device.GetCopyableFootprints(&desc, sub, 1, 0, Some(&mut layout), None, None, Some(&mut total)) };
        if total == u64::MAX || desc.MipLevels == 0 { return Err("invalid source subresource"); }
        let level = sub % u32::from(desc.MipLevels);
        let width = u32::try_from((desc.Width >> level).max(1)).map_err(|_| "source too wide")?;
        let height = (desc.Height >> level).max(1);
        [layout.Footprint.Width.min(width), layout.Footprint.Height.min(height), layout.Footprint.Depth]
    };
    let (footprint, size, offset, shape) = dst.footprint.readback_region([x, y, z], extent)
        .ok_or("invalid destination readback region")?;
    let data = buffer_range(dst.resource, offset, shape.guest_bytes() as u64).ok_or("a destination outside its buffer")?;
    let buffer = host.read_back(size).ok_or("no read-back buffer")?;
    list.twin_use(src.resource, false, false);
    if crate::texture::title_written(texture) {
        crate::texture::upload(list, src.resource, texture);
    }
    ensure_state(list, src.resource, COPY_SOURCE);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.resource().as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {} slices of {} rows of {} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, offset, shape.depth, shape.rows, shape.row
        )
    });
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.defer_read_back(buffer, data, shape);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    #[cfg(windows)]
    with_state(this, |_, state| state.wrote());
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOLVE_MODE_AVERAGE, ID3D12GraphicsCommandList1,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::Interface;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        list.twin_use(dst, false, true);
        list.twin_use(src, false, false);
        crate::texture::card_writes(list, dst, to, Some(dst_sub));
        ensure_state(list, dst, RESOLVE_DEST);
        ensure_state(list, src, RESOLVE_SOURCE);
        crate::texture::host_written(dst);
        crate::texture::host_write_listed(list, dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = if crate::resource::stands_in(dst) { a.Format } else { DXGI_FORMAT(format as i32) };
            if (a.Width, a.Height) == (b.Width, b.Height) {
                list.list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format);
            } else if let Ok(list1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: a.Width.min(b.Width) as i32,
                    bottom: a.Height.min(b.Height) as i32,
                };
                list1.ResolveSubresourceRegion(
                    to,
                    dst_sub,
                    0,
                    0,
                    from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_sub, src, src_sub, format);
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(windows)]
fn clear_lost(why: usize, handle: u64, resource: This) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LOST: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    const WHY: [&str; 3] = ["no host list", "no view at the handle", "no host texture"];
    let n = LOST[why].fetch_add(1, Relaxed) + 1;
    if n == 1 || n.is_multiple_of(4096) {
        tracing::warn!(
            depth = why >= 3,
            why = WHY[why % 3],
            lost = n,
            handle = format_args!("{handle:#x}"),
            resource = ?resource,
            "a clear the host never did"
        );
    }
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    with_state(this, |_, state| state.wrote());
    #[cfg(windows)]
    {
        let Some(list) = host_list(this) else {
            return clear_lost(0, handle, std::ptr::null());
        };
        let Some(record) = crate::descriptor::rtv_record(handle) else {
            return clear_lost(1, handle, std::ptr::null());
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return clear_lost(2, handle, record.resource);
        };
        let Some(color) = (unsafe { color.as_ref() }) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const RENDER_TARGET: u32 = 0x4;
        let rtv = host.rtv(Some(texture), record.desc().as_ref());
        let whole = rects.is_none() && crate::alias_rt::whole_one_level(texture);
        unsafe {
            if let Some((_, before)) =
                crate::alias_rt::whole_init(whole, || list.transition(record.resource, RENDER_TARGET))
            {
                use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
                crate::barstat::rb(&list.list, &[crate::host::transition(
                    texture,
                    State(before as i32),
                    State(RENDER_TARGET as i32),
                )]);
            }
            list.flush_activations();
            list.list.ClearRenderTargetView(rtv, color, rects);
        }
        list.target_written(record.resource);
    }
    #[cfg(not(windows))]
    let _ = (this, handle, color, count, rects);
}

extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
        let flags = flags as i32 & 3;
        if flags == 0 {
            return;
        }
        with_state(this, |_, state| state.wrote());
        let Some(list) = host_list(this) else {
            return clear_lost(3, handle, std::ptr::null());
        };
        let Some(record) = crate::descriptor::dsv_record(handle) else {
            return clear_lost(4, handle, std::ptr::null());
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return clear_lost(5, handle, record.resource);
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const DEPTH_WRITE: u32 = 0x10;
        list.twin_use(record.resource, false, true);
        let whole = rects.is_none()
            && crate::alias_rt::whole_one_level(texture)
            && (flags == 3 || (flags == 1 && !crate::alias_rt::has_stencil(texture)));
        crate::alias_rt::whole_init(whole, || ensure_state(list, record.resource, DEPTH_WRITE));
        if crate::resource::depth_and_unordered(record.resource) {
            crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let dsv = host.dsv(texture, record.depth_desc().as_ref());
        unsafe {
            list.list
                .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(flags), depth, stencil, rects)
        };
    }
    #[cfg(not(windows))]
    let _ = (this, handle, flags, depth, stencil, count, rects);
}

#[derive(Clone, Copy)]
enum ClearValues {
    Uint([u32; 4]),
    Float([f32; 4]),
}

extern "system" fn clear_uav_uint(
    this: This,
    _gpu: u64,
    cpu: u64,
    resource: This,
    values: *const [u32; 4],
    count: u32,
    rects: *const Rect,
) {
    if let Some(&values) = unsafe { values.as_ref() } {
        clear_uav(this, cpu, resource, ClearValues::Uint(values), count, rects);
    }
}

extern "system" fn clear_uav_float(
    this: This,
    _gpu: u64,
    cpu: u64,
    resource: This,
    values: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    if let Some(&values) = unsafe { values.as_ref() } {
        clear_uav(
            this,
            cpu,
            resource,
            ClearValues::Float(values),
            count,
            rects,
        );
    }
}

fn clear_uav(
    this: This,
    cpu: u64,
    resource: This,
    values: ClearValues,
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::RECT;
        let Some(crate::descriptor::View::Unordered(viewed, _, desc)) =
            crate::descriptor::view(cpu)
        else {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    cpu,
                    "a clear of an unordered access view not recorded here: not done"
                )
            });
            return;
        };
        let resource = if resource.is_null() {
            viewed
        } else {
            resource as usize
        };
        let rects: Vec<RECT> = if count > 0 && !rects.is_null() {
            unsafe { std::slice::from_raw_parts(rects.cast::<RECT>(), count as usize) }.to_vec()
        } else {
            Vec::new()
        };
        external(
            this,
            Box::new(move |list| clear_uav_on_host(list, resource as This, desc, values, &rects)),
        );
    }
    #[cfg(not(windows))]
    let _ = (this, cpu, resource, values, count, rects);
}

#[cfg(windows)]
struct ClearViews {
    shader: windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap,
    cpu: windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap,
    step: u32,
    next: u32,
}

#[cfg(windows)]
impl ClearViews {
    const SLOTS: u32 = 4096;
}

#[cfg(windows)]
fn clear_uav_on_host(
    list: &crate::host::HostList,
    resource: This,
    desc: Option<[u32; 10]>,
    values: ClearValues,
    rects: &[windows::Win32::Foundation::RECT],
) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
        D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        D3D12_GPU_DESCRIPTOR_HANDLE,
    };
    static VIEWS: std::sync::Mutex<Option<ClearViews>> = std::sync::Mutex::new(None);
    const UNORDERED: u32 = 0x8;
    let Some(host) = crate::host::host() else {
        return false;
    };
    if crate::resource::host_resource(resource).is_none() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("a clear of a buffer's unordered access view: not done"));
        return false;
    }
    if crate::external::prepare_input(list, resource).is_none() {
        return false;
    }
    let Some((texture, state)) = crate::external::host_texture(list, resource, UNORDERED) else {
        return false;
    };
    if state != UNORDERED {
        return false;
    }
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if views.is_none() {
        let heap = |flags| {
            unsafe {
                host.device.CreateDescriptorHeap::<windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap>(
                    &D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: ClearViews::SLOTS,
                        Flags: flags,
                        NodeMask: 0,
                    },
                )
            }
        };
        match (
            heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE),
            heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE),
        ) {
            (Ok(shader), Ok(cpu)) => {
                let step = unsafe {
                    host.device
                        .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                };
                *views = Some(ClearViews {
                    shader,
                    cpu,
                    step,
                    next: 0,
                });
            }
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(error = %e, "clears of unordered access views: no heap for their views");
                return false;
            }
        }
    }
    let Some(v) = views.as_mut() else {
        return false;
    };
    let offset = (v.next % ClearViews::SLOTS) * v.step;
    v.next = v.next.wrapping_add(1);
    let desc = desc.map(|d| crate::descriptor::host::uav_desc(&d));
    let desc = desc.as_ref().map(std::ptr::from_ref);
    unsafe {
        let at = |heap: &windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap| {
            D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + offset as usize,
            }
        };
        let (shader_cpu, cpu) = (at(&v.shader), at(&v.cpu));
        host.device
            .CreateUnorderedAccessView(&texture, None, desc, shader_cpu);
        host.device
            .CreateUnorderedAccessView(&texture, None, desc, cpu);
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: v.shader.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(offset),
        };
        list.list.SetDescriptorHeaps(&[Some(v.shader.clone())]);
        match values {
            ClearValues::Uint(values) => list
                .list
                .ClearUnorderedAccessViewUint(gpu, cpu, &texture, &values, rects),
            ClearValues::Float(values) => list
                .list
                .ClearUnorderedAccessViewFloat(gpu, cpu, &texture, &values, rects),
        }
    }
    crate::external::output_written(resource);
    true
}

extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && dst != 0
        && src != 0
    {
        let len = len as usize;
        if list.place_copy(dst as usize, src as usize, len) {
            with_state(this, |_, state| state.copied());
            return;
        }
        list.defer(move || {
            if crate::texture::committed(src as *const u8, len)
                && crate::texture::committed(dst as *const u8, len)
            {
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (this, dst, src, len);
}

extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    count_dispatch();
    #[cfg(windows)]
    with_state(this, |list, s| s.dispatch(list, x, y, z, flags));
    #[cfg(not(windows))]
    let _ = (this, x, y, z, flags);
}

extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    #[cfg(windows)]
    if let Some((list, direct)) = occlusion_list(this, kind) {
        if direct {
            list.flush_indirect();
        }
        list.queries.lock().unwrap_or_else(|e| e.into_inner()).begin(list, heap, kind, index, direct);
    }
    let _ = (this, heap, kind, index);
}

extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    #[cfg(windows)]
    if let Some((list, direct)) = occlusion_list(this, kind) {
        if direct {
            list.flush_indirect();
        }
        list.queries.lock().unwrap_or_else(|e| e.into_inner()).end(list, heap, kind, index);
    }
    let _ = (this, heap, kind, index);
}

#[cfg(windows)]
fn occlusion_list<'a>(this: This, kind: u32) -> Option<(&'a crate::host::HostList, bool)> {
    use windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT;
    if kind > 1 || !crate::query::enabled() {
        return None;
    }
    let list = host_list(this)?;
    Some((list, unsafe { list.list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT))
}

extern "system" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    #[cfg(windows)]
    with_state(this, |_, state| state.wrote());
    const OCCLUSION: u32 = 0;
    const BINARY: u32 = 1;
    const TIMESTAMP: u32 = 2;
    const PIPELINE_STATISTICS: u32 = 3;
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    let Some(end) = offset.checked_add(u64::from(count) * bytes) else {
        return;
    };
    if end > size {
        return;
    }
    #[cfg(windows)]
    let measured_occlusion = kind <= BINARY && crate::query::enabled();
    #[cfg(windows)]
    let host = measured_occlusion.then(|| host_list_held(this)).flatten();
    #[cfg(windows)]
    if measured_occlusion && count != 0
        && let Some(list) = host
    {
        list.queries.lock().unwrap_or_else(|e| e.into_inner()).hold_destination(buffer);
    }
    let _ = (heap, first);
    for i in 0..u64::from(count) {
        for piece in 0..bytes / 8 {
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            #[cfg(windows)]
            let what = if measured_occlusion {
                let visible = if kind == BINARY { 1 } else { 1 << 20 };
                let slot = host.zip(first.checked_add(i as u32)).and_then(|(list, index)| {
                    list.queries.lock().unwrap_or_else(|e| e.into_inner()).result_slot(heap, index)
                });
                slot.map_or(Written::OcclusionFallback(visible), |slot| {
                    Written::ResolveOcclusion { slot, kind, visible }
                })
            } else {
                what
            };
            defer_write(this, at as u64, what, 8);
        }
    }
}

static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = allocator_reset as *const ();
    f[9] = object::ignore as *const ();
    Table(f)
};
const _: () = assert!(object::slots(&ALLOCATOR_FUNCTIONS) >= object::console_slots::ALLOCATOR);

extern "system" fn set_pipeline(this: This, pipeline: This) {
    crate::pipeline::bound(pipeline);
    #[cfg(windows)]
    with_binding(this, |state| state.set_pipeline(pipeline));
    #[cfg(not(windows))]
    let _ = this;
}

extern "system" fn sync(this: This, flags: u32, control: u32, address: u64, size: u64) {
    #[cfg(windows)]
    {
        with_state(this, |_, state| state.synced());
        if let Some(list) = host_list(this) {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            #[cfg(feature = "diagnostics")]
            {
                static SEEN: std::sync::Mutex<Vec<(u32, u32, bool)>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let shape = (flags, control, address == 0);
                if seen.len() < 64 && !seen.contains(&shape) {
                    seen.push(shape);
                    tracing::info!(
                        flags = format_args!("{flags:#x}"),
                        control = format_args!("{control:#x}"),
                        address = format_args!("{address:#x}"),
                        size = format_args!("{size:#x}"),
                        "a pipeline sync"
                    );
                }
                crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
            }
            if crate::host::place::narrow_sync() {
                use std::sync::atomic::Ordering::Relaxed;
                if !sync_flags_need_uav(flags) {
                    crate::host::place::NARROW_STATS[7].fetch_add(1, Relaxed);
                    return;
                }
                crate::host::place::NARROW_STATS[8].fetch_add(1, Relaxed);
            }
            title_wait(this, true);
            if wait_needed(this) && !wait_shared(list) {
                let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
                unsafe { crate::barstat::rb(&list.list, &[barrier]) };
            }
        }
    }
    let _ = (this, flags, control, address, size);
}

extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

#[cfg(windows)]
use crate::upload::Upload;

#[cfg(not(windows))]
struct Upload(Vec<u8>);

#[cfg(not(windows))]
impl Upload {
    fn new(len: usize) -> Option<Upload> {
        Some(Upload(vec![0; len]))
    }
    fn start(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    let at = unsafe { start.add(start.align_offset(align)) };
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    at
}

extern "system" fn sample_mask_x(this: This, mask: u64) {
    #[cfg(windows)]
    with_binding(this, |s| s.set_sample_mask(mask));
    #[cfg(not(windows))]
    let _ = this;
    use std::sync::atomic::{AtomicBool, Ordering};
    static SEEN: AtomicBool = AtomicBool::new(false);
    if mask != u64::MAX && !SEEN.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            mask = format_args!("{mask:#018x}"),
            "a sample mask that leaves samples out: masked draws discard those pixels"
        );
    }
}

extern "system" fn ignored_state(_: This) {}

struct Noted {
    last: std::sync::atomic::AtomicU64,
    any: std::sync::atomic::AtomicBool,
    seen: std::sync::Mutex<Vec<u64>>,
}

impl Noted {
    const fn new() -> Noted {
        Noted {
            last: std::sync::atomic::AtomicU64::new(0),
            any: std::sync::atomic::AtomicBool::new(false),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn first(&self, value: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.any.load(Relaxed) && self.last.load(Relaxed) == value {
            return false;
        }
        self.last.store(value, Relaxed);
        self.any.store(true, Relaxed);
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= 8 || seen.contains(&value) {
            return false;
        }
        seen.push(value);
        true
    }
}

extern "system" fn depth_force_z_order_x(_: This, force: i32) {
    static NOTED: Noted = Noted::new();
    if NOTED.first(force as u32 as u64) {
        tracing::warn!(
            force,
            "SetPixelShaderDepthForceZOrderX: a depth order the host does not apply"
        );
    }
}

extern "system" fn shading_rate(_: This, rate: u32, combiners: *const [u32; 2]) {
    static NOTED: Noted = Noted::new();
    let [first, second] = unsafe { combiners.as_ref() }.copied().unwrap_or([0, 0]);
    let setting =
        u64::from(rate) | u64::from(first & 0xffff) << 16 | u64::from(second & 0xffff) << 32;
    if setting != 0 && NOTED.first(setting) {
        tracing::warn!(
            rate = format_args!("{rate:#x}"),
            combiners = ?[first, second],
            "RSSetShadingRate: a shading rate the host does not apply"
        );
    }
}

#[cfg(windows)]
mod state {
    use super::{This, with_binding, with_set_state, with_state};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "system" fn topology(this: This, topology: u32) {
        with_set_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        with_set_state(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_set_state(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        with_set_state(this, |list, s| {
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        with_set_state(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
        with_set_state(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_binding(this, |s| s.set_heaps(items(heaps, count)));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        with_binding(this, |s| s.set_table(true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        with_binding(this, |s| s.set_table(false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_binding(this, |s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(true, slot, items(values, count), offset));
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_binding(this, |s| s.set_constants(false, slot, items(values, count), offset));
    }
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        with_binding(this, |s| s.set_view(true, slot, address));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        with_binding(this, |s| s.set_view(false, slot, address));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        with_binding(this, |s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        with_binding(this, |s| {
            if views.is_null() {
                s.clear_vertex_buffers(start, count);
            } else {
                s.set_vertex_buffers(start, items(views, count));
            }
        });
    }
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let mut range_buf = [0u64; 8];
        let handles_vec: Vec<u64>;
        let handles: &[u64] = if one_range != 0 && !handles.is_null() {
            let first = unsafe { *handles };
            let n = count as usize;
            if n <= range_buf.len() {
                for (i, slot) in range_buf[..n].iter_mut().enumerate() {
                    *slot = first + 128 * i as u64;
                }
                &range_buf[..n]
            } else {
                handles_vec = (0..u64::from(count)).map(|i| first + 128 * i).collect();
                &handles_vec
            }
        } else {
            items(handles, count)
        };
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_set_state(this, |list, s| s.set_targets(list, handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        super::count_dispatch();
        with_state(this, |list, s| s.dispatch(list, x, y, z, 0));
    }
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        super::count_draw();
        with_state(this, |list, s| s.dispatch_mesh(list, [x, y, z]));
    }
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        super::count_draw();
        if indirect != 0 {
            if let Some(list) = super::host_list(this) {
                list.taint_queries();
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("indirect mesh dispatches dropped"));
            return;
        }
        with_state(this, |list, s| s.dispatch_mesh(list, [x, 1, 1]));
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state(this, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

#[cfg(not(windows))]
mod state {
    pub(super) use super::dispatch;
    pub(super) use super::draw;
    pub(super) use super::draw as draw_indexed;
    pub(super) use super::draw as dispatch_mesh;
    pub(super) use super::draw as dispatch_mesh_x;
    pub(super) use super::ignored_state as blend_factor;
    pub(super) use super::ignored_state as compute_constant;
    pub(super) use super::ignored_state as compute_constants;
    pub(super) use super::ignored_state as compute_table;
    pub(super) use super::ignored_state as compute_view;
    pub(super) use super::ignored_state as graphics_constant;
    pub(super) use super::ignored_state as graphics_constants;
    pub(super) use super::ignored_state as graphics_table;
    pub(super) use super::ignored_state as graphics_view;
    pub(super) use super::ignored_state as heaps;
    pub(super) use super::ignored_state as index_buffer;
    pub(super) use super::ignored_state as scissors;
    pub(super) use super::ignored_state as stencil_ref;
    pub(super) use super::ignored_state as depth_bounds;
    pub(super) use super::ignored_state as targets;
    pub(super) use super::ignored_state as topology;
    pub(super) use super::ignored_state as vertex_buffers;
    pub(super) use super::ignored_state as viewports;
}

fn count_draw() {
    DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    DRAWS_EVER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

static DRAWS_EVER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn draws_ever() -> u64 {
    DRAWS_EVER.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(windows))]
extern "system" fn draw(_: This) {
    count_draw();
}

fn indirect_record_bytes(args: &[[u32; 4]], stride: u32, max: u32) -> Option<u64> {
    let [[kind, ..]] = args else {
        return None;
    };
    let minimum = match *kind {
        0 => 16,
        1 => 20,
        2 | 10 | 105 => 12,
        _ => return None,
    };
    (max != 0 && stride >= minimum && stride.is_multiple_of(4))
        .then(|| u64::from(stride) * u64::from(max))
}

fn indirect_buffer_address(base: u64, width: u64, offset: u64, bytes: u64) -> Option<u64> {
    if bytes == 0 || !offset.is_multiple_of(4) || offset.checked_add(bytes)? > width {
        return None;
    }
    let address = base.checked_add(offset)?;
    address.checked_add(bytes)?;
    Some(address)
}

extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    count_draw();
    if max == 0 {
        return;
    }
    let Some((stride, args)) = crate::signature::layout(signature) else {
        #[cfg(windows)]
        if let Some(list) = host_list(this) {
            list.taint_queries();
        }
        return;
    };
    let address = indirect_record_bytes(args, stride, max).and_then(|bytes| {
        crate::resource::buffer_bytes(arguments)
            .and_then(|(p, width)| indirect_buffer_address(p as u64, width, offset, bytes))
    });
    let counter = crate::resource::buffer_bytes(count)
        .and_then(|(p, width)| indirect_buffer_address(p as u64, width, count_offset, 4));
    let mut ran = false;
    #[cfg(windows)]
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        with_state_on(host_list_held(this), this, "execute_indirect", |list, s| {
            ran = s.execute_indirect(list, (kind, stride, max), address, counter);
        });
    } else {
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: argument range valid {}, count range valid {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if ran {
        return;
    }
    #[cfg(windows)]
    if let Some(list) = host_list(this) {
        list.taint_queries();
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::info!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution dropped (first time for this signature)"
        );
    }
}

pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}
#[cfg(not(windows))]
extern "system" fn dispatch(_: This) {
    count_dispatch();
}
static DRAWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DISPATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn take_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (DRAWS.swap(0, Relaxed), DISPATCHES.swap(0, Relaxed))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    wide: bool,
}

impl ValueWait {
    pub(crate) fn met(&self) -> bool {
        #[cfg(all(windows, feature = "diagnostics"))]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let bytes = if self.wide { 8 } else { 4 };
        if self.address == 0 {
            return true;
        }
        static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ASK.get_or_init(|| std::env::var_os("LEILA_WAIT_ASK").is_some_and(|v| v == "1"))
            && !crate::texture::committed(self.address as *const u8, bytes)
        {
            return true;
        }
        let mut raw = [0u8; 8];
        if !crate::host::read_into(self.address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    #[cfg(windows)]
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.wide { 8 } else { 4 })
    }

    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let (value, reference) = if self.wide {
            (value, self.reference)
        } else {
            (value & 0xFFFF_FFFF, self.reference & 0xFFFF_FFFF)
        };
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

static VALUE_WAITS: std::sync::Mutex<Vec<(usize, ValueWait)>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn unmet_waits(lists: &[This]) -> Vec<ValueWait> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut unmet = Vec::new();
    waits.retain(|&(list, wait)| {
        if !lists.iter().any(|&l| l as usize == list) {
            return true;
        }
        if !wait.met() {
            unmet.push(wait);
        }
        false
    });
    unmet
}

#[cfg(windows)]
pub(crate) fn waits_by_list(lists: &[This]) -> Vec<Vec<ValueWait>> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut by = vec![Vec::new(); lists.len()];
    waits.retain(|&(list, wait)| {
        match lists.iter().position(|&l| l as usize == list) {
            Some(i) => {
                by[i].push(wait);
                false
            }
            None => true,
        }
    });
    by
}

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, wide: bool) {
    let wait = ValueWait {
        address,
        comparison,
        reference,
        wide,
    };
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
        tracing::info!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            wide,
            met = wait.met(),
            "a list waits for a memory value"
        );
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} wide {wide} met {}",
                wait.met()
            )
        });
    }
    #[cfg(windows)]
    if crate::queue::cuts() {
        cut(this, wait);
        return;
    }
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((this as usize, wait));
}
extern "system" fn wait_value(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, false);
}
extern "system" fn wait_value64(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, true);
}

#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    barriers: *const u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GroupWrites {
    Ended,
    Begun,
    Other,
}

unsafe fn group_barriers(groups: *const u8, count: u32, mut each: impl FnMut(u32, [u32; 4])) -> bool {
    const SIZES: [usize; 3] = [16, 64, 40];
    if groups.is_null() {
        return false;
    }
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    for g in groups {
        let Some(&size) = SIZES.get(g.kind as usize) else { return false };
        if g.count > 0 && g.barriers.is_null() {
            return false;
        }
        for i in 0..g.count as usize {
            each(g.kind, unsafe { g.barriers.add(i * size).cast::<[u32; 4]>().read_unaligned() });
        }
    }
    true
}

unsafe fn group_writes(groups: *const u8, count: u32) -> GroupWrites {
    const UNORDERED: u32 = 0x10;
    let mut found = GroupWrites::Other;
    let known = unsafe {
        group_barriers(groups, count, |_, [_, _, before, after]| {
            if before & UNORDERED != 0 {
                found = GroupWrites::Ended;
            } else if after & UNORDERED != 0 && found == GroupWrites::Other {
                found = GroupWrites::Begun;
            }
        })
    };
    if known { found } else { GroupWrites::Ended }
}

#[cfg(windows)]
fn group_waits(writes: GroupWrites) -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static BIT: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        if let Some(bit) = *BIT.get_or_init(|| crate::ab::bit("LEILA_GROUP_WAITS")) {
            return crate::ab::on(bit) || writes == GroupWrites::Ended;
        }
    }
    match group_waits_set() {
        0 => true,
        1 => writes != GroupWrites::Other,
        _ => writes == GroupWrites::Ended,
    }
}

#[cfg(windows)]
fn group_waits_set() -> u8 {
    static SET: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LEILA_GROUP_WAITS").as_deref() {
        Ok("named") => 1,
        Ok("ended") => 2,
        _ => 0,
    })
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TitleBarrierGroup {
    kind: u32,
    num: u32,
    ptr: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TitleGlobalBarrier {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TitleBufferBarrier {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
    resource: This,
    offset: u64,
    size: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TitleTextureBarrier {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
    layout_before: u32,
    layout_after: u32,
    resource: This,
    subresources: [u32; 6],
    flags: u32,
}

#[cfg(windows)]
const _: () = {
    use windows::Win32::Graphics::Direct3D12::*;
    assert!(size_of::<TitleBarrierGroup>() == size_of::<D3D12_BARRIER_GROUP>());
    assert!(size_of::<TitleGlobalBarrier>() == size_of::<D3D12_GLOBAL_BARRIER>());
    assert!(size_of::<TitleBufferBarrier>() == size_of::<D3D12_BUFFER_BARRIER>());
    assert!(size_of::<TitleTextureBarrier>() == size_of::<D3D12_TEXTURE_BARRIER>());
};

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CompactBarrier {
    kind: u32,
    sync_before: u32,
    sync_after: u32,
    _pad: u32,
    resource: This,
}

pub(crate) enum PackedGroups {
    Skip,
    Global,
    Narrow(Vec<CompactBarrier>),
}

fn buffer_transition_needs_uav(before: u32, after: u32) -> bool {
    const WRITE_STATES: u32 = 0x8 | 0x100 | 0x400;
    before == 0 || after == 0 || ((before | after) & WRITE_STATES) != 0
}

fn sync_flags_need_uav(flags: u32) -> bool {
    const SYNC_MASK: u32 = 0x0000_003F
        | 0x0002_0000
        | 0x0010_0000
        | 0x0100_0000
        | 0x0020_0000
        | 0x0000_0800
        | 0x0000_1000
        | 0x0000_2000
        | 0x0004_0000
        | 0x0040_0000
        | 0x0080_0000;
    flags == 0 || (flags & SYNC_MASK) != 0
}

fn safe_sync(bits: u32) -> u32 {
    const KNOWN: u32 = 0x0180_FFFF;
    let masked = bits & KNOWN;
    if masked == 0 || (bits & !KNOWN & !0x8000_0000) != 0 {
        1
    } else {
        masked
    }
}

fn global_barrier_needs_host(sync_before: u32, sync_after: u32, access_before: u32, access_after: u32) -> bool {
    const NO_ACCESS: u32 = 0x8000_0000;
    const WRITE_ACCESS: u32 = 0x8 | 0x10 | 0x20 | 0x100 | 0x400 | 0x1000 | 0x8000;
    if sync_before == 0 || sync_after == 0 {
        return false;
    }
    access_before == 0
        || access_after == 0
        || access_before == NO_ACCESS
        || access_after == NO_ACCESS
        || ((access_before | access_after) & WRITE_ACCESS) != 0
}

fn buffer_barrier_needs_host(sync_before: u32, sync_after: u32, access_before: u32, access_after: u32) -> bool {
    const NO_ACCESS: u32 = 0x8000_0000;
    const WRITE_ACCESS: u32 = 0x10 | 0x100 | 0x400 | 0x8000;
    if sync_before == 0 || sync_after == 0 {
        return false;
    }
    access_before == 0
        || access_after == 0
        || access_before == NO_ACCESS
        || access_after == NO_ACCESS
        || ((access_before | access_after) & WRITE_ACCESS) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextureBarrierKind {
    Skip,
    UavOnly,
    ScopedGlobal,
}

fn classify_texture_barrier(
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
) -> TextureBarrierKind {
    const NO_ACCESS: u32 = 0x8000_0000;
    const UAV_ACCESS: u32 = 0x10;
    const NON_UAV_WRITE: u32 = 0x8 | 0x20 | 0x400 | 0x1000;
    if sync_before == 0 || sync_after == 0 {
        return TextureBarrierKind::Skip;
    }
    if access_before == NO_ACCESS
        || access_after == NO_ACCESS
        || access_before == 0
        || access_after == 0
        || ((access_before | access_after) & NON_UAV_WRITE) != 0
    {
        return TextureBarrierKind::ScopedGlobal;
    }
    if access_before == UAV_ACCESS && access_after == UAV_ACCESS {
        return TextureBarrierKind::UavOnly;
    }
    if ((access_before | access_after) & UAV_ACCESS) != 0 {
        return TextureBarrierKind::ScopedGlobal;
    }
    TextureBarrierKind::Skip
}

fn push_scoped_global(out: &mut Vec<CompactBarrier>, sync_before: u32, sync_after: u32) {
    let sb = safe_sync(sync_before);
    let sa = safe_sync(sync_after);
    if !out.iter().any(|c| c.kind == 0 && c.sync_before == sb && c.sync_after == sa) {
        out.push(CompactBarrier {
            kind: 0,
            sync_before: sb,
            sync_after: sa,
            _pad: 0,
            resource: std::ptr::null(),
        });
    }
}

pub(crate) fn pack_barrier_groups(count: u32, groups: *const u8) -> PackedGroups {
    if count == 0 {
        return PackedGroups::Skip;
    }
    if groups.is_null() || count > 256 {
        return PackedGroups::Global;
    }
    let mut out = Vec::new();
    let group_ptr = groups.cast::<TitleBarrierGroup>();
    for g in 0..count as usize {
        let group = unsafe { group_ptr.add(g).read_unaligned() };
        if group.num == 0 {
            continue;
        }
        if group.ptr.is_null() || group.num > 4096 {
            return PackedGroups::Global;
        }
        match group.kind {
            0 => {
                let p = group.ptr.cast::<TitleGlobalBarrier>();
                for i in 0..group.num as usize {
                    let b = unsafe { p.add(i).read_unaligned() };
                    if global_barrier_needs_host(b.sync_before, b.sync_after, b.access_before, b.access_after) {
                        push_scoped_global(&mut out, b.sync_before, b.sync_after);
                    }
                }
            }
            1 => {
                let p = group.ptr.cast::<TitleTextureBarrier>();
                for i in 0..group.num as usize {
                    let b = unsafe { p.add(i).read_unaligned() };
                    match classify_texture_barrier(b.sync_before, b.sync_after, b.access_before, b.access_after) {
                        TextureBarrierKind::Skip => {}
                        TextureBarrierKind::ScopedGlobal => {
                            push_scoped_global(&mut out, b.sync_before, b.sync_after);
                        }
                        TextureBarrierKind::UavOnly => {
                            if b.resource.is_null() {
                                push_scoped_global(&mut out, b.sync_before, b.sync_after);
                            } else {
                                out.push(CompactBarrier {
                                    kind: 1,
                                    sync_before: safe_sync(b.sync_before),
                                    sync_after: safe_sync(b.sync_after),
                                    _pad: 0,
                                    resource: b.resource,
                                });
                            }
                        }
                    }
                }
            }
            2 => {
                let p = group.ptr.cast::<TitleBufferBarrier>();
                for i in 0..group.num as usize {
                    let b = unsafe { p.add(i).read_unaligned() };
                    if buffer_barrier_needs_host(b.sync_before, b.sync_after, b.access_before, b.access_after) {
                        if b.resource.is_null() {
                            return PackedGroups::Global;
                        }
                        out.push(CompactBarrier {
                            kind: 2,
                            sync_before: safe_sync(b.sync_before),
                            sync_after: safe_sync(b.sync_after),
                            _pad: 0,
                            resource: b.resource,
                        });
                    }
                }
            }
            _ => return PackedGroups::Global,
        }
    }
    if out.is_empty() {
        PackedGroups::Skip
    } else {
        PackedGroups::Narrow(out)
    }
}

#[cfg(windows)]
mod bar_scratch {
    use windows::Win32::Graphics::Direct3D12::*;

    use super::{Barrier, This};

    #[derive(Default)]
    pub(super) struct BarScratch {
        pub(super) globals: Vec<D3D12_GLOBAL_BARRIER>,
        pub(super) buffers: Vec<D3D12_BUFFER_BARRIER>,
        pub(super) kept: Vec<ID3D12Resource>,
        pub(super) seen: Vec<(This, u32, u32)>,
        pub(super) uavs: Vec<Barrier>,
        pub(super) groups: Vec<D3D12_BARRIER_GROUP>,
    }

    impl Drop for BarScratch {
        fn drop(&mut self) {
            self.clear();
        }
    }

    impl BarScratch {
        pub(super) fn clear(&mut self) {
            for b in &mut self.buffers {
                unsafe { std::mem::ManuallyDrop::drop(&mut b.pResource) };
            }
            self.buffers.clear();
            self.globals.clear();
            self.kept.clear();
            self.seen.clear();
            self.uavs.clear();
            self.groups.clear();
        }
    }

    thread_local! {
        static SCRATCH: std::cell::RefCell<BarScratch> = std::cell::RefCell::new(BarScratch::default());
    }

    pub(super) struct Guard {
        scratch: BarScratch,
    }

    impl std::ops::Deref for Guard {
        type Target = BarScratch;
        fn deref(&self) -> &BarScratch {
            &self.scratch
        }
    }

    impl std::ops::DerefMut for Guard {
        fn deref_mut(&mut self) -> &mut BarScratch {
            &mut self.scratch
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            self.scratch.clear();
            let scratch = std::mem::take(&mut self.scratch);
            let _ = SCRATCH.try_with(|cell| {
                if let Ok(mut cell) = cell.try_borrow_mut() {
                    *cell = scratch;
                }
            });
        }
    }

    pub(super) fn take() -> Guard {
        Guard { scratch: SCRATCH.with(|cell| cell.replace(BarScratch::default())) }
    }
}

#[cfg(windows)]
pub(crate) fn replay_narrow_barrier_groups(this: This, count: usize, items: *const CompactBarrier) {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;
    with_state(this, |_, state| state.synced());
    if count == 0 || items.is_null() {
        return;
    }
    let Some(list) = host_list(this) else {
        return;
    };
    let slice = unsafe { std::slice::from_raw_parts(items, count) };
    let enhanced = crate::host::host().is_some_and(crate::host::place::enhanced_barriers);
    let mut g = bar_scratch::take();
    let mut need_global_uav = false;
    for &b in slice {
        match b.kind {
            0 => {
                if enhanced {
                    g.globals.push(D3D12_GLOBAL_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC(b.sync_before as i32),
                        SyncAfter: D3D12_BARRIER_SYNC(b.sync_after as i32),
                        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                    });
                } else {
                    need_global_uav = true;
                }
            }
            1 => {
                if crate::resource::is_aliased(b.resource) {
                    if enhanced {
                        let sb = D3D12_BARRIER_SYNC(b.sync_before as i32);
                        let sa = D3D12_BARRIER_SYNC(b.sync_after as i32);
                        if !g.globals.iter().any(|b| b.SyncBefore == sb && b.SyncAfter == sa) {
                            g.globals.push(D3D12_GLOBAL_BARRIER {
                                SyncBefore: sb,
                                SyncAfter: sa,
                                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                            });
                        }
                    } else {
                        need_global_uav = true;
                    }
                    continue;
                }
                let target = crate::resource::twin_resource(b.resource)
                    .or_else(|| crate::resource::host_resource(b.resource));
                if let Some(tex) = target {
                    let raw = tex.as_raw().cast_const().cast();
                    if !g.uavs.iter().any(|h| h.first == raw) {
                        list.keep(tex);
                        g.uavs.push(Barrier {
                            kind: 2,
                            flags: 0,
                            first: raw,
                            second: 0,
                            last: 0,
                        });
                    }
                } else {
                    need_global_uav = true;
                }
            }
            2 => {
                let Some((data, size)) = crate::resource::buffer_bytes(b.resource) else {
                    need_global_uav = true;
                    continue;
                };
                crate::shadow::for_each_overlapping(data as u64, size, |shadow| {
                    let raw = shadow.buffer.as_raw();
                    if !g.kept.iter().any(|r| r.as_raw() == raw) {
                        g.kept.push(shadow.buffer.clone());
                    }
                });
                if g.kept.is_empty() {
                    need_global_uav = true;
                } else {
                    let bar_scratch::BarScratch { kept, buffers, seen, uavs, .. } = &mut *g;
                    for res in kept.drain(..) {
                        let raw = res.as_raw().cast_const().cast();
                        list.keep(&res);
                        if enhanced {
                            let key = (raw, b.sync_before, b.sync_after);
                            if !seen.contains(&key) {
                                seen.push(key);
                                buffers.push(D3D12_BUFFER_BARRIER {
                                    SyncBefore: D3D12_BARRIER_SYNC(b.sync_before as i32),
                                    SyncAfter: D3D12_BARRIER_SYNC(b.sync_after as i32),
                                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                                    pResource: std::mem::ManuallyDrop::new(Some(res)),
                                    Offset: 0,
                                    Size: u64::MAX,
                                });
                            }
                        } else if !uavs.iter().any(|h| h.first == raw) {
                            uavs.push(Barrier {
                                kind: 2,
                                flags: 0,
                                first: raw,
                                second: 0,
                                last: 0,
                            });
                        }
                    }
                }
            }
            _ => need_global_uav = true,
        }
        if need_global_uav {
            break;
        }
    }
    if need_global_uav {
        crate::host::place::NARROW_STATS[3].fetch_add(1, Relaxed);
        let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
        unsafe { list.list.ResourceBarrier(&[barrier]) };
        return;
    }
    let mut emitted_enhanced = false;
    if (!g.globals.is_empty() || !g.buffers.is_empty())
        && let Some(list7) = list.list7()
    {
        let g = &mut *g;
        g.groups.clear();
        if !g.globals.is_empty() {
            g.groups.push(D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: g.globals.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: g.globals.as_ptr(),
                },
            });
        }
        if !g.buffers.is_empty() {
            g.groups.push(D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: g.buffers.len() as u32,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: g.buffers.as_ptr(),
                },
            });
        }
        unsafe { list7.Barrier(&g.groups) };
        emitted_enhanced = true;
    }
    if !emitted_enhanced && (!g.globals.is_empty() || !g.buffers.is_empty()) {
        crate::host::place::NARROW_STATS[3].fetch_add(1, Relaxed);
        let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
        unsafe { list.list.ResourceBarrier(&[barrier]) };
        return;
    }
    if !g.uavs.is_empty() {
        let host = unsafe {
            std::slice::from_raw_parts(g.uavs.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(), g.uavs.len())
        };
        unsafe { list.list.ResourceBarrier(host) };
    }
    crate::host::place::NARROW_STATS[2].fetch_add(1, Relaxed);
}

extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    #[cfg(windows)]
    let writes = if cfg!(feature = "diagnostics") || group_waits_set() != 0 {
        unsafe { group_writes(groups, count) }
    } else {
        GroupWrites::Ended
    };
    #[cfg(all(windows, feature = "diagnostics"))]
    if count > 0 {
        use crate::copystat::C;
        crate::copystat::add(C::WaitsForGroups, 1);
        crate::copystat::add(
            match writes {
                GroupWrites::Ended => C::GroupsEndWrites,
                GroupWrites::Begun => C::GroupsBeginWrites,
                GroupWrites::Other => C::GroupsOther,
            },
            1,
        );
        unsafe { group_barriers(groups, count, crate::copystat::group_barrier) };
        if crate::copystat::barrier_test() & 1 != 0 {
            return;
        }
    }
    #[cfg(windows)]
    if count > 0 {
        if crate::host::place::narrow_groups() {
            if !groups.is_null() {
                match pack_barrier_groups(count, groups) {
                    PackedGroups::Skip => {
                        with_state(this, |_, state| state.synced());
                        crate::host::place::NARROW_STATS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return;
                    }
                    PackedGroups::Narrow(items) => {
                        replay_narrow_barrier_groups(this, items.len(), items.as_ptr());
                        return;
                    }
                    PackedGroups::Global => {
                        crate::host::place::NARROW_STATS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            } else {
                crate::host::place::NARROW_STATS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if let Some(list) = host_list(this) {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            with_state(this, |_, state| state.synced());
            if !crate::host::place::narrow_groups() && !group_waits(writes) {
                return;
            }
            title_wait(this, true);
            if wait_needed(this) && !wait_shared(list) {
                let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
                unsafe { crate::barstat::rb(&list.list, &[barrier]) };
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (this, count, groups);
}

extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    defer_write(this, address, Written::Value(u64::from(value)), 4);
    value_written(this, address, u64::from(value));
}
extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    defer_write(this, address, what, 8);
    if let Written::Value(value) = what {
        value_written(this, address, value);
    }
}

fn value_written(this: This, address: u64, value: u64) {
    #[cfg(windows)]
    {
        if address == 0 || this.is_null() {
            return;
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = value;
        #[cfg(feature = "diagnostics")]
        if let Some(host) = host_list(this) {
            crate::capture::op(std::ptr::from_ref(host) as usize, || {
                format!("WRITE VALUE at {address:#x} value {value:#x}")
            });
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("LEILA_CUT_WRITES").is_some_and(|v| v == "1"))
            || !crate::queue::cuts()
        {
            return;
        }
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(current) = list.host.as_ref() else {
            return;
        };
        let Some(fresh) = fresh_list() else {
            return;
        };
        current.close();
        if let Some(done) = list.host.replace(fresh) {
            let waits = std::mem::take(&mut list.gate);
            list.earlier.push(Part { waits, host: done });
        }
        if let Some(host) = list.host.as_ref() {
            list.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replay(host);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, address, value);
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    #[cfg(windows)]
    if let Some(list) = host_list(this) {
        list.defer_write(address as *mut u8, what, bytes);
        return;
    }
    let _ = this;
    what.write(address as *mut u8, bytes);
}

const METHODS: [(usize, *const ()); 55] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),
    (8, list_type as *const ()),
    (9, close as *const ()),
    (10, reset as *const ()),
    (11, clear_state as *const ()),
    (12, state::draw as *const ()),
    (13, state::draw_indexed as *const ()),
    (14, state::dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, state::topology as *const ()),
    (21, state::viewports as *const ()),
    (22, state::scissors as *const ()),
    (23, state::blend_factor as *const ()),
    (24, state::stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (32, state::heaps as *const ()),
    (33, ignored_state as *const ()),
    (34, ignored_state as *const ()),
    (35, state::compute_table as *const ()),
    (36, state::graphics_table as *const ()),
    (37, state::compute_constant as *const ()),
    (38, state::graphics_constant as *const ()),
    (39, state::compute_constants as *const ()),
    (40, state::graphics_constants as *const ()),
    (41, state::compute_view as *const ()),
    (42, state::graphics_view as *const ()),
    (43, state::compute_view as *const ()),
    (44, state::graphics_view as *const ()),
    (45, state::compute_view as *const ()),
    (46, state::graphics_view as *const ()),
    (47, state::index_buffer as *const ()),
    (48, state::vertex_buffers as *const ()),
    (50, state::targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (53, clear_uav_uint as *const ()),
    (54, clear_uav_float as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, state::depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (73, depth_force_z_order_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (124, shading_rate as *const ()),
    (127, state::dispatch_mesh as *const ()),
];
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (78, dispatch_x as *const ()),
    (98, state::dispatch_mesh_x as *const ()),
    (99, driver_hint as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, reset_x as *const ()),
];

const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, sample_mask_x as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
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

static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));
const _: () = assert!(object::slots(&LIST_FUNCTIONS) >= object::console_slots::LIST);
const _: () = assert!(object::slots(&NEWER_LIST_FUNCTIONS) >= object::console_slots::LIST);
#[cfg(windows)]
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
#[cfg(windows)]
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));
#[cfg(windows)]
const _: () = assert!(object::slots(&THIN_FUNCTIONS) >= object::console_slots::LIST);
#[cfg(windows)]
const _: () = assert!(object::slots(&NEWER_THIN_FUNCTIONS) >= object::console_slots::LIST);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uav_barriers_fold() {
        let on = |r: usize| Barrier { first: r as This, ..UAV_BARRIER };
        let moved = |r: usize| Barrier { kind: 0, first: r as This, ..UAV_BARRIER };
        let kinds = |host: &[Barrier]| host.iter().map(|b| (b.kind, b.first as usize)).collect::<Vec<_>>();

        let mut host = [moved(1), on(2), UAV_BARRIER, moved(3), UAV_BARRIER];
        let (n, all) = fold_uavs(&mut host, true, false);
        assert_eq!((kinds(&host[..n]), all), (vec![(0, 1), (0, 3)], true));

        let mut host = [on(2), moved(1), on(4)];
        let (n, all) = fold_uavs(&mut host, true, false);
        assert_eq!((kinds(&host[..n]), all), (vec![(2, 2), (0, 1), (2, 4)], false));
        let (n, all) = fold_uavs(&mut host, true, true);
        assert_eq!((kinds(&host[..n]), all), (vec![(0, 1)], true));

        let mut host = [on(2), UAV_BARRIER, moved(1)];
        let (n, all) = fold_uavs(&mut host, false, true);
        assert_eq!((kinds(&host[..n]), all), (vec![(0, 1)], false));
    }
    use crate::object::slot;

    #[test]
    fn newer_list_slots_are_where_the_console_puts_them() {
        let at = |offset: usize| NEWER_LIST_FUNCTIONS.0[offset / 8];
        #[rustfmt::skip]
        let slots = [
            (0x0, list_query as *const (), "QueryInterface"),
            (0x8, object::add_ref as *const (), "AddRef"),
            (0x10, list_release as *const (), "Release"),
            (0x38, object::parent_device as *const (), "GetDevice"),
            (0x40, list_type as *const (), "GetType"),
            (0x48, close as *const (), "Close"),
            (0x50, reset as *const (), "Reset"),
            (0x58, clear_state as *const (), "ClearState"),
            (0x60, state::draw as *const (), "DrawInstanced"),
            (0x68, state::draw_indexed as *const (), "DrawIndexedInstanced"),
            (0x70, state::dispatch as *const (), "Dispatch"),
            (0x78, copy_buffer_region as *const (), "CopyBufferRegion"),
            (0x80, copy_texture_region as *const (), "CopyTextureRegion"),
            (0x88, copy_resource as *const (), "CopyResource"),
            (0x98, resolve as *const (), "ResolveSubresource"),
            (0xa0, state::topology as *const (), "IASetPrimitiveTopology"),
            (0xa8, state::viewports as *const (), "RSSetViewports"),
            (0xb0, state::scissors as *const (), "RSSetScissorRects"),
            (0xb8, state::blend_factor as *const (), "OMSetBlendFactor"),
            (0xc0, state::stencil_ref as *const (), "OMSetStencilRef"),
            (0xc8, set_pipeline as *const (), "SetPipelineState"),
            (0xd0, barrier as *const (), "ResourceBarrier"),
            (0xe0, begin_query as *const (), "BeginQuery"),
            (0xe8, end_query as *const (), "EndQuery"),
            (0xf0, resolve_queries as *const (), "ResolveQueryData"),
            (0x100, state::heaps as *const (), "SetDescriptorHeaps"),
            (0x108, ignored_state as *const (), "SetComputeRootSignature"),
            (0x110, ignored_state as *const (), "SetGraphicsRootSignature"),
            (0x118, state::compute_table as *const (), "SetComputeRootDescriptorTable"),
            (0x120, state::graphics_table as *const (), "SetGraphicsRootDescriptorTable"),
            (0x128, state::compute_constant as *const (), "SetComputeRoot32BitConstant"),
            (0x130, state::graphics_constant as *const (), "SetGraphicsRoot32BitConstant"),
            (0x138, state::compute_constants as *const (), "SetComputeRoot32BitConstants"),
            (0x140, state::graphics_constants as *const (), "SetGraphicsRoot32BitConstants"),
            (0x148, state::compute_view as *const (), "SetComputeRootConstantBufferView"),
            (0x150, state::graphics_view as *const (), "SetGraphicsRootConstantBufferView"),
            (0x158, state::compute_view as *const (), "SetComputeRootShaderResourceView"),
            (0x160, state::graphics_view as *const (), "SetGraphicsRootShaderResourceView"),
            (0x168, state::compute_view as *const (), "SetComputeRootUnorderedAccessView"),
            (0x170, state::graphics_view as *const (), "SetGraphicsRootUnorderedAccessView"),
            (0x178, state::index_buffer as *const (), "IASetIndexBuffer"),
            (0x180, state::vertex_buffers as *const (), "IASetVertexBuffers"),
            (0x190, state::targets as *const (), "OMSetRenderTargets"),
            (0x198, clear_dsv as *const (), "ClearDepthStencilView"),
            (0x1a0, clear_rtv as *const (), "ClearRenderTargetView"),
            (0x1a8, clear_uav_uint as *const (), "ClearUnorderedAccessViewUint"),
            (0x1b0, clear_uav_float as *const (), "ClearUnorderedAccessViewFloat"),
            (0x1e8, execute_indirect as *const (), "ExecuteIndirect"),
            (0x1f0, copy_memory as *const (), "CopyMemoryToMemoryX"),
            (0x230, state::depth_bounds as *const (), "OMSetDepthBoundsX"),
            (0x238, write32 as *const (), "Write32BitValueBottomOfPipeX"),
            (0x240, write64 as *const (), "Write64BitValueBottomOfPipeX"),
            (0x248, wait_value as *const (), "Wait32BitValueX"),
            (0x250, wait_value64 as *const (), "Wait64BitValueX"),
            (0x258, depth_force_z_order_x as *const (), "SetPixelShaderDepthForceZOrderX"),
            (0x280, dispatch_x as *const (), "DispatchX"),
            (0x2a8, copy_texture_region_x as *const (), "CopyTextureRegionX"),
            (0x2b0, copy_resource_x as *const (), "CopyResourceX"),
            (0x320, state::dispatch_mesh_x as *const (), "DispatchMeshX"),
            (0x328, driver_hint as *const (), "DriverHintX"),
            (0x3f0, shading_rate as *const (), "RSSetShadingRate"),
            (0x408, state::dispatch_mesh as *const (), "DispatchMesh"),
            (0x418, sync as *const (), "SyncTopOfPipeX"),
            (0x420, sync as *const (), "SyncBottomOfPipeX"),
            (0x458, reset_x as *const (), "ResetX"),
            (0x470, sample_mask_x as *const (), "OMSetSampleMaskX"),
            (0x490, barrier_groups as *const (), "Barrier"),
            (0x4a0, allocate_upload as *const (), "AllocateFromCommandAllocatorX"),
        ];
        for (offset, method, name) in slots {
            assert_eq!(at(offset), method, "{name} at {offset:#x}");
        }
        #[cfg(windows)]
        assert_eq!(
            NEWER_THIN_FUNCTIONS.0[0x470 / 8],
            thin::sample_mask as *const ()
        );
    }

    #[test]
    fn unapplied_states_are_noted_once_each() {
        let noted = Noted::new();
        let firsts: Vec<bool> = [3, 3, 4, 3, 4].map(|v| noted.first(v)).into();
        assert_eq!(firsts, [true, false, true, false, false]);
        assert_eq!((10..20).filter(|&v| noted.first(v)).count(), 6);
        let list = std::ptr::null();
        depth_force_z_order_x(list, 1);
        depth_force_z_order_x(list, 0);
        shading_rate(list, 0, std::ptr::null());
        shading_rate(list, 0x5, &[1, 0]);
        shading_rate(list, 0x5, std::ptr::null());
    }

    #[cfg(windows)]
    #[test]
    fn only_the_oldest_idle_lists_are_stale() {
        assert_eq!(stale([10, 20, 900, 950].into_iter(), 1000, 100), 2);
        assert_eq!(stale([950u64].into_iter(), 1000, 100), 0);
        assert_eq!(stale(std::iter::empty(), 1000, 100), 0);
        assert_eq!(stale([2000u64].into_iter(), 1000, 100), 0);
    }

    #[test]
    fn barrier_groups_are_read_for_unordered_access() {
        const UNORDERED: u32 = 0x10;
        let global = |access: [[u32; 2]; 2]| access.map(|[before, after]| [0u32, 0, before, after]);
        let writes = |kind: u32, barriers: &[[u32; 4]]| {
            let group = Group { kind, count: barriers.len() as u32, barriers: barriers.as_ptr().cast() };
            unsafe { group_writes(std::ptr::from_ref(&group).cast(), 1) }
        };
        assert_eq!(writes(0, &global([[1, 2], [UNORDERED, 2]])), GroupWrites::Ended);
        assert_eq!(writes(0, &global([[1, UNORDERED], [2, 4]])), GroupWrites::Begun);
        assert_eq!(writes(0, &global([[1, 2], [4, 8]])), GroupWrites::Other);
        assert_eq!(writes(3, &global([[1, 2], [4, 8]])), GroupWrites::Ended);
        assert_eq!(unsafe { group_writes(std::ptr::null(), 2) }, GroupWrites::Ended);
    }

    #[test]
    fn every_inline_command_falls_back_to_the_table() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        let hr = create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list);
        assert_eq!(hr, S_OK);
        let (put, draw_limit, api_limit) = unsafe {
            let at = |o: usize| list.cast::<u8>().add(o).cast::<u64>().read();
            (at(0x18), at(0x28), at(0x30))
        };
        assert!(put >= draw_limit && put >= api_limit);
        let mut same = null;
        assert_eq!(list_query(list, &LIST_IIDS[7], &mut same), S_OK);
        assert_eq!(same, list);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x10)(list), 1);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x40)(list), 0);
        assert_eq!(
            slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list),
            S_OK
        );
        let p = allocate_upload(list, 40, 0x100);
        assert!(!p.is_null() && (p as usize).is_multiple_of(0x100));
        unsafe { p.write_bytes(0xab, 40) };
        assert!(allocate_upload(list, 8, 0x30).is_null(), "not a power of two");
        assert_eq!(reset(list, allocator, null), S_OK);
        assert!(unsafe { &(*list.cast::<List>()).uploads }.lock().unwrap().is_empty());
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    #[test]
    fn indirect_single_argument_records_use_their_declared_stride() {
        for (kind, stride) in [(0, 16), (1, 20), (2, 12), (10, 12), (105, 12)] {
            let args = [[kind, 0, 0, 0]];
            assert_eq!(
                indirect_record_bytes(&args, stride, 1),
                Some(u64::from(stride))
            );
            assert_eq!(
                indirect_record_bytes(&args, stride + 4, 3),
                Some(u64::from(stride + 4) * 3)
            );
            assert_eq!(indirect_record_bytes(&args, stride - 4, 1), None);
            assert_eq!(indirect_record_bytes(&args, stride + 1, 1), None);
            assert_eq!(indirect_record_bytes(&args, stride, 0), None);
        }
        assert_eq!(indirect_record_bytes(&[], 12, 1), None);
        assert_eq!(indirect_record_bytes(&[[999, 0, 0, 0]], 12, 1), None);
        assert_eq!(indirect_record_bytes(&[[2, 0, 0, 0]; 2], 24, 1), None);
        let large = u32::MAX - 3;
        assert_eq!(
            indirect_record_bytes(&[[2, 0, 0, 0]], large, u32::MAX),
            Some(u64::from(large) * u64::from(u32::MAX))
        );
    }

    #[test]
    fn indirect_argument_and_count_ranges_stay_inside_the_named_buffer() {
        let base = 0x1000;
        assert_eq!(indirect_buffer_address(base, 64, 16, 48), Some(0x1010));
        assert_eq!(indirect_buffer_address(base, 64, 20, 48), None);
        assert_eq!(indirect_buffer_address(base, 64, 60, 4), Some(0x103c));
        assert_eq!(indirect_buffer_address(base, 64, 64, 4), None);
        assert_eq!(indirect_buffer_address(base, 63, 60, 4), None);
        assert_eq!(indirect_buffer_address(base, 64, 1, 4), None);
        assert_eq!(indirect_buffer_address(base, 64, 0, 0), None);
        assert_eq!(
            indirect_buffer_address(base, u64::MAX, u64::MAX - 3, 4),
            None
        );
        assert_eq!(indirect_buffer_address(u64::MAX - 3, 64, 4, 4), None);
        assert_eq!(indirect_buffer_address(u64::MAX - 7, 64, 4, 4), None);
    }

    #[test]
    fn indirect_method_keeps_both_console_list_slots() {
        let method = execute_indirect as *const ();
        assert_eq!(list_table(false)[59], method);
        assert_eq!(list_table(true)[61], method);
    }

    #[test]
    fn resolve_queries_rejects_overflowing_offset() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        assert_eq!(
            create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
            S_OK
        );
        let buffer = crate::resource::test_buffer(64);
        resolve_queries(list, null, 0, 0, 2, buffer, u64::MAX - 8);
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        for object in [buffer, list, allocator] {
            assert_eq!(release(object), 0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_rewritten_back_texture_after_reuse_is_read_back() {
        use crate::object::guid;
        use crate::resource::{create_committed, readback_test_descriptions};
        let Some(_) = crate::host::host() else {
            return;
        };
        let _test_kinds = ResetTestKinds(crate::texback::TEST_KINDS.replace(Some(&[(256, 256, 41)])));
        struct ResetTestKinds(Option<&'static [(u64, u32, u32)]>);
        impl Drop for ResetTestKinds {
            fn drop(&mut self) {
                crate::texback::TEST_KINDS.set(self.0);
            }
        }
        let null = std::ptr::null();
        let (heap, desc) = readback_test_descriptions();
        let resource = guid(
            0x696442be,
            0xa72e,
            0x4059,
            [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
        );
        let mut tex = null;
        assert_eq!(
            create_committed(null, &heap, 0, &desc, 0, null.cast(), &resource, &mut tex),
            S_OK
        );
        let (_, at, _) = crate::resource::title_texture(tex).expect("synthetic title texture");
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        let new_list = || {
            let mut allocator = null;
            assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
            let mut list = null;
            assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list), S_OK);
            (list, allocator)
        };
        let (list, allocator) = new_list();
        let host = host_list(list).expect("a host list");
        host.texture_written(tex);
        assert!(host.back_wanted_fresh(tex), "the write registered a read-back");
        crate::texback::replaced(at);
        assert!(!host.back_wanted_fresh(tex), "the reuse invalidated the read-back");
        host.texture_written(tex);
        assert!(host.back_wanted_fresh(tex), "the second write re-registered the read-back");
        host.close();
        assert_eq!(host.texture_back_count(), 1, "the rewritten texture was read back");
        eprintln!("texture ticket regression exercised on host device");
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
        assert_eq!(release(tex), 0);
    }

    #[cfg(windows)]
    #[test]
    fn a_cleared_target_of_a_kind_copied_back_reaches_title_memory() {
        use crate::object::guid;
        use crate::resource::{create_committed, target_readback_test_descriptions};
        let Some(device) = crate::host::host() else {
            return;
        };
        let _test_kinds = ResetTestKinds(crate::texback::TEST_KINDS.replace(Some(&[(256, 256, 61)])));
        struct ResetTestKinds(Option<&'static [(u64, u32, u32)]>);
        impl Drop for ResetTestKinds {
            fn drop(&mut self) {
                crate::texback::TEST_KINDS.set(self.0);
            }
        }
        let null = std::ptr::null();
        let (heap, desc) = target_readback_test_descriptions();
        let resource = guid(
            0x696442be,
            0xa72e,
            0x4059,
            [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
        );
        let mut tex = null;
        assert_eq!(
            create_committed(null, &heap, 0, &desc, 0, null.cast(), &resource, &mut tex),
            S_OK
        );
        let (layout, at, size) = crate::resource::title_texture(tex).expect("synthetic title target");
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        let mut allocator = null;
        assert_eq!(create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator), S_OK);
        let mut list = null;
        assert_eq!(create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list), S_OK);
        let host = host_list(list).expect("a host list");
        let mut descriptor = [0u64; 14];
        let handle = descriptor.as_mut_ptr() as u64;
        crate::descriptor::create_rtv(null, tex, null.cast(), handle);
        clear_rtv(list, handle, &[128.0 / 255.0; 4], 0, null.cast());
        host.close();
        assert_eq!(host.texture_back_count(), 1, "the cleared target was read back");
        device.execute(&[host]);

        let mut texels = vec![0u8; 256 * 256];
        let tiled = unsafe { std::slice::from_raw_parts(at as *const u8, size) };
        layout.detile(tiled, 0, 0, &mut texels, 256, 256 * 256).expect("linear texels");
        assert!(texels.iter().all(|&t| t == 128), "the clear reached title memory");
        eprintln!("render target read-back exercised on host device");
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
        assert_eq!(release(tex), 0);
    }

    #[test]
    fn narrow_barrier_classification() {
        assert!(!buffer_transition_needs_uav(0x40, 0x80));
        assert!(!buffer_transition_needs_uav(0x1, 0x200));
        assert!(buffer_transition_needs_uav(0x8, 0x40));
        assert!(buffer_transition_needs_uav(0x400, 0x1));
        assert!(buffer_transition_needs_uav(0, 0x80));

        assert!(sync_flags_need_uav(0));
        assert!(sync_flags_need_uav(0x0002_0000));
        assert!(sync_flags_need_uav(0x0020_0000));
        assert!(sync_flags_need_uav(0x0000_0800));
        assert!(sync_flags_need_uav(0x0000_0004 | 0x0000_0008));
        assert!(!sync_flags_need_uav(0x4000_0000 | 0x0800_0000));

        assert!(global_barrier_needs_host(0x80, 0x10, 0x8000_0000, 0x8000_0000));
        assert!(buffer_barrier_needs_host(0x80, 0x800, 0x10, 0x8000_0000));
        assert_eq!(
            classify_texture_barrier(0x40, 0x10, 0x8000_0000, 0x8000_0000),
            TextureBarrierKind::ScopedGlobal
        );
        assert!(!global_barrier_needs_host(0, 0x10, 0x8000_0000, 0x8000_0000));
        assert!(!buffer_barrier_needs_host(0x80, 0, 0x10, 0x80));
        assert_eq!(classify_texture_barrier(0, 0x10, 0x8, 0x80), TextureBarrierKind::Skip);

        assert!(global_barrier_needs_host(0x10, 0x40, 0x80, 0x8));
        assert!(!global_barrier_needs_host(0x10, 0x80, 0x80, 0x80));
        assert!(buffer_barrier_needs_host(0x10, 0x80, 0x80, 0x10));
        assert!(!buffer_barrier_needs_host(0x8, 0x10, 0x1, 0x80));

        let tex_rt_to_srv = [
            TitleTextureBarrier {
                sync_before: 0x40,
                sync_after: 0x10,
                access_before: 0x8,
                access_after: 0x80,
                layout_before: 4,
                layout_after: 5,
                resource: std::ptr::null(),
                subresources: [0; 6],
                flags: 0,
            },
            TitleTextureBarrier {
                sync_before: 0x40,
                sync_after: 0x10,
                access_before: 0x8,
                access_after: 0x80,
                layout_before: 4,
                layout_after: 5,
                resource: std::ptr::null(),
                subresources: [0; 6],
                flags: 0,
            },
        ];
        let group = TitleBarrierGroup {
            kind: 1,
            num: 2,
            ptr: tex_rt_to_srv.as_ptr().cast(),
        };
        match pack_barrier_groups(1, (&raw const group).cast()) {
            PackedGroups::Narrow(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].kind, 0);
                assert_eq!(items[0].sync_before, 0x40);
                assert_eq!(items[0].sync_after, 0x10);
            }
            _ => panic!("expected deduplicated scoped global barrier for RTV -> SRV"),
        }

        let tex_read_to_read = TitleTextureBarrier {
            sync_before: 0x10,
            sync_after: 0x200,
            access_before: 0x80,
            access_after: 0x800,
            layout_before: 5,
            layout_after: 6,
            resource: std::ptr::null(),
            subresources: [0; 6],
            flags: 0,
        };
        let group = TitleBarrierGroup {
            kind: 1,
            num: 1,
            ptr: (&raw const tex_read_to_read).cast(),
        };
        assert!(matches!(pack_barrier_groups(1, (&raw const group).cast()), PackedGroups::Skip));

        let fake_res = 0x1234usize as This;
        let tex_uav_to_uav = TitleTextureBarrier {
            sync_before: 0x80,
            sync_after: 0x80,
            access_before: 0x10,
            access_after: 0x10,
            layout_before: 7,
            layout_after: 7,
            resource: fake_res,
            subresources: [0; 6],
            flags: 0,
        };
        let group = TitleBarrierGroup {
            kind: 1,
            num: 1,
            ptr: (&raw const tex_uav_to_uav).cast(),
        };
        match pack_barrier_groups(1, (&raw const group).cast()) {
            PackedGroups::Narrow(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].kind, 1);
                assert_eq!(items[0].resource, fake_res);
            }
            _ => panic!("expected targeted texture UAV barrier"),
        }

        let buf_uav = TitleBufferBarrier {
            sync_before: 0x80,
            sync_after: 0x800,
            access_before: 0x10,
            access_after: 0x200,
            resource: fake_res,
            offset: 0,
            size: u64::MAX,
        };
        let group = TitleBarrierGroup {
            kind: 2,
            num: 1,
            ptr: (&raw const buf_uav).cast(),
        };
        match pack_barrier_groups(1, (&raw const group).cast()) {
            PackedGroups::Narrow(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].kind, 2);
                assert_eq!(items[0].sync_before, 0x80);
                assert_eq!(items[0].sync_after, 0x800);
                assert_eq!(items[0].resource, fake_res);
            }
            _ => panic!("expected narrowed buffer barrier"),
        }

        assert_eq!(safe_sync(0x80 | 0x8000_0000), 0x80);
        assert_eq!(safe_sync(0x0001_0000), 1);
    }

    #[cfg(windows)]
    #[test]
    fn clear_dsv_skips_empty_masked_flags() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS,
            DXGI_SAMPLE_DESC,
        };
        use windows::core::{GUID, Interface};

        let Some(host) = crate::host::host() else {
            return;
        };
        let _ = host.log_messages();

        let null = std::ptr::null();
        let iid = |g: GUID| guid(g.data1, g.data2, g.data3, g.data4);
        let mut allocator = null;
        let mut list = null;
        let mut heap = null;
        let mut texture = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        assert_eq!(
            create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
            S_OK
        );
        let heap_desc = [3u32, 1, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            crate::descriptor::create_heap(
                null,
                heap_desc.as_ptr().cast(),
                &iid(ID3D12DescriptorHeap::IID),
                &mut heap,
            ),
            S_OK
        );
        let tex_desc: [u32; 14] = [3, 0, 0, 0, 4, 0, 1, 1 | (1 << 16), 40, 1, 0, 0, 2, 0];
        let props = [1u32, 0, 0, 0, 0];
        assert_eq!(
            crate::resource::create_committed(
                null,
                props.as_ptr().cast(),
                0,
                tex_desc.as_ptr().cast(),
                0x10,
                null.cast(),
                &iid(ID3D12Resource::IID),
                &mut texture,
            ),
            S_OK
        );

        let handle = crate::descriptor::heap(heap).start;
        crate::descriptor::create_dsv(null, texture, null.cast(), handle);

        let clear =
            slot::<extern "system" fn(This, u64, u32, f32, u8, u32, *const Rect)>(list, 0x198);
        clear(list, handle, 0, 0.75, 0, 0, null.cast());
        clear(list, handle, 0x4, 0.9, 0, 0, null.cast());

        let native = host_list(list).unwrap();
        assert_eq!(host.log_messages(), None);
        assert!(
            crate::resource::made_copy(texture).is_none(),
            "empty masked flags should return early before realizing host texture or recording a clear"
        );

        clear(list, handle, 1 | 0x4, 0.25, 0, 0, null.cast());
        assert!(
            crate::resource::made_copy(texture).is_some(),
            "a non-empty masked depth clear should realize the host texture and record the clear"
        );
        clear(list, handle, 0, 0.75, 0, 0, null.cast());
        clear(list, handle, 0x4, 0.9, 0, 0, null.cast());

        let host_tex = crate::resource::host_resource(texture).unwrap();
        ensure_state(native, texture, COPY_SOURCE);
        let readback_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let readback_heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        unsafe {
            host.device
                .CreateCommittedResource(
                    &readback_heap,
                    D3D12_HEAP_FLAG_NONE,
                    &readback_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .unwrap();
        }
        let readback = readback.unwrap();
        let closed = unsafe {
            let footprint_format = if host_tex.GetDesc().Format == DXGI_FORMAT_R32_TYPELESS {
                DXGI_FORMAT_R32_FLOAT
            } else {
                DXGI_FORMAT_D32_FLOAT
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(host_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: footprint_format,
                            Width: 4,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            native.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            native.list.Close()
        };
        let debug_error = host.log_messages();
        assert!(
            closed.is_ok(),
            "Close failed: {closed:?}; debug: {debug_error:?}"
        );
        assert_eq!(debug_error, None);

        host.execute(&[native]);
        assert_eq!(host.log_messages(), None);

        let mut mapped = std::ptr::null_mut();
        let values = unsafe {
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: 16 }),
                    Some(&mut mapped),
                )
                .unwrap();
            let v = mapped.cast::<[f32; 4]>().read();
            readback.Unmap(0, Some(&D3D12_RANGE::default()));
            v
        };
        assert_eq!(values, [0.25; 4]);

        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        for object in [list, allocator, heap, texture] {
            assert_eq!(release(object), 0);
        }
    }

    #[test]
    fn clear_state_has_the_same_slot_in_both_layouts() {
        assert_eq!(newer_slot(11), 11);
        for table in [&LIST_FUNCTIONS, &NEWER_LIST_FUNCTIONS] {
            assert_eq!(table.0[0x58 / 8], clear_state as *const ());
        }
        #[cfg(windows)]
        for table in [&THIN_FUNCTIONS, &NEWER_THIN_FUNCTIONS] {
            assert_eq!(table.0[0x58 / 8], thin::clear_state as *const ());
        }
    }
}

#[cfg(all(test, windows))]
mod bar_scratch_tests {
    use super::bar_scratch::{self, BarScratch};
    use windows::Win32::Graphics::Direct3D12::*;

    fn buffer_barrier() -> D3D12_BUFFER_BARRIER {
        D3D12_BUFFER_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            pResource: std::mem::ManuallyDrop::new(None),
            Offset: 0,
            Size: u64::MAX,
        }
    }

    #[test]
    fn the_scratch_is_emptied_and_keeps_its_capacity() {
        let mut s = BarScratch::default();
        s.buffers.push(buffer_barrier());
        s.globals.push(D3D12_GLOBAL_BARRIER::default());
        let cap = s.buffers.capacity();
        s.clear();
        assert!(s.buffers.is_empty() && s.globals.is_empty() && s.kept.is_empty());
        assert_eq!(s.buffers.capacity(), cap);
        s.buffers.push(buffer_barrier());
        s.clear();
        assert!(s.buffers.is_empty());
    }

    #[test]
    fn a_panic_empties_the_scratch_too() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = bar_scratch::take();
            g.buffers.push(buffer_barrier());
            g.globals.push(D3D12_GLOBAL_BARRIER::default());
            panic!("a barrier that failed");
        }));
        let mut g = bar_scratch::take();
        assert!(g.buffers.is_empty() && g.globals.is_empty() && g.uavs.is_empty());
        g.buffers.push(buffer_barrier());
        g.clear();
    }
}

#[cfg(all(test, windows))]
mod twin_family_tests {
    use super::{TwinPlan, twin_plan, twin_record};
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    const SOURCE_FORMAT: DXGI_FORMAT = DXGI_FORMAT_BC3_UNORM_SRGB;
    const TWIN_FORMAT: DXGI_FORMAT = DXGI_FORMAT_BC7_UNORM_SRGB;
    const FIRST: u32 = 2;
    const LEVELS: u32 = 9;

    fn device() -> Option<ID3D12Device> {
        let (adapter, name, _) = leila_shader::emit::host::hardware_adapter()?;
        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device) }.ok()?;
        eprintln!("twin family copies on {name}");
        device
    }

    fn texture(device: &ID3D12Device, side: u64, levels: u16, format: DXGI_FORMAT) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: side,
            Height: side as u32,
            DepthOrArraySize: 1,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut out: Option<ID3D12Resource> = None;
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut out) }
            .unwrap();
        out.unwrap()
    }

    fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES, bytes: u64) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut out: Option<ID3D12Resource> = None;
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out) }.unwrap();
        out.unwrap()
    }

    fn index(resource: &ID3D12Resource, subresource: u32) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
        }
    }

    fn footprint(resource: &ID3D12Resource, part: D3D12_PLACED_SUBRESOURCE_FOOTPRINT, format: DXGI_FORMAT) -> D3D12_TEXTURE_COPY_LOCATION {
        let mut part = part;
        part.Footprint.Format = format;
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: part },
        }
    }

    fn parts(device: &ID3D12Device, of: &ID3D12Resource, first: u32, count: u32) -> (Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>, u64) {
        let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut bytes = 0;
        unsafe {
            let desc = of.GetDesc();
            device.GetCopyableFootprints(&desc, first, count, 0, Some(rows.as_mut_ptr()), None, None, Some(&mut bytes));
        }
        (rows, bytes)
    }

    fn close(device: &ID3D12Device, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> windows::core::Result<()> {
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            record(&list);
            list.Close()
        }
    }

    fn block_rows(bytes: &[u8], part: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> Vec<Vec<u8>> {
        let f = part.Footprint;
        let row = (f.Width.div_ceil(4) * 16) as usize;
        (0..f.Height.div_ceil(4) as usize)
            .map(|r| {
                let start = part.Offset as usize + r * f.RowPitch as usize;
                bytes[start..start + row].to_vec()
            })
            .collect()
    }

    #[test]
    fn a_copy_between_bc_families_fails_close() {
        let Some(device) = device() else { return };
        let source = texture(&device, 1024, 11, SOURCE_FORMAT);
        let copy = |twin: &ID3D12Resource| {
            close(&device, |list| {
                for level in 0..LEVELS {
                    unsafe { list.CopyTextureRegion(&index(twin, level), 0, 0, 0, &index(&source, level + FIRST), None) };
                }
            })
        };
        let across = copy(&texture(&device, 256, LEVELS as u16, TWIN_FORMAT));
        let within = copy(&texture(&device, 256, LEVELS as u16, SOURCE_FORMAT));
        eprintln!("BC3 -> BC7: {across:?}; BC3 -> BC3: {within:?}");
        assert_eq!(across.map_err(|e| e.code().0 as u32), Err(0x8007_0057), "D3D12 refuses a copy between format families");
        assert!(within.is_ok(), "a copy within one family closes");
    }

    #[test]
    fn twin_plan_keeps_the_title_copy_where_d3d12_allows_it() {
        let Some(device) = device() else { return };
        let raw = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, 1 << 16);
        let part = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32B32A32_TYPELESS, Width: 4, Height: 4, Depth: 1, RowPitch: 256 }, ..Default::default() };
        for twin in [DXGI_FORMAT_BC3_UNORM, TWIN_FORMAT] {
            let from = footprint(&raw, part, DXGI_FORMAT_R32G32B32A32_TYPELESS);
            assert!(matches!(twin_plan(&device, twin, &from, None), TwinPlan::Direct), "raw footprint into {twin:?}");
        }
        let colour = texture(&device, 64, 1, DXGI_FORMAT_R8G8B8A8_UNORM);
        let mut planar = unsafe { colour.GetDesc() };
        for (a, b) in [(DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM), (DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_FORMAT_R16G16B16A16_FLOAT)] {
            planar.Format = a;
            assert!(matches!(twin_plan(&device, b, &index(&colour, 0), Some(&planar)), TwinPlan::Direct), "{a:?} into {b:?}");
        }
        let bc3 = texture(&device, 64, 1, SOURCE_FORMAT);
        let desc = unsafe { bc3.GetDesc() };
        assert!(matches!(twin_plan(&device, TWIN_FORMAT, &index(&bc3, 0), Some(&desc)), TwinPlan::Through { .. }));
    }

    #[test]
    fn twin_copies_across_bc_families_close_and_land_bit_for_bit() {
        let Some(device) = device() else { return };
        let source = texture(&device, 1024, 11, SOURCE_FORMAT);
        let source_desc = unsafe { source.GetDesc() };
        let twin = texture(&device, 256, LEVELS as u16, TWIN_FORMAT);
        let boxed = texture(&device, 256, 1, TWIN_FORMAT);
        let retagged = texture(&device, 256, 1, TWIN_FORMAT);
        let small = texture(&device, 256, LEVELS as u16, TWIN_FORMAT);

        let (rows, bytes) = parts(&device, &source, FIRST, LEVELS);
        let (twin_rows, twin_bytes) = parts(&device, &twin, 0, LEVELS);
        assert_eq!(twin_bytes, bytes);
        let mut pattern = vec![0u8; bytes as usize];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for byte in &mut pattern {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        let upload = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, bytes);
        let (one, one_bytes) = parts(&device, &boxed, 0, 1);
        let (boxed_at, retagged_at) = (bytes.next_multiple_of(512), bytes.next_multiple_of(512) + one_bytes.next_multiple_of(512));
        let small_at = (retagged_at + one_bytes).next_multiple_of(512);
        let (small_rows, small_bytes) = parts(&device, &small, LEVELS - 2, 2);
        let back_bytes = small_at + small_bytes;
        let back = buffer(&device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, back_bytes);
        let back_boxed = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: boxed_at, ..one[0] };
        let back_retagged = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: retagged_at, ..one[0] };
        unsafe {
            let mut at = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut at)).unwrap();
            std::ptr::copy_nonoverlapping(pattern.as_ptr(), at.cast::<u8>(), pattern.len());
            upload.Unmap(0, None);
        }
        let barrier = |r: &ID3D12Resource, before, after| crate::host::transition(r, before, after);
        let mut kept = Vec::new();
        let mut plans = Vec::new();
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            for (level, from) in rows.iter().enumerate() {
                list.CopyTextureRegion(&index(&source, level as u32 + FIRST), 0, 0, 0, &footprint(&upload, *from, SOURCE_FORMAT), None);
            }
            list.ResourceBarrier(&[barrier(&source, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let mut record = |to: D3D12_TEXTURE_COPY_LOCATION, at: [u32; 3], from: D3D12_TEXTURE_COPY_LOCATION, desc, region: Option<&D3D12_BOX>| {
                let plan = twin_plan(&device, TWIN_FORMAT, &from, desc);
                let middle = match plan {
                    TwinPlan::Through { bytes, .. } => Some(buffer(&device, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, bytes)),
                    _ => None,
                };
                plans.push(match plan {
                    TwinPlan::Direct => "direct",
                    TwinPlan::Retag(_) => "retag",
                    TwinPlan::Through { .. } => "through",
                    TwinPlan::Left => "left",
                });
                twin_record(&list, &mut |b| list.ResourceBarrier(b), &to, at, &from, region.map(std::ptr::from_ref), plan, middle.as_ref());
                kept.extend(middle);
            };
            for level in 0..LEVELS {
                record(index(&twin, level), [0, 0, 0], index(&source, level + FIRST), Some(&source_desc), None);
            }
            let region = D3D12_BOX { left: 16, top: 16, front: 0, right: 48, bottom: 48, back: 1 };
            record(index(&boxed, 0), [128, 64, 0], index(&source, 4), Some(&source_desc), Some(&region));
            record(index(&retagged, 0), [0, 0, 0], footprint(&upload, rows[0], SOURCE_FORMAT), None, None);
            for (level, side) in [(LEVELS - 2, 2), (LEVELS - 1, 1)] {
                let region = D3D12_BOX { left: 0, top: 0, front: 0, right: side, bottom: side, back: 1 };
                record(index(&small, level), [0, 0, 0], index(&source, level + FIRST), Some(&source_desc), Some(&region));
            }
            for t in [&twin, &boxed, &retagged, &small] {
                list.ResourceBarrier(&[barrier(t, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            for (level, to) in twin_rows.iter().enumerate() {
                list.CopyTextureRegion(&footprint(&back, *to, TWIN_FORMAT), 0, 0, 0, &index(&twin, level as u32), None);
            }
            list.CopyTextureRegion(&footprint(&back, back_boxed, TWIN_FORMAT), 0, 0, 0, &index(&boxed, 0), None);
            list.CopyTextureRegion(&footprint(&back, back_retagged, TWIN_FORMAT), 0, 0, 0, &index(&retagged, 0), None);
            let small_back: Vec<_> = small_rows.iter().map(|p| D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: p.Offset + small_at, ..*p }).collect();
            for (i, part) in small_back.iter().enumerate() {
                list.CopyTextureRegion(&footprint(&back, *part, TWIN_FORMAT), 0, 0, 0, &index(&small, LEVELS - 2 + i as u32), None);
            }
            eprintln!("plans: {plans:?}");
            list.Close().expect("the twin copies close");
            assert_eq!(plans[LEVELS as usize + 1], "retag");
            assert!(plans.iter().enumerate().all(|(i, p)| i == LEVELS as usize + 1 || *p == "through"), "{plans:?}");
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 30_000), WAIT_OBJECT_0, "the card did not finish");
            let _ = CloseHandle(event);
            assert!(device.GetDeviceRemovedReason().is_ok());
            let mut at = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at)).unwrap();
            let read = std::slice::from_raw_parts(at.cast::<u8>(), back_bytes as usize).to_vec();
            back.Unmap(0, None);
            for (level, (twin_part, part)) in twin_rows.iter().zip(&rows).enumerate() {
                assert!(block_rows(&read, twin_part) == block_rows(&pattern, part), "twin level {level} differs");
            }
            let (src_rows, got) = (block_rows(&pattern, &rows[2]), block_rows(&read, &back_boxed));
            for (r, line) in got.iter().enumerate() {
                for (b, block) in line.chunks(16).enumerate() {
                    let want: &[u8] = if (16..24).contains(&r) && (32..40).contains(&b) {
                        &src_rows[r - 16 + 4][(b - 32 + 4) * 16..][..16]
                    } else {
                        &[0; 16]
                    };
                    assert!(block == want, "boxed block {b},{r} differs");
                }
            }
            assert!(block_rows(&read, &back_retagged) == block_rows(&pattern, &rows[0]), "the retagged copy differs");
            for (i, part) in small_back.iter().enumerate() {
                let want = &rows[LEVELS as usize - 2 + i];
                assert!(block_rows(&read, part) == block_rows(&pattern, want), "small level {i} differs");
            }
        }
        drop(kept);
        eprintln!("the BC7 twins hold the BC3 blocks bit for bit (every level, a box, a buffer source)");
    }
}
