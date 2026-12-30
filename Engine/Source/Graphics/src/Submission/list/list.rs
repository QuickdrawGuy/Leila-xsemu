#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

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
    uploads: std::sync::Mutex<Vec<Vec<u8>>>,
    host: std::sync::OnceLock<Option<crate::host::HostList>>,
    auto_host: bool,
    state: std::sync::Mutex<Box<crate::draw::State>>,
    earlier: Vec<Part>,
    gate: Vec<ValueWait>,
    taken: std::sync::atomic::AtomicBool,
    worked: std::sync::atomic::AtomicBool,
    syncs: std::sync::atomic::AtomicU32,
    open_events: std::sync::Mutex<OpenEvents>,
    thin: thin::Front,
}

#[derive(Default)]
struct OpenEvents {
    names: Vec<String>,
    overflow: u32,
}

impl OpenEvents {
    fn clear(&mut self) {
        self.names.clear();
        self.overflow = 0;
    }
}

impl Drop for List {
    fn drop(&mut self) {
        crate::dlssfg::discard_recording(std::ptr::from_ref(self).cast());
    }
}

struct Part {
    waits: Vec<ValueWait>,
    host: crate::host::HostList,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

fn lazy_host_lists() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_lazy_host_lists(std::env::var("LEILA_LAZY_HOST_LISTS").ok().as_deref());
        if on {
            tracing::info!("command lists: host lists are made on first use (LEILA_LAZY_HOST_LISTS=1)");
        }
        on
    })
}

fn parse_lazy_host_lists(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn make_title_host(kind: u32) -> Option<crate::host::HostList> {
    crate::host::host().and_then(|h| match h.new_list_for(crate::queues::compute_lists(kind)) {
        Ok(mut list) => {
            list.mark_title();
            Some(list)
        }
        Err(e) => {
            tracing::warn!(error = %e, "command lists: no host command list");
            None
        }
    })
}

fn host_of_list(list: &List) -> Option<&crate::host::HostList> {
    list.host
        .get_or_init(|| if list.auto_host { make_title_host(list.kind) } else { None })
        .as_ref()
}

fn host_made(list: &List) -> Option<&crate::host::HostList> {
    list.host.get().and_then(|host| host.as_ref())
}

fn replace_host(list: &mut List, fresh: crate::host::HostList) -> Option<crate::host::HostList> {
    match list.host.get_mut() {
        Some(slot) => slot.replace(fresh),
        None => {
            let _ = list.host.set(Some(fresh));
            None
        }
    }
}

#[inline]
fn with_state_raw(
    this: This,
    mark_used: bool,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    let this = thin::for_external(this);
    if this.is_null() {
        return;
    }
    let Some(mut list) = host_of_list(unsafe { &*this.cast::<List>() }) else { return };
    if mark_used && list.compute && crate::queues::private_seen() && !crate::queues::tracked_features() {
        to_direct(this);
        let Some(direct) = host_list(this) else { return };
        list = direct;
    }
    if mark_used && crate::arc_lists::units() != 0 && !thin::on() {
        list.add_cut_units(1);
    }
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let state = unsafe { &(*this.cast::<List>()).state };
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if mark_used {
        guard.mark_used();
    }
    f(list, &mut guard);
    #[cfg(feature = "diagnostics")]
    crate::copystat::recorded(started);
}

pub(crate) fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_raw(this, true, f);
}

fn cut_long(this: This, weight: u64) {
    let limit = crate::arc_lists::units();
    if limit == 0 || this.is_null() || thin::on() {
        return;
    }
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = host_of_list(list) else {
        return;
    };
    if current.cut_units() + weight <= limit || current.untouched() {
        current.add_cut_units(weight);
        return;
    }
    let compute = current.compute;
    list.state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .flush_kept(current);
    let Some(fresh) = fresh_list(compute) else {
        current.add_cut_units(weight);
        return;
    };
    let open = crate::query::hand_over(current);
    current.close();
    let n = crate::arc_lists::CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n <= 2 || n.is_multiple_of(100_000) {
        tracing::info!(parts = list.earlier.len() + 2, "LEILA_ARC_LISTS: a long list is cut into host lists, since the start: {n}");
    }
    if let Some(done) = replace_host(list, fresh) {
        let waits = std::mem::take(&mut list.gate);
        list.earlier.push(Part { waits, host: done });
    }
    if let Some(host) = host_made(list) {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, crate::pix::forward_enabled());
        host.add_cut_units(weight);
    }
}

pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        let list = unsafe { &*this.cast::<List>() };
        let replayable = list.earlier.iter().map(|p| &p.host).chain(host_made(list)).any(|part| {
            part.bundles.get().is_some_and(|held| {
                held.lock().unwrap_or_else(|e| e.into_inner()).holds_runs()
            })
        });
        if !waits_in(list) && !replayable {
            list.state.lock().unwrap_or_else(|e| e.into_inner()).tables_done();
        }
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn host_parts(this: This) -> Vec<usize> {
    use windows::core::Interface;
    if this.is_null() {
        return Vec::new();
    }
    let list = unsafe { &*this.cast::<List>() };
    (list.earlier.iter().map(|p| &p.host).chain(host_made(list)))
        .map(|h| h.list.as_raw() as usize)
        .collect()
}

pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let this = thin::for_external(this);
    if this.is_null() {
        return None;
    }
    host_of_list(unsafe { &*this.cast::<List>() })
}

pub(crate) fn host_list_made<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let this = thin::for_external(this);
    if this.is_null() {
        return None;
    }
    host_made(unsafe { &*this.cast::<List>() })
}

pub(crate) fn host_lists_of<'a>(this: This) -> Vec<&'a crate::host::HostList> {
    if this.is_null() {
        return Vec::new();
    }
    let list = unsafe { &*this.cast::<List>() };
    list.earlier.iter().map(|p| &p.host).chain(host_made(list)).collect()
}

pub(crate) fn has_setup_sync(this: This) -> bool {
    !this.is_null()
        && unsafe { &*this.cast::<List>() }.syncs.load(std::sync::atomic::Ordering::Relaxed) != 0
}

pub(crate) fn with_recording<R>(
    this: This,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State) -> R,
) -> Option<R> {
    let this = if this.is_null() { this } else { thin::for_external(this) };
    if this.is_null() {
        return None;
    }
    let table = unsafe { this.cast::<*const ()>().read() };
    if table != LIST_FUNCTIONS.0.as_ptr().cast() && table != NEWER_LIST_FUNCTIONS.0.as_ptr().cast() {
        return None;
    }
    let list = unsafe { &*this.cast::<List>() };
    let host = host_of_list(list)?;
    host.flush_pending_barriers();
    host.note_gpu_work();
    let mut state = list.state.lock().unwrap_or_else(|e| e.into_inner());
    state.mark_used();
    let done = f(host, &mut state);
    host.note_work();
    Some(done)
}

pub(crate) struct Detached {
    host: crate::host::HostList,
    _uploads: Vec<Vec<u8>>,
    _state: Option<Box<crate::draw::State>>,
}

impl Detached {
    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }
}

struct Idle(crate::host::HostList, u64);

unsafe impl Send for Idle {}

static IDLE: std::sync::Mutex<(Vec<Idle>, u64)> = std::sync::Mutex::new((Vec::new(), 0));

const IDLE_MOST: (usize, u64) = (1024, 256 << 20);

fn idle_most() -> (usize, u64) {
    if crate::arc_lists::keeps_command_memory() { (usize::MAX, u64::MAX) } else { IDLE_MOST }
}

static SPARE_STATES: std::sync::Mutex<Vec<Box<crate::draw::State>>> = std::sync::Mutex::new(Vec::new());

fn spare_state() -> Box<crate::draw::State> {
    SPARE_STATES.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_default()
}

fn idle_list(compute: bool) -> Option<crate::host::HostList> {
    let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
    let at = idle.0.iter().rposition(|i| i.0.compute == compute)?;
    let Idle(list, bytes) = idle.0.swap_remove(at);
    idle.1 -= bytes;
    Some(list)
}

fn fresh_list(compute: bool) -> Option<crate::host::HostList> {
    match idle_list(compute) {
        Some(list) => {
            list.open();
            Some(list)
        }
        None => crate::host::host().and_then(|h| {
            let mut list = h.new_list_for(compute).ok()?;
            list.mark_title();
            Some(list)
        }),
    }
}

fn spare_list(compute: bool) -> Option<crate::host::HostList> {
    idle_list(compute).or_else(|| {
        crate::host::host().and_then(|h| {
            let mut list = h.new_closed_list_for(compute).ok()?;
            list.mark_title();
            Some(list)
        })
    })
}

pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    for list in &lists {
        list.host().bundles_done();
    }
    if crate::perf_flags::opt_list_reuse() {
        let mut states = Vec::with_capacity(lists.len());
        let mut to_idle = Vec::with_capacity(lists.len());
        let idle_len = IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len();
        let mut projected = idle_len;
        for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
            if let Some(mut state) = _state {
                state.clear_for_recycle();
                states.push(state);
            }
            drop(_uploads);
            if !ran.contains(&i) {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
                continue;
            }
            if projected >= idle_most().0 {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                continue;
            }
            host.release();
            let bytes = host.scratch_kept();
            to_idle.push((host, bytes));
            projected += 1;
        }
        if !states.is_empty() {
            let mut spare = SPARE_STATES.lock().unwrap_or_else(|e| e.into_inner());
            for state in states {
                if spare.len() < IDLE_MOST.0 {
                    spare.push(state);
                } else {
                    break;
                }
            }
        }
        if !to_idle.is_empty() {
            let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
            for (host, bytes) in to_idle {
                if idle.0.len() < idle_most().0 && idle.1 + bytes <= idle_most().1 {
                    idle.0.push(Idle(host, bytes));
                    idle.1 += bytes;
                } else {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                }
            }
        }
        return;
    }
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        if let Some(mut state) = _state {
            state.clear_for_recycle();
            let mut spare = SPARE_STATES.lock().unwrap_or_else(|e| e.into_inner());
            if spare.len() < IDLE_MOST.0 {
                spare.push(state);
            }
        }
        drop(_uploads);
        if !ran.contains(&i) {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
            continue;
        }
        if IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len() >= idle_most().0 {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
            continue;
        }
        host.release();
        let bytes = host.scratch_kept();
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if idle.0.len() < idle_most().0 && idle.1 + bytes <= idle_most().1 {
            idle.0.push(Idle(host, bytes));
            idle.1 += bytes;
        } else {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
        }
    }
}

fn cut(this: This, wait: ValueWait) {
    cut_with(this, wait, crate::pix::forward_enabled(), fresh_list);
}

fn cut_with(
    this: This,
    wait: ValueWait,
    forward_pix: bool,
    make_fresh: impl FnOnce(bool) -> Option<crate::host::HostList>,
) {
    waited_at(&wait);
    if this.is_null() {
        return;
    }
    if let Some(host) = host_list(this) {
        host.flush_pending_barriers();
    }
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = host_of_list(list) else {
        if list.auto_host && list.host.get().is_none() {
            list.gate.push(wait);
        }
        return;
    };
    list.state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .flush_kept(current);
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = make_fresh(current.compute) else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("command lists: no host list for the part after a wait; the wait moves to the part's start (said once)"));
        list.gate.push(wait);
        return;
    };
    let open = crate::query::hand_over(current);
    current.close();
    #[cfg(feature = "diagnostics")]
    {
        static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
            tracing::debug!(parts = list.earlier.len() + 2, "command lists: a list is cut at a wait for a memory value");
        }
    }
    if let Some(done) = replace_host(list, fresh) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
    }
    if let Some(host) = host_made(list) {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, forward_pix);
    }
}

static WAITED: std::sync::RwLock<Option<crate::host::FastSet<u64>>> = std::sync::RwLock::new(None);
static HAS_WAITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn waited_at(wait: &ValueWait) {
    let (address, bytes) = wait.place();
    if address == 0 {
        return;
    }
    let mut waited = WAITED.write().unwrap_or_else(|e| e.into_inner());
    let words = waited.get_or_insert_with(Default::default);
    for word in (address as u64 & !7..address as u64 + bytes as u64).step_by(8) {
        words.insert(word);
    }
    HAS_WAITED.store(true, std::sync::atomic::Ordering::Release);
}

fn waited(address: u64, bytes: usize) -> bool {
    if !HAS_WAITED.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let waited = WAITED.read().unwrap_or_else(|e| e.into_inner());
    let Some(words) = waited.as_ref() else {
        return false;
    };
    (address & !7..address + bytes as u64).step_by(8).any(|word| words.contains(&word))
}

fn end_at_write(this: This, address: u64, what: Written, bytes: usize) {
    end_at_write_with(
        this,
        address,
        what,
        bytes,
        crate::pix::forward_enabled(),
        fresh_list,
    );
}

fn end_at_write_with(
    this: This,
    address: u64,
    what: Written,
    bytes: usize,
    forward_pix: bool,
    make_fresh: impl FnOnce(bool) -> Option<crate::host::HostList>,
) {
    use crate::queues::{WRITE_ENDED, WRITE_JOINED, WRITE_NO_LIST, write};
    if let Some(host) = host_list(this) {
        host.flush_pending_barriers();
    }
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = host_of_list(list) else {
        return;
    };
    list.state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .flush_kept(current);
    if list.gate.is_empty()
        && current.untouched()
        && let Some(last) = list.earlier.last()
        && last.host.ends_at_write()
    {
        defer_write_on(&last.host, address, what, bytes);
        write(WRITE_JOINED);
        return;
    }
    defer_write_on(current, address, what, bytes);
    let Some(fresh) = make_fresh(current.compute) else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "command lists: no host list for the part after a bottom-of-pipe write; it counts when its list has run \
                 (said once)"
            )
        });
        write(WRITE_NO_LIST);
        return;
    };
    let open = crate::query::hand_over(current);
    current.end_at_write();
    current.close();
    #[cfg(feature = "diagnostics")]
    {
        static ENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if ENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
            tracing::debug!(
                parts = list.earlier.len() + 2,
                address = format_args!("{address:#x}"),
                "command lists: a host list ends at a bottom-of-pipe write a queue may wait for"
            );
        }
    }
    if let Some(done) = replace_host(list, fresh) {
        let waits = std::mem::take(&mut list.gate);
        list.earlier.push(Part { waits, host: done });
    }
    if let Some(host) = host_made(list) {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, forward_pix);
    }
    write(WRITE_ENDED);
}

fn waits_in(list: &List) -> bool {
    !list.gate.is_empty() || list.earlier.iter().any(|p| !p.waits.is_empty())
}

pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    waits_in(unsafe { &*this.cast::<List>() })
}

pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    let mut seen: Vec<(This, Option<(usize, Vec<usize>)>)> = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some((_, at)) = seen.iter().find(|(t, _)| *t == this) {
            match at {
                Some((entry, places)) if entry + 1 == parts.len() => parts[*entry].2.extend_from_slice(places),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            "command lists: a list named twice by a submission that waits for memory values runs once \
                             (said once)"
                        )
                    });
                }
            }
            continue;
        }
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let compute = crate::queues::compute_lists(list.kind);
        if host_made(list).is_none() {
            continue;
        }
        let Some(fresh) = spare_list(compute) else {
            continue;
        };
        let Some(host) = replace_host(list, fresh) else {
            continue;
        };
        taking(list, list.earlier.first().map_or(&host, |part| &part.host));
        let earlier = std::mem::take(&mut list.earlier);
        let gate = std::mem::take(&mut list.gate);
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let spare = spare_state();
        let state = std::mem::replace(&mut *list.state.lock().unwrap_or_else(|e| e.into_inner()), spare);
        let single = gate.is_empty() && earlier.iter().all(|part| part.waits.is_empty());
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: None,
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: Some(state),
            },
        ));
        let mut places = Vec::new();
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            places.push(place);
        }
        seen.push((this, single.then(|| (parts.len() - 1, places))));
    }
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

fn taking(list: &List, host: &crate::host::HostList) {
    use std::sync::atomic::Ordering::Relaxed;
    let again = list.taken.swap(true, Relaxed);
    if !again {
        list.worked.store(!host.untouched(), Relaxed);
    }
    host.mark(crate::host::Repeat {
        syncs: list.syncs.load(Relaxed) > 0,
        again,
        worked: again && list.worked.load(Relaxed),
    });
}

pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut taken: Vec<Detached> = Vec::with_capacity(lists.len() + 4);
    let mut seen: Vec<(This, Vec<usize>)> = Vec::new();
    let mut order = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some((_, places)) = seen.iter().find(|(t, _)| *t == this) {
            order.extend_from_slice(places);
            continue;
        }
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let compute = crate::queues::compute_lists(list.kind);
        if host_made(list).is_none() {
            continue;
        }
        let Some(fresh) = spare_list(compute) else {
            continue;
        };
        let Some(host) = replace_host(list, fresh) else {
            continue;
        };
        taking(list, list.earlier.first().map_or(&host, |part| &part.host));
        let earlier = std::mem::take(&mut list.earlier);
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let spare = spare_state();
        let state = std::mem::replace(&mut *list.state.lock().unwrap_or_else(|e| e.into_inner()), spare);
        let mut places = Vec::with_capacity(earlier.len() + 1);
        for part in earlier {
            places.push(taken.len());
            taken.push(Detached {
                host: part.host,
                _uploads: Vec::new(),
                _state: None,
            });
        }
        places.push(taken.len());
        taken.push(Detached {
            host,
            _uploads: uploads,
            _state: Some(state),
        });
        order.extend_from_slice(&places);
        seen.push((this, places));
    }
    (taken, order)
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
    tracing::debug!(?desc, "command lists: console command list made");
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
    tracing::debug!(kind, "command lists: made");
    if thin::on() {
        let mut list = boxed(kind, pipeline, Made::Front);
        list.thin.begin(kind, pipeline);
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    object::hand_out(LIST, boxed(kind, pipeline, Made::Title), iid, &LIST_IIDS, out)
}

#[derive(Clone, Copy, PartialEq)]
enum Made {
    Title,
    Front,
    Back,
}

fn back_list_boxed(kind: u32) -> Box<List> {
    boxed(kind, std::ptr::null(), Made::Back)
}

fn boxed(kind: u32, pipeline: This, made: Made) -> Box<List> {
    let host: std::sync::OnceLock<Option<crate::host::HostList>> = std::sync::OnceLock::new();
    let mut auto_host = false;
    match made {
        Made::Title if lazy_host_lists() => auto_host = true,
        Made::Title => {
            let _ = host.set(make_title_host(kind));
        }
        Made::Front => {
            let _ = host.set(None);
        }
        Made::Back => {
            let _ = host.set(spare_list(crate::queues::compute_lists(kind)));
        }
    }
    Box::new(List {
        object: match (crate::device::newer(), made == Made::Front) {
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, false) => Object::new(&LIST_FUNCTIONS),
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
            (false, true) => Object::new(&THIN_FUNCTIONS),
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        host,
        auto_host,
        state: {
            let mut state = crate::draw::State::default();
            state.set_pipeline(pipeline);
            std::sync::Mutex::new(Box::new(state))
        },
        earlier: Vec::new(),
        gate: Vec::new(),
        taken: std::sync::atomic::AtomicBool::new(false),
        worked: std::sync::atomic::AtomicBool::new(false),
        syncs: std::sync::atomic::AtomicU32::new(0),
        open_events: std::sync::Mutex::new(OpenEvents::default()),
        thin: thin::Front::default(),
    })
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
extern "system" fn close(this: This) -> HRESULT {
    let _zone = leila_tracy::zone!("list: close");
    if let Some(host) = host_list_made(this) {
        let state = unsafe { &(*this.cast::<List>()).state };
        {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            state.flush_kept(host);
            state.closed();
        }
        crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
        host.close();
    }
    S_OK
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    leila_tracy::title_thread_name("title: records lists");
    crate::host::recording_thread();
    if !thin::on() {
        recording_priority();
    }
    let _zone = leila_tracy::zone!("list: reset");
    if crate::feed::clock_log_all() {
        crate::gapcount::rate_reset(this as usize, pipeline);
    }
    crate::dlssfg::discard_recording(this);
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).clear();
    {
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.earlier.clear();
        list.gate.clear();
        list.taken.store(false, std::sync::atomic::Ordering::Relaxed);
        list.worked.store(false, std::sync::atomic::Ordering::Relaxed);
        list.syncs.store(0, std::sync::atomic::Ordering::Relaxed);
        list.open_events
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    with_state_raw(this, false, |host, state| {
        crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
        host.reset();
        crate::cardzones::own(host, crate::cardzones::START);
        state.reset(pipeline);
        state.borrow_worked();
    });
    S_OK
}

fn recording_priority() {
    let mode = crate::perf_flags::opt_record_priority();
    if mode == 0 {
        return;
    }
    let phase = RECORD_PRIORITY_PHASE.load(std::sync::atomic::Ordering::Relaxed);
    let want = record_priority_wanted(mode, phase);
    #[cfg(not(windows))]
    let _ = want;
    #[cfg(windows)]
    {
        use std::cell::Cell;
        use windows::Win32::System::Threading::{
            GetCurrentThread, GetCurrentThreadId, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY,
            THREAD_PRIORITY_HIGHEST,
        };
        const UNSEEN: i32 = i32::MIN;
        const LEFT: i32 = i32::MAX;
        thread_local! {
            static RAISED_FROM: Cell<i32> = const { Cell::new(UNSEEN) };
            static NAMED: Cell<bool> = const { Cell::new(false) };
        }
        RAISED_FROM.with(|from| {
            let was = from.get();
            if was == LEFT || (!want && was == UNSEEN) {
                return;
            }
            unsafe {
                let thread = GetCurrentThread();
                if want && was == UNSEEN {
                    let now = GetThreadPriority(thread);
                    let raised = now < THREAD_PRIORITY_HIGHEST.0
                        && SetThreadPriority(thread, THREAD_PRIORITY_HIGHEST).is_ok();
                    from.set(if raised { now } else { LEFT });
                    if !NAMED.with(|n| n.replace(true)) {
                        tracing::info!(
                            thread = GetCurrentThreadId(),
                            priority = now,
                            "recording threads: a thread that records the title's lists {}",
                            if raised { "raised to HIGHEST" } else { "left as it is" },
                        );
                    }
                } else if !want && was != UNSEEN && SetThreadPriority(thread, THREAD_PRIORITY(was)).is_ok() {
                    from.set(UNSEEN);
                }
            }
        });
    }
    #[cfg(not(windows))]
    let _ = want;
}

static RECORD_PRIORITY_PHASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn record_priority_wanted(mode: u8, phase: bool) -> bool {
    match mode {
        0 => false,
        1 => true,
        _ => phase,
    }
}

pub(crate) fn record_priority_line() {
    if crate::perf_flags::record_priority_if_read() != 2 || crate::flip::armed() {
        return;
    }
    let was = RECORD_PRIORITY_PHASE.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        "recording threads (LEILA_OPT_RECORD_PRIORITY=ab): {} over the frames of the line above, {} from now",
        if was { "raised" } else { "as the title made them" },
        if was { "as the title made them" } else { "raised" },
    );
}

#[cfg(test)]
mod record_priority_tests {
    use super::record_priority_wanted;

    #[test]
    fn unset_never_raises() {
        assert!(!record_priority_wanted(0, false));
        assert!(!record_priority_wanted(0, true));
    }

    #[test]
    fn on_always_raises() {
        assert!(record_priority_wanted(1, false));
        assert!(record_priority_wanted(1, true));
    }

    #[test]
    fn ab_follows_the_frame_rate_lines() {
        assert!(!record_priority_wanted(2, false));
        assert!(record_priority_wanted(2, true));
    }

    #[cfg(not(windows))]
    #[test]
    fn inert_off_windows() {
        assert_eq!(crate::perf_flags::opt_record_priority(), 0);
        assert_eq!(crate::perf_flags::record_priority_if_read(), 0);
        super::record_priority_line();
        assert!(super::RECORD_PRIORITY_PHASE.load(std::sync::atomic::Ordering::Relaxed));
    }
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

enum LegacyBarrierHost<T, H> {
    Null,
    Owned(This, H),
    Twin(This, T),
}

fn resolve_legacy_barrier<T, H>(
    b: &Barrier,
    mut resolve: impl FnMut(This, bool) -> Option<LegacyBarrierHost<T, H>>,
    mut hold_twin: impl FnMut(T),
    mut hold_owned: impl FnMut(H),
) -> Option<Barrier> {
    let mut commit = |resolved: Option<LegacyBarrierHost<T, H>>, fallback: This| -> This {
        match resolved {
            None => fallback,
            Some(LegacyBarrierHost::Null) => std::ptr::null(),
            Some(LegacyBarrierHost::Owned(ptr, owned)) => {
                hold_owned(owned);
                ptr
            }
            Some(LegacyBarrierHost::Twin(ptr, twin)) => {
                hold_twin(twin);
                ptr
            }
        }
    };
    match b.kind {
        1 => {
            let first = if b.first.is_null() { None } else { Some(resolve(b.first, false)?) };
            let second = if b.second == 0 { None } else { Some(resolve(b.second as This, false)?) };
            Some(Barrier {
                first: commit(first, b.first),
                second: commit(second, std::ptr::null()) as u64,
                ..*b
            })
        }
        2 => {
            let first = if b.first.is_null() { None } else { Some(resolve(b.first, true)?) };
            Some(Barrier {
                first: commit(first, b.first),
                ..*b
            })
        }
        _ => None,
    }
}

fn host_barrier(list: &crate::host::HostList, b: &Barrier) -> Option<Barrier> {
    use windows::core::Interface;
    if b.kind == 0 {
        const BEGIN_ONLY: u32 = 1;
        if b.flags & BEGIN_ONLY != 0 {
            return None;
        }
        if crate::resource::host_copy(b.first).is_some() {
            let (subresource, before) = (b.second as u32, (b.second >> 32) as u32);
            crate::barriers::title_transition(list, b.first as usize, subresource, before, b.last as u32);
        }
        return None;
    }
    let resolve = |r: This, prefer_twin: bool| -> Option<
        LegacyBarrierHost<
            std::sync::Arc<crate::resource::Twin>,
            std::sync::Arc<crate::resource::HostTexture>,
        >,
    > {
        let made = crate::resource::host_side(r, prefer_twin)?;
        let twin = made.twin();
        let copy = made.copy;
        if prefer_twin
            && let Some(twin) = twin
        {
            #[cfg(feature = "diagnostics")]
            let _ = crate::resource::twin_resource(r);
            return Some(LegacyBarrierHost::Twin(
                twin.colour.texture.as_raw().cast_const().cast(),
                twin,
            ));
        }
        if copy.rest().is_some() {
            Some(LegacyBarrierHost::Owned(
                copy.texture.as_raw().cast_const().cast(),
                copy,
            ))
        } else {
            Some(LegacyBarrierHost::Null)
        }
    };
    resolve_legacy_barrier(
        b,
        resolve,
        |twin| list.holds_twin(&twin),
        |copy| list.hold(Box::new(copy)),
    )
}

fn legacy_fits(list: &crate::host::HostList, b: &Barrier) -> bool {
    const BEGIN_ONLY: u32 = 1;
    if b.kind != 0 || b.flags & BEGIN_ONLY != 0 || crate::resource::host_copy(b.first).is_none() {
        return true;
    }
    let (subresource, before) = (b.second as u32, (b.second >> 32) as u32);
    crate::barriers::transition_fits(list, b.first as usize, subresource, before, b.last as u32)
}

pub(crate) fn to_direct(this: This) {
    to_direct_with(this, crate::pix::forward_enabled(), fresh_list);
}

fn to_direct_with(this: This, forward_pix: bool, make_fresh: impl FnOnce(bool) -> Option<crate::host::HostList>) {
    let this = thin::for_external(this);
    if this.is_null() {
        return;
    }
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = host_of_list(list) else {
        return;
    };
    if !current.compute {
        return;
    }
    list.state.lock().unwrap_or_else(|e| e.into_inner()).flush_kept(current);
    let fresh = make_fresh(false).or_else(|| fresh_list(false))
        .unwrap_or_else(|| crate::host::fail(format_args!("no DIRECT list for compute handoff")));
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n == 0 || (n + 1).is_power_of_two() {
        tracing::info!(
            times = n + 1,
            "async compute: a title compute list goes on in a direct list (what it records next a compute list does \
             not take as it is; said at 1, 2, 4, 8... times)"
        );
    }
    let open = crate::query::hand_over(current);
    current.close();
    if let Some(done) = replace_host(list, fresh) {
        let waits = std::mem::take(&mut list.gate);
        list.earlier.push(Part { waits, host: done });
    }
    if let Some(host) = host_made(list) {
        list.state.lock().unwrap_or_else(|e| e.into_inner()).replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, forward_pix);
    }
}

const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    let _zone = leila_tracy::zone_fine!("list: barrier");
    if let Some(mut list) = host_list(this)
        && !barriers.is_null()
    {
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        if list.compute && !barriers.iter().all(|b| legacy_fits(list, b)) {
            to_direct(this);
            let Some(direct) = host_list(this) else { return 0 };
            list = direct;
        }
        let mut host: Vec<Barrier> = barriers
            .iter()
            .filter_map(|b| host_barrier(list, b))
            .collect();
        if barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        }) {
            host.push(UAV_BARRIER);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
        }
        if !host.is_empty() {
            list.flush_pending_barriers();
            list.note_gpu_work();
            list.noted_barrier();
            #[cfg(feature = "diagnostics")]
            crate::barriers::other_barrier(list);
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            let host = unsafe {
                std::slice::from_raw_parts(
                    host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host.len(),
                )
            };
            crate::waits::noted(Some(list), crate::waits::By::TitleLegacy);
            unsafe { list.list.ResourceBarrier(host) };
        }
    }
    0
}

#[cfg_attr(feature = "diagnostics", track_caller)]
pub(crate) fn uses(list: &crate::host::HostList, resource: This, state: u32) {
    if let Some(copy) = crate::resource::host_copy(resource) {
        list.uses(resource, &copy, state);
    }
}

const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;

fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copies: a range reaches outside its buffer");
        return None;
    }
    Some(unsafe { data.add(offset as usize) })
}

fn copy_owned(list: &crate::host::HostList, dst: u64, src: u64, len: u64) -> bool {
    let n = len as usize;
    crate::bufobj::destination(dst as usize, n);
    let owned_side = crate::regions::owned(dst as usize, n)
        || crate::regions::owned(src as usize, n)
        || crate::heapfeed::holds(dst, len)
        || crate::heapfeed::holds(src, len)
        || crate::pieces::holds(dst, len)
        || crate::pieces::holds(src, len);
    if len == 0 || !(owned_side || crate::bufobj::in_one(src as usize, n)) {
        if len > 0 && (crate::regions::touches_taken(dst as usize, n) || crate::regions::touches_taken(src as usize, n)) {
            crate::regions::refused(crate::regions::Refused::CopyPart, dst as usize, n);
        }
        return false;
    }
    let (Some(from), Some(to), Some(host)) =
        (crate::shadow::find(src, len), crate::shadow::find(dst, len), crate::host::host())
    else {
        if !owned_side {
            return false;
        }
        crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
        return true;
    };
    if from.left(src) < len || to.left(dst) < len {
        if !owned_side {
            return false;
        }
        crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
        return true;
    }
    from.refresh(list, src, len, crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, len));
    to.refresh(list, dst, len, crate::askwhy::Ask::sized(crate::askwhy::Who::CopyDest, len));
    to.gpu_writes(list, dst, len);
    let (at, into) = (from.offset(src), to.offset(dst));
    #[cfg(feature = "diagnostics")]
    if owned_side {
        crate::regions::on_card(dst as usize, src as usize, n);
        list.note_op(|| format!("title copy {src:#x} -> {dst:#x} ({len:#x} bytes) on the card, memory the GPU owns"));
    } else {
        list.note_op(|| format!("title copy {src:#x} -> {dst:#x} ({len:#x} bytes) on the card, from a buffer object's copy"));
    }
    crate::barriers::wait_buffers(list, crate::barriers::Wait::CopyBefore, &[&from.buffer, &to.buffer]);
    unsafe {
        if std::sync::Arc::ptr_eq(&from, &to) {
            use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE};
            let Some(through) = host.uav_buffer(crate::hostmem::Pool::Bind, len) else {
                crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
                return true;
            };
            list.list.CopyBufferRegion(&through, 0, &from.buffer, at, len);
            list.list.ResourceBarrier(&[crate::host::transition(
                &through,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.list.CopyBufferRegion(&to.buffer, into, &through, 0, len);
            list.keep(&through);
        } else {
            list.list.CopyBufferRegion(&to.buffer, into, &from.buffer, at, len);
        }
    }
    list.note_work();
    crate::barriers::wait_buffers(list, crate::barriers::Wait::CopyAfter, &[&from.buffer, &to.buffer]);
    true
}

extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    let _zone = leila_tracy::zone_fine!("list: copy buffer region");
    if let Some(list) = host_list(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
        && !crate::rt::size_copied(list, to as usize, from as usize, len)
        && !copy_owned(list, to as u64, from as u64, len)
    {
        list.defer_copy(to, from, len as usize, crate::host::StepFrom::CopyRegion);
    }
}

fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copies: a copy between a stand-in target and title-format texels skipped (said once)")
        });
    }
    unlike
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    let _zone = leila_tracy::zone_fine!("list: copy resource");
    let Some(list) = host_list(this) else {
        return;
    };
    list.flush_pending_barriers();
    list.note_work();
    if let (Some(to), Some(from)) = (
        crate::resource::host_resource(dst),
        crate::resource::host_resource(src),
    ) {
        if unlike(dst, src) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(from) {
            crate::texture::used(src);
        }
        uses(list, dst, COPY_DEST);
        uses(list, src, COPY_SOURCE);
        crate::texture::host_written(dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
        unsafe { list.list.CopyResource(to, from) };
    } else if let (Some((to, a)), Some((from, b))) = (
        crate::resource::buffer_bytes(dst),
        crate::resource::buffer_bytes(src),
    ) && !copy_owned(list, to as u64, from as u64, a.min(b))
    {
        list.defer_copy(to, from, a.min(b) as usize, crate::host::StepFrom::CopyResource);
    }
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
    let _zone = leila_tracy::zone_fine!("list: copy texture region");
    use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    let (Some(list), Some(&dst), Some(&src)) = (host_list(this), unsafe { dst.as_ref() }, unsafe {
        src.as_ref()
    }) else {
        return;
    };
    list.flush_pending_barriers();
    list.note_work();
    let Some(to) = crate::resource::host_resource(dst.resource) else {
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let made = read_back(list, dst, x, y, z, src, source_box);
        if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
            static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                return;
            }
            let source = crate::resource::host_resource(src.resource).map(|r| {
                let d = unsafe { r.GetDesc() };
                format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
            });
            tracing::debug!(
                copies = n,
                made = ?made,
                source = ?source,
                source_kind = src.kind,
                destination_kind = dst.kind,
                destination_offset = dst.footprint.offset,
                destination_bytes = ?dst.footprint.bytes(),
                "copies: a texture to buffer copy (a read back)"
            );
        }
        return;
    };
    if unlike(dst.resource, src.resource) {
        return;
    }
    let mut from = src;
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
        let (buffer, offset) = if crate::regions::owned(data as usize, bytes as usize) {
            let Some(placed) = owned_footprint_source(list, host, data as u64, bytes) else {
                return;
            };
            placed
        } else {
            let Some((buffer, staging)) = list.upload(host, bytes) else {
                return;
            };
            if crate::hairtables::read_at_recording(dst.kind == FOOTPRINT, dst.resource as usize) {
                list.fill_now(staging, data, bytes as usize);
            } else {
                list.defer_fill(staging, data, bytes as usize, crate::host::StepFrom::FillFootprint);
            }
            (buffer, 0)
        };
        from.resource = buffer.as_raw().cast_const().cast();
        from.footprint.offset = offset;
        #[cfg(feature = "diagnostics")]
        {
            read = Some((unsafe { buffer.GetGPUVirtualAddress() } + offset, bytes));
        }
        _upload = buffer;
    } else {
        let Some(texture) = crate::resource::host_resource(src.resource) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(texture) {
            crate::texture::used(src.resource);
        }
        uses(list, src.resource, COPY_SOURCE);
        from.resource = texture.as_raw().cast_const().cast();
    }
    uses(list, dst.resource, COPY_DEST);
    crate::texture::host_written(dst.resource);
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
    const _: () = assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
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
}

fn owned_footprint_source(
    list: &crate::host::HostList,
    host: &crate::host::Host,
    data: u64,
    bytes: u64,
) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
    };
    let Some(shadow) = crate::shadow::find(data, bytes).filter(|s| s.left(data) >= bytes) else {
        crate::regions::refused(crate::regions::Refused::Copy, data as usize, bytes as usize);
        return None;
    };
    shadow.refresh(list, data, bytes, crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, bytes));
    #[cfg(feature = "diagnostics")]
    crate::regions::on_card(0, data as usize, bytes as usize);
    let at = shadow.offset(data);
    crate::barriers::wait_buffers(list, crate::barriers::Wait::CopyBefore, &[&shadow.buffer]);
    list.note_work();
    if at.is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)) {
        return Some((shadow.buffer.clone(), at));
    }
    let Some(through) = host.uav_buffer(crate::hostmem::Pool::Bind, bytes) else {
        crate::regions::refused(crate::regions::Refused::Copy, data as usize, bytes as usize);
        return None;
    };
    unsafe {
        list.list.CopyBufferRegion(&through, 0, &shadow.buffer, at, bytes);
        list.list.ResourceBarrier(&[crate::host::transition(
            &through,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    list.keep(&through);
    Some((through, 0))
}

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
    if dst.kind != FOOTPRINT || src.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    if (x, y, z) != (0, 0, 0) {
        return Err("a destination corner other than the footprint's");
    }
    let host = crate::host::host().ok_or("no host")?;
    let (footprint, [size, row, rows, pitch]) = dst.footprint.host_rows().ok_or("an unknown format")?;
    let bytes = pitch * (rows - 1) + row;
    let data = buffer_range(dst.resource, dst.footprint.offset, bytes).ok_or("a destination outside its buffer")?;
    crate::bufobj::destination(data as usize, bytes as usize);
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    let owned = if crate::regions::owned(data as usize, bytes as usize) {
        use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT;
        let mut title = dst.footprint;
        title.offset = 0;
        let copy = crate::shadow::find(data as u64, bytes).filter(|s| s.left(data as u64) >= bytes);
        let Some(copy) = copy.filter(|c| {
            title == footprint && c.offset(data as u64).is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT))
        }) else {
            crate::regions::refused(crate::regions::Refused::ReadBack, data as usize, bytes as usize);
            return Err("into memory the GPU owns, with rows or an offset the host cannot copy to");
        };
        copy.refresh(list, data as u64, bytes, crate::askwhy::Ask::sized(crate::askwhy::Who::CopyDest, bytes as u64));
        copy.gpu_writes(list, data as u64, bytes);
        #[cfg(feature = "diagnostics")]
        crate::regions::on_card(data as usize, 0, bytes as usize);
        title.offset = copy.offset(data as u64);
        Some((copy.buffer.clone(), title))
    } else {
        None
    };
    if let Some((buffer, placed)) = owned {
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(texture) {
            crate::texture::used(src.resource);
        }
        uses(list, src.resource, COPY_SOURCE);
        let mut from = src;
        from.resource = texture.as_raw().cast_const().cast();
        let mut to = dst;
        to.resource = buffer.as_raw().cast_const().cast();
        to.footprint = placed;
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        crate::barriers::wait_buffers(list, crate::barriers::Wait::CopyBefore, &[&buffer]);
        unsafe {
            list.list
                .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
        };
        list.note_work();
        crate::barriers::wait_buffers(list, crate::barriers::Wait::CopyAfter, &[&buffer]);
        return Ok(());
    }
    let buffer = host.read_back_buffer(crate::hostmem::Pool::ReadBack, size).ok_or("no read-back buffer")?;
    #[cfg(feature = "diagnostics")]
    if crate::texture::title_written(texture) {
        crate::texture::used(src.resource);
    }
    uses(list, src.resource, COPY_SOURCE);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {rows} rows of {row} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, dst.footprint.offset
        )
    });
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.defer_read_back(buffer, data, [row as usize, rows as usize, pitch as usize]);
    Ok(())
}

enum CopyBracket {
    Invalid,
    Unbracketed,
    Around(u32),
}

fn copy_bracket(layout: Option<u32>) -> CopyBracket {
    match layout {
        None => CopyBracket::Invalid,
        Some(layout) if crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE) => {
            CopyBracket::Unbracketed
        }
        Some(layout) => CopyBracket::Around(layout),
    }
}

fn readback_layout(this: This, copy: &std::sync::Arc<crate::resource::HostTexture>, sub: u32) -> Option<u32> {
    let submitted = copy.layout_of(sub)?;
    let this = thin::for_external(this);
    if this.is_null() {
        return None;
    }
    let list = unsafe { &*this.cast::<List>() };
    host_of_list(list).into_iter().chain(list.earlier.iter().rev().map(|p| &p.host))
        .find_map(|part| part.layout_stated_here(copy, sub))
        .or(Some(submitted))
}

pub(crate) fn copy_into_block(
    this: This,
    resource: This,
    subresource: u32,
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    let (Some(mut list), Some(copy)) = (host_list(this), crate::resource::host_copy(resource)) else {
        return false;
    };
    let layout = copy.rest().is_none().then(|| readback_layout(this, &copy, subresource)).flatten();
    if list.compute
        && layout.is_some_and(|l| l != crate::barriers::LAYOUT_UNDEFINED && crate::barriers::compute_holds(l).is_none())
    {
        to_direct(this);
        let Some(direct) = host_list(this) else { return false };
        list = direct;
    }
    list.flush_pending_barriers();
    list.note_work();
    let texture = &copy.texture;
    let bracket = if copy.rest().is_none() {
        match copy_bracket(layout) {
            CopyBracket::Invalid => return false,
            CopyBracket::Unbracketed => None,
            CopyBracket::Around(l) => {
                Some(crate::barriers::around(texture, [subresource, 0, 0, 0, 0, 0], l, crate::barriers::ACCESS_COPY_SOURCE))
            }
        }
    } else {
        None
    };
    #[cfg(feature = "diagnostics")]
    if crate::texture::title_written(texture) {
        crate::texture::used(resource);
    }
    uses(list, resource, COPY_SOURCE);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("copy of {resource:?} sub {subresource} into a readback item's block"));
    if let Some([to_barrier, _]) = bracket {
        crate::barriers::record_textures(&list.list, &[to_barrier]);
    } else if copy.rest().is_none() {
        crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    }
    unsafe {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
        };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    if let Some([_, from_barrier]) = bracket {
        crate::barriers::record_textures(&list.list, &[from_barrier]);
    } else if copy.rest().is_none() {
        list.note_work();
        crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
    }
    list.keep(buffer);
    true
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
    let _zone = leila_tracy::zone_fine!("list: resolve");
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        list.flush_pending_barriers();
        list.note_work();
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOLVE_MODE_AVERAGE;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        uses(list, dst, RESOLVE_DEST);
        uses(list, src, RESOLVE_SOURCE);
        crate::texture::host_written(dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = if crate::resource::stands_in(dst) { a.Format } else { DXGI_FORMAT(format as i32) };
            if (a.Width, a.Height) == (b.Width, b.Height) {
                list.list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format);
            } else {
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: a.Width.min(b.Width) as i32,
                    bottom: a.Height.min(b.Height) as i32,
                };
                list.list7.ResolveSubresourceRegion(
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
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    let _zone = leila_tracy::zone_fine!("list: clear");
    let (Some(list), Some(record)) = (host_list(this), crate::descriptor::rtv_record(handle))
    else {
        return;
    };
    list.flush_pending_barriers();
    list.note_work();
    let (Some(texture), Some(host)) = (
        crate::resource::host_resource(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    let Some(color) = (unsafe { color.as_ref() }) else {
        return;
    };
    let rects = (count > 0 && !rects.is_null()).then(|| {
        unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
    });
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear colour of {:#x} {}x{} f{} to {color:?}, {count} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || format!("colour to {color:?}, {count} rectangles"));
    const RENDER_TARGET: u32 = 0x4;
    let rtv = host.rtv(0, Some(texture), record.desc().as_ref());
    unsafe {
        uses(list, record.resource, RENDER_TARGET);
        list.list.ClearRenderTargetView(rtv, color, rects);
    }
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
    let _zone = leila_tracy::zone_fine!("list: clear");
    use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
    let (Some(list), Some(record)) = (host_list(this), crate::descriptor::dsv_record(handle))
    else {
        return;
    };
    list.flush_pending_barriers();
    list.note_work();
    let (Some(texture), Some(host)) = (
        crate::resource::host_resource(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    let rects = (count > 0 && !rects.is_null()).then(|| {
        unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
    });
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear depth of {:#x} {}x{} f{} flags {flags:#x} to {depth} stencil {stencil}, {count} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || {
        format!("depth flags {flags:#x} to {depth} stencil {stencil}, {count} rectangles")
    });
    const DEPTH_WRITE: u32 = 0x10;
    uses(list, record.resource, DEPTH_WRITE);
    if crate::resource::depth_and_unordered(record.resource) {
        crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let dsv = host.dsv(texture, record.depth_desc().as_ref());
    unsafe {
        list.list
            .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(flags as i32 & 3), depth, stencil, rects)
    };
}

extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    let _zone = leila_tracy::zone_fine!("list: copy memory");
    if let Some(list) = host_list(this)
        && dst != 0
        && src != 0
        && !copy_owned(list, dst, src, len)
    {
        let len = len as usize;
        list.defer(move || {
            if crate::texture::committed(src as *const u8, len)
                && crate::texture::committed(dst as *const u8, len)
            {
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
            }
        });
    }
}

extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

#[cfg(feature = "diagnostics")]
static DISPATCH_X: std::sync::Mutex<std::collections::BTreeMap<u32, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
static DISPATCH_X_RUN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(feature = "diagnostics")]
pub(crate) fn note_dispatch_x(threads: u64, groups: u64) {
    DISPATCH_X_RUN[0].fetch_add(threads, std::sync::atomic::Ordering::Relaxed);
    DISPATCH_X_RUN[1].fetch_add(groups, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn dispatch_x_line(frames: f64) {
    let by = std::mem::take(&mut *DISPATCH_X.lock().unwrap_or_else(|e| e.into_inner()));
    let by: Vec<String> = by.iter().map(|(flags, n)| format!("{flags:#x}: {:.1}", *n as f64 / frames)).collect();
    let [threads, groups] =
        [0, 1].map(|k| DISPATCH_X_RUN[k].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  DispatchX calls per frame by their flags: [{}]; those with bit 5 (x y z count threads) that ran asked for \
         {threads:.1} threads and {groups:.1} groups were dispatched (each count divided by the program's group size, \
         rounded up)",
        by.join(", ")
    );
}

const USE_THREAD_DIMENSIONS: u32 = 1 << 5;

extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    let _zone = leila_tracy::zone_fine!("list: dispatch");
    #[cfg(feature = "diagnostics")]
    {
        *DISPATCH_X.lock().unwrap_or_else(|e| e.into_inner()).entry(flags).or_default() += 1;
    }
    state::dispatch_x(this, x, y, z, flags & USE_THREAD_DIMENSIONS != 0);
}

extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    if let Some(host) = host_list(this) {
        host.flush_pending_barriers();
        crate::query::begin(host, heap, kind, index);
    }
}

extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    if let Some(host) = host_list(this) {
        host.flush_pending_barriers();
        crate::query::end(host, heap, kind, index);
    }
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
    let _zone = leila_tracy::zone_fine!("list: resolve queries");
    use crate::query::{BINARY_OCCLUSION as BINARY, OCCLUSION, PIPELINE_STATISTICS, TIMESTAMP};
    if let Some(list) = host_list(this) {
        list.flush_pending_barriers();
    }
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    if let Some((answers, at)) = crate::query::resolved(heap, kind, first, count) {
        if offset + at.len() as u64 * 8 > size {
            return;
        }
        if let Some(list) = host_list(this) {
            list.queries().hold(answers);
        }
        for (i, &from) in at.iter().enumerate() {
            let to = unsafe { data.add((offset + i as u64 * 8) as usize) };
            defer_write(this, to as u64, Written::Answer(from), 8);
        }
        return;
    }
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    if offset + u64::from(count) * bytes > size {
        return;
    }
    for i in 0..u64::from(count) {
        for piece in 0..bytes / 8 {
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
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

extern "system" fn set_pipeline(this: This, pipeline: This) {
    let _zone = leila_tracy::zone_fine!("list: set pipeline");
    crate::pipeline::bound(pipeline);
    if crate::feed::clock_log_all() {
        crate::gapcount::pipeline_set(this as usize, pipeline);
    }
    with_state(this, |_, state| state.set_pipeline(pipeline));
}

extern "system" fn sync_cache(this: This, flags: u32, control: u32, _address: u64, _size: u64) {
    #[cfg(feature = "diagnostics")]
    if let Some(list) = host_list(this) {
        crate::barriers::sync_seen(list, true, flags, control, "nothing recorded");
    }
    let _ = (this, flags, control);
}

extern "system" fn sync_wait(this: This, flags: u32, control: u32, _address: u64, _size: u64) {
    if !this.is_null() {
        unsafe { &*this.cast::<List>() }.syncs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(list) = host_list(this) {
        #[cfg(feature = "diagnostics")]
        crate::barriers::sync_seen(list, false, flags, control, "a global barrier ALL>ALL access COMMON>COMMON");
        crate::barriers::sync_wait(list);
        #[cfg(feature = "diagnostics")]
        crate::barriers::title_ordered_indirect(list);
    }
    let _ = (this, flags, control);
}

extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let _zone = leila_tracy::zone_fine!("list: allocate upload");
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    let at = unsafe { start.add(start.align_offset(align)) };
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    with_state(this, |_, s| s.upload_block(at as u64, size));
    at
}

extern "system" fn ignored_state(_: This) {}

extern "system" fn shading_rate(this: This, rate: u32) {
    if crate::feed::clock_log_all() {
        crate::gapcount::rate_set(this as usize, rate);
    }
}

mod state {
    use super::{This, with_state};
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
        with_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        with_state(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_state(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        with_state(this, |list, s| {
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        with_state(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
        with_state(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "system" fn quad_mask(this: This, mask: u64) {
        with_state(this, |_, s| s.set_quad_mask(mask));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_state(this, |_, s| s.set_heaps(items(heaps, count)));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        let _zone = leila_tracy::zone_fine!("list: table");
        with_state(this, |_, s| s.set_table(true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        let _zone = leila_tracy::zone_fine!("list: table");
        with_state(this, |_, s| s.set_table(false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_state(this, |_, s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_state(this, |_, s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        let _zone = leila_tracy::zone_fine!("list: constants");
        with_state(this, |_, s| {
            s.set_constants(true, slot, items(values, count), offset)
        });
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        let _zone = leila_tracy::zone_fine!("list: constants");
        with_state(this, |_, s| {
            s.set_constants(false, slot, items(values, count), offset)
        });
    }
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        let _zone = leila_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(true, slot, address, false);
        with_state(this, |_, s| s.set_view(true, slot, address, 0));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        let _zone = leila_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(false, slot, address, false);
        with_state(this, |_, s| s.set_view(false, slot, address, 0));
    }
    pub(super) fn root_size(compute: bool, uav: bool, slot: u32, address: u64) -> u64 {
        let size = crate::rootsize::bound(compute, uav, slot, address);
        #[cfg(feature = "diagnostics")]
        {
            let sizeless = crate::rootsize::is_hooked() && address != 0 && size.is_none();
            crate::writers::view(compute, slot, address, sizeless);
        }
        size.unwrap_or(0)
    }
    pub(super) extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
        let _zone = leila_tracy::zone_fine!("list: root view");
        let size = root_size(true, false, slot, address);
        with_state(this, |_, s| s.set_view(true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
        let _zone = leila_tracy::zone_fine!("list: root view");
        let size = root_size(false, false, slot, address);
        with_state(this, |_, s| s.set_view(false, slot, address, size));
    }
    pub(super) extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
        let _zone = leila_tracy::zone_fine!("list: root view");
        let size = root_size(true, true, slot, address);
        with_state(this, |_, s| s.set_view(true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
        let _zone = leila_tracy::zone_fine!("list: root view");
        let size = root_size(false, true, slot, address);
        with_state(this, |_, s| s.set_view(false, slot, address, size));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        let _zone = leila_tracy::zone_fine!("list: index buffer");
        with_state(this, |_, s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        let _zone = leila_tracy::zone_fine!("list: vertex buffers");
        with_state(this, |_, s| {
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
        let _zone = leila_tracy::zone_fine!("list: targets");
        let mut fixed = [0u64; 8];
        let more: Vec<u64>;
        let handles: &[u64] = if one_range != 0 && !handles.is_null() {
            let first = unsafe { *handles };
            match fixed.get_mut(..count as usize) {
                Some(fixed) => {
                    for (i, h) in fixed.iter_mut().enumerate() {
                        *h = first + 128 * i as u64;
                    }
                    fixed
                }
                None => {
                    more = (0..u64::from(count)).map(|i| first + 128 * i).collect();
                    &more
                }
            }
        } else {
            let given = items(handles, count);
            match fixed.get_mut(..given.len()) {
                Some(fixed) => {
                    fixed.copy_from_slice(given);
                    fixed
                }
                None => {
                    more = given.to_vec();
                    &more
                }
            }
        };
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state(this, |list, s| s.set_targets(list, &handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        let _zone = leila_tracy::zone_fine!("list: draw");
        super::count_draw();
        super::cut_long(this, crate::arc_lists::WORK);
        with_state(this, |list, s| {
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        let _zone = leila_tracy::zone_fine!("list: dispatch");
        super::count_dispatch();
        super::cut_long(this, crate::arc_lists::WORK);
        with_state(this, |list, s| s.dispatch(list, x, y, z, false));
    }
    pub(super) fn dispatch_x(this: This, x: u32, y: u32, z: u32, threads: bool) {
        super::count_dispatch();
        super::cut_long(this, crate::arc_lists::WORK);
        with_state(this, |list, s| s.dispatch(list, x, y, z, threads));
    }
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        let _zone = leila_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)"));
        }
        super::cut_long(this, crate::arc_lists::mesh_units());
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        let _zone = leila_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if indirect != 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
            return;
        }
        super::cut_long(this, crate::arc_lists::mesh_units());
        with_state(this, |list, s| s.dispatch_mesh(list, x));
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        let _zone = leila_tracy::zone_fine!("list: draw");
        super::count_draw();
        super::cut_long(this, crate::arc_lists::WORK);
        with_state(this, |list, s| {
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

fn count_draw() {
    if cfg!(feature = "diagnostics") { DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
    crate::framewaits::happened(crate::framewaits::Then::Draw);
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
    let _zone = leila_tracy::zone_fine!("list: ExecuteIndirect");
    count_draw();
    let Some((stride, args)) = crate::signature::layout(signature) else {
        return;
    };
    let address = crate::resource::buffer_bytes(arguments).map(|(p, _)| p as u64 + offset);
    let counter = crate::resource::buffer_bytes(count).map(|(p, _)| p as u64 + count_offset);
    let mut outcome = crate::draw::Prepare::Dropped;
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let weight = if *kind == 10 { crate::arc_lists::mesh_units() } else { crate::arc_lists::WORK };
        cut_long(this, weight);
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        with_state(this, |list, s| {
            outcome = s.execute_indirect(list, (kind, stride, max), address, counter);
            if kind == DISPATCH && outcome == crate::draw::Prepare::Dropped {
                s.light_left_out();
            }
            if kind != DISPATCH && outcome != crate::draw::Prepare::MaskedOut {
                s.queried(list, outcome == crate::draw::Prepare::Ready);
            }
        });
    } else {
        #[cfg(feature = "diagnostics")]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if outcome != crate::draw::Prepare::Dropped {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::warn!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution: dropped (said once per signature)"
        );
    }
}

pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    if cfg!(feature = "diagnostics") { DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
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
    mask: Option<u32>,
}

impl ValueWait {
    pub(crate) fn met(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let (address, bytes) = self.place();
        if address == 0 {
            return true;
        }
        let mut raw = [0u8; 8];
        if !crate::host::read_into(address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    pub(crate) fn now(&self) -> Option<u64> {
        let (address, bytes) = self.place();
        let mut raw = [0u8; 8];
        (address != 0 && crate::host::read_into(address as *const u8, &mut raw[..bytes]))
            .then(|| u64::from_le_bytes(raw))
    }

    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.mask.is_some() { 4 } else { 8 })
    }

    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let value = self.mask.map_or(value, |mask| u64::from(value as u32 & mask));
        let reference = self.reference;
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

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, mask: Option<u32>) {
    let _zone = leila_tracy::zone_fine!("list: wait for a memory value");
    let wait = ValueWait {
        address,
        comparison,
        reference,
        mask,
    };
    #[cfg(feature = "diagnostics")]
    {
        static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
            tracing::debug!(
                address = format_args!("{address:#x}"),
                comparison,
                reference,
                ?mask,
                met = wait.met(),
                "command lists: a list waits for a memory value"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} mask {mask:#x?} met {}",
                wait.met()
            )
        });
    }
    cut(this, wait);
}
extern "system" fn wait_value(
    this: This,
    address: u64,
    comparison: u32,
    reference: u32,
    mask: u32,
    _flags: u32,
) {
    wait_for(this, address, comparison, u64::from(reference), Some(mask));
}
extern "system" fn wait_value64(
    this: This,
    address: u64,
    comparison: u32,
    reference: u64,
    _flags: u32,
) {
    wait_for(this, address, comparison, reference, None);
}

extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let _zone = leila_tracy::zone_fine!("list: barrier groups");
    #[cfg(feature = "diagnostics")]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
    }
    if count > 0
        && let Some(mut list) = host_list(this)
    {
        let mut orders = crate::barriers::title_groups(list, count, groups);
        if orders.is_err() {
            to_direct(this);
            let Some(direct) = host_list(this) else { return };
            list = direct;
            orders = crate::barriers::title_groups(list, count, groups);
        }
        let _orders = orders.expect("a DIRECT list accepts the retried group");
        #[cfg(feature = "diagnostics")]
        if _orders {
            crate::barriers::title_ordered_indirect(list);
        }
    }
}

extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    crate::queues::write(crate::queues::WRITE_VALUE32);
    value_written(this, address, u64::from(value));
    write_value(this, address, Written::Value(u64::from(value)), 4);
}
extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    crate::queues::write(match what {
        Written::GpuTimestamp => crate::queues::WRITE_GPU_CLOCK,
        Written::SystemTimestamp => crate::queues::WRITE_SYSTEM_CLOCK,
        _ => crate::queues::WRITE_VALUE64,
    });
    if let Written::Value(value) = what {
        value_written(this, address, value);
        write_value(this, address, what, 8);
    } else {
        defer_write(this, address, what, 8);
    }
}

fn write_value(this: This, address: u64, what: Written, bytes: usize) {
    if address != 0 && crate::host::late() && host_list(this).is_some() && waited(address, bytes) {
        crate::queues::write(crate::queues::WRITE_WAITED);
        end_at_write(this, address, what, bytes);
        return;
    }
    defer_write(this, address, what, bytes);
}

fn value_written(this: This, address: u64, value: u64) {
    let _zone = leila_tracy::zone_fine!("list: write a value");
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
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    if let Some(list) = host_list(this) {
        defer_write_on(list, address, what, bytes);
        return;
    }
    let _ = this;
    what.write(address as *mut u8, bytes);
}

fn defer_write_on(list: &crate::host::HostList, address: u64, what: Written, bytes: usize) {
    if crate::pieces::holds(address, bytes as u64) {
        crate::pieces::refused(crate::pieces::Refused::ListWrite, address, bytes as u64);
        return;
    }
    crate::bufobj::destination(address as usize, bytes);
    if crate::regions::touches_owned(address as usize, bytes) {
        crate::regions::refused(crate::regions::Refused::Write, address as usize, bytes);
    }
    list.defer_write(address as *mut u8, what, bytes);
}

fn replay_open_pix_if(list: &List, host: &crate::host::HostList, forward: bool) {
    if !forward {
        return;
    }
    for name in &list
        .open_events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .names
    {
        host.pix_begin_event(name);
    }
}

fn apply_pix_marker(this: This, marker: crate::pix::DecodedMarker) {
    apply_pix_marker_if(this, marker, crate::pix::forward_enabled());
}

fn apply_pix_marker_if(this: This, marker: crate::pix::DecodedMarker, forward: bool) {
    crate::pix::log_marker("list", &marker);
    if !forward || this.is_null() {
        return;
    }
    let list = unsafe { &*this.cast::<List>() };
    let Some(host) = host_made(list) else {
        return;
    };
    match marker.kind {
        crate::pix::EventKind::SetMarker => host.pix_set_marker(&marker.name),
        crate::pix::EventKind::BeginEvent => {
            let mut open = list.open_events.lock().unwrap_or_else(|e| e.into_inner());
            if open.names.len() >= crate::pix::MAX_LIST_EVENT_DEPTH {
                open.overflow = open.overflow.saturating_add(1);
                return;
            }
            host.pix_begin_event(&marker.name);
            open.names.push(marker.name);
        }
        crate::pix::EventKind::EndEvent => {
            let mut open = list.open_events.lock().unwrap_or_else(|e| e.into_inner());
            if open.overflow > 0 {
                open.overflow -= 1;
                return;
            }
            if open.names.pop().is_some() {
                host.pix_end_event();
            }
        }
    }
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
        crate::pix::log_timing_marker("list", opcode);
    }
}

const METHODS: [(usize, *const ()); 55] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),
    (8, list_type as *const ()),
    (9, close as *const ()),
    (10, reset as *const ()),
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
    (43, state::compute_srv as *const ()),
    (44, state::graphics_srv as *const ()),
    (45, state::compute_uav as *const ()),
    (46, state::graphics_uav as *const ()),
    (47, state::index_buffer as *const ()),
    (48, state::vertex_buffers as *const ()),
    (50, state::targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (56, set_marker as *const ()),
    (57, begin_event as *const ()),
    (58, end_event as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, state::depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (73, ignored_state as *const ()),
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
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, reset_x as *const ()),
];

const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

const NEWER_METHODS: [(usize, *const ()); 5] = [
    (59, insert_gpu_marker as *const ()),
    (60, insert_timing_marker as *const ()),
    (142, state::quad_mask as *const ()),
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
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));

mod thin;
pub(crate) use thin::{defer_rr_evaluate, is_front, rr_early};

pub fn translator_priority() -> i32 {
    thin::priority_level()
}

pub fn thin_on() -> bool {
    thin::on()
}

pub(crate) fn thin_frame(now: std::time::Instant) {
    thin::frame(now);
}

pub(crate) fn thin_submitted(lists: &[This], early: Option<&mut crate::queue::Early>) -> Vec<This> {
    thin::submitted(lists, early)
}

pub fn thin_drain() -> Option<impl Sized> {
    thin::drain()
}

pub fn thin_parallel_rewrites(on: bool) {
    thin::parallel_rewrites(on);
}

pub(crate) fn table_reading(i: u32) -> Option<impl Sized> {
    thin::reading(i)
}

pub(crate) fn tables_rewriting() -> bool {
    thin::rewriting()
}

pub(crate) fn table_writing(i: u32) {
    thin::table_writing(i);
}

pub(crate) fn submitted_as(this: This) -> This {
    if thin::on() { thin::submitted_as(this) } else { this }
}

#[cfg(test)]
mod wait_tests;

#[cfg(test)]
mod copy_bracket_tests {
    use super::{CopyBracket, copy_bracket};
    use crate::barriers::{
        ACCESS_COPY_SOURCE, LAYOUT_COMMON, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS, WHOLE, holds, resolve_subresource_layout,
    };

    #[test]
    fn out_of_range_subresource_fails_closed() {
        let shape = [2, 3, 2];
        let total = shape[0] * shape[1] * shape[2];
        let entries = [(WHOLE, LAYOUT_COPY_SOURCE)];

        let last = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, total - 1).unwrap();
        assert!(matches!(copy_bracket(Some(last)), CopyBracket::Unbracketed));

        for subresource in [total, total + 1, u32::MAX] {
            assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, subresource), None);
            assert!(matches!(copy_bracket(None), CopyBracket::Invalid));
        }
    }

    #[test]
    fn copy_bracket_separates_held_and_unheld_layouts_from_invalid() {
        assert!(matches!(copy_bracket(None), CopyBracket::Invalid));
        for layout in [LAYOUT_COPY_SOURCE, LAYOUT_COMMON] {
            assert!(holds(layout, ACCESS_COPY_SOURCE));
            assert!(matches!(copy_bracket(Some(layout)), CopyBracket::Unbracketed));
        }
        for layout in [LAYOUT_COPY_DEST, LAYOUT_UNORDERED_ACCESS] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE));
            assert!(matches!(copy_bracket(Some(layout)), CopyBracket::Around(l) if l == layout));
        }
    }
}

#[cfg(test)]
mod pix_table_tests {
    use super::*;
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
    use crate::pix::{DecodedMarker, EventKind, MAX_LIST_EVENT_DEPTH, MarkerColor};

    fn test_list(host: crate::host::HostList) -> Box<List> {
        let host_cell = std::sync::OnceLock::new();
        let _ = host_cell.set(Some(host));
        Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: host_cell,
            auto_host: false,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            open_events: std::sync::Mutex::new(OpenEvents::default()),
            thin: thin::Front::default(),
        })
    }

    #[test]
    fn lazy_host_list_switch_takes_the_usual_on_words() {
        for on in ["1", "on", "true", "YES", " true "] {
            assert!(parse_lazy_host_lists(Some(on)), "{on:?}");
        }
        for off in [None, Some("0"), Some("off"), Some("no"), Some("junk"), Some("")] {
            assert!(!parse_lazy_host_lists(off), "{off:?}");
        }
    }

    #[test]
    fn a_lazy_host_list_is_not_made_for_a_list_never_used() {
        let mut list = Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: std::sync::OnceLock::new(),
            auto_host: true,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            open_events: std::sync::Mutex::new(OpenEvents::default()),
            thin: thin::Front::default(),
        });
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        assert!(host_made(&list).is_none());
        let (taken, order) = detach(&[this]);
        assert!(taken.is_empty() && order.is_empty(), "nothing recorded, nothing submitted");
        assert!(list.host.get().is_none(), "detach did not make a host list for an unused list");
    }

    fn marker(kind: EventKind, name: &str) -> DecodedMarker {
        DecodedMarker {
            kind,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        }
    }

    #[test]
    fn old_and_newer_list_marker_slots_match_title_layout() {
        let older = list_table(false);
        assert_eq!(older[56], set_marker as *const ());
        assert_eq!(older[57], begin_event as *const ());
        assert_eq!(older[58], end_event as *const ());
        assert_eq!(older[59], execute_indirect as *const ());
        assert_eq!(older[60], copy_memory as *const ());

        let newer = list_table(true);
        assert_eq!(newer[56], set_marker as *const ());
        assert_eq!(newer[57], begin_event as *const ());
        assert_eq!(newer[58], end_event as *const ());
        assert_eq!(newer[59], insert_gpu_marker as *const ());
        assert_eq!(newer[60], insert_timing_marker as *const ());
        assert_eq!(newer[61], execute_indirect as *const ());
        assert_eq!(newer[62], copy_memory as *const ());
        assert_eq!(newer[142], state::quad_mask as *const ());
        assert_eq!(newer[146], barrier_groups as *const ());
        assert_eq!(newer[148], allocate_upload as *const ());
    }

    #[test]
    fn replay_open_pix_restores_scopes_across_cut_and_end_at_write() {
        let (part0, log0) = mock_host_list();
        let mut list = test_list(part0);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();

        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Frame"), true);
        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Shadows"), true);
        apply_pix_marker_if(this, marker(EventKind::SetMarker, "Cascade0"), true);

        let mut scratch_word: u64 = 0;
        let scratch_addr = (&raw mut scratch_word) as u64;
        host_made(&list)
            .unwrap()
            .defer_write(scratch_addr as *mut u8, Written::Value(1), 4);

        let (part1, log1) = mock_host_list();
        let zero_wait = ValueWait {
            address: 0,
            comparison: 0,
            reference: 0,
            mask: None,
        };
        cut_with(this, zero_wait, true, |_| Some(part1));

        log0.assert_no_failures();
        assert_eq!(
            *log0.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
                MockListPixOp::SetMarker("Cascade0".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
        assert_eq!(host_made(&list).unwrap().pix_depth(), 2);
        log1.assert_no_failures();
        assert_eq!(
            *log1.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
            ]
        );

        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Lighting"), true);
        let (part2, log2) = mock_host_list();
        end_at_write_with(this, scratch_addr, Written::Value(2), 4, true, |_| {
            Some(part2)
        });

        log1.assert_no_failures();
        assert_eq!(
            *log1.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::BeginEvent("Lighting".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
        assert_eq!(host_made(&list).unwrap().pix_depth(), 2);
        log2.assert_no_failures();
        assert_eq!(
            *log2.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Lighting".to_owned()),
            ]
        );

        assert_eq!(close(this), S_OK);
        assert_eq!(host_made(&list).unwrap().pix_depth(), 0);
        log2.assert_no_failures();
        assert_eq!(
            *log2.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Lighting".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
    }

    #[test]
    fn list_event_cap_keeps_open_events_and_host_pix_depth_in_sync() {
        let (host, log) = mock_host_list();
        let mut list = test_list(host);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();

        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        assert!(log.ops.lock().unwrap().is_empty());

        for i in 0..(MAX_LIST_EVENT_DEPTH + 8) {
            apply_pix_marker_if(this, marker(EventKind::BeginEvent, &format!("s-{i}")), true);
        }

        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 8);
        }
        assert_eq!(
            host_made(&list).unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );
        assert_eq!(log.ops.lock().unwrap().len(), MAX_LIST_EVENT_DEPTH);

        for _ in 0..8 {
            apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        }
        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 0);
        }
        assert_eq!(
            host_made(&list).unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );
        assert_eq!(log.ops.lock().unwrap().len(), MAX_LIST_EVENT_DEPTH);

        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        assert_eq!(
            list.open_events.lock().unwrap().names.len(),
            MAX_LIST_EVENT_DEPTH - 1
        );
        assert_eq!(
            host_made(&list).unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH - 1
        );
        assert_eq!(
            log.ops.lock().unwrap().last(),
            Some(&MockListPixOp::EndEvent)
        );

        for i in 0..3 {
            apply_pix_marker_if(
                this,
                marker(EventKind::BeginEvent, &format!("reopen-{i}")),
                true,
            );
        }
        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 2);
        }
        assert_eq!(
            host_made(&list).unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );

        for _ in 0..2 {
            apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        }
        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 0);
        }
        assert_eq!(
            host_made(&list).unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );

        assert_eq!(close(this), S_OK);
        assert_eq!(host_made(&list).unwrap().pix_depth(), 0);
        log.assert_no_failures();
        let recorded = log.ops.lock().unwrap();
        let begins = recorded
            .iter()
            .filter(|op| matches!(op, MockListPixOp::BeginEvent(_)))
            .count();
        let ends = recorded
            .iter()
            .filter(|op| matches!(op, MockListPixOp::EndEvent))
            .count();
        assert_eq!(begins, MAX_LIST_EVENT_DEPTH + 1);
        assert_eq!(begins, ends);
    }
}

#[cfg(test)]
mod legacy_barrier_tests {
    use super::{Barrier, LegacyBarrierHost, This, resolve_legacy_barrier};
    use std::sync::Arc;

    #[test]
    fn uav_barrier_on_depth_twin_retains_twin_and_rewrites_pointer() {
        let twin = Arc::new(10u32);
        let title_depth = 0x1000usize as This;
        let host_twin_ptr = 0x2000usize as This;
        let b = Barrier { kind: 2, flags: 0, first: title_depth, second: 0, last: 0 };

        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out = resolve_legacy_barrier(
            &b,
            |r, prefer_twin| {
                assert_eq!(r, title_depth);
                assert!(prefer_twin);
                Some(LegacyBarrierHost::Twin(host_twin_ptr, Arc::clone(&twin)))
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("resolved UAV barrier");

        assert_eq!(out.first, host_twin_ptr);
        assert_eq!(held_twins.len(), 1);
        assert!(held_owned.is_empty());

        let weak = Arc::downgrade(&twin);
        drop(twin);
        assert!(weak.upgrade().is_some(), "twin must remain alive while list holds it");
        held_twins.clear();
        assert!(weak.upgrade().is_none(), "twin must drop once list clears");
    }

    #[test]
    fn uav_and_aliasing_barriers_on_owned_textures_retain_owners() {
        let owned_a = Arc::new(1u32);
        let owned_b = Arc::new(2u32);
        let title_a = 0x1000usize as This;
        let title_b = 0x2000usize as This;
        let host_a = 0xA000usize as This;
        let host_b = 0xB000usize as This;

        let alias = Barrier {
            kind: 1,
            flags: 0,
            first: title_a,
            second: title_b as u64,
            last: 0,
        };
        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out_alias = resolve_legacy_barrier(
            &alias,
            |r, prefer_twin| {
                assert!(!prefer_twin);
                if r == title_a {
                    Some(LegacyBarrierHost::Owned(host_a, Arc::clone(&owned_a)))
                } else {
                    Some(LegacyBarrierHost::Owned(host_b, Arc::clone(&owned_b)))
                }
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("resolved aliasing barrier");

        assert_eq!(out_alias.first, host_a);
        assert_eq!(out_alias.second, host_b as u64);
        assert!(held_twins.is_empty());
        assert_eq!(held_owned.len(), 2);

        let uav = Barrier { kind: 2, flags: 0, first: title_a, second: 0, last: 0 };
        let out_uav = resolve_legacy_barrier(
            &uav,
            |r, prefer_twin| {
                assert_eq!(r, title_a);
                assert!(prefer_twin);
                Some(LegacyBarrierHost::Owned(host_a, Arc::clone(&owned_a)))
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("resolved owned UAV barrier");

        assert_eq!(out_uav.first, host_a);
        assert_eq!(Arc::strong_count(&owned_a), 3);
        assert_eq!(Arc::strong_count(&owned_b), 2);
    }

    #[test]
    fn aliasing_barrier_rejecting_second_resource_retains_nothing() {
        let owned_a = Arc::new(1u32);
        let title_a = 0x1000usize as This;
        let title_b = 0x2000usize as This;
        let host_a = 0xA000usize as This;
        let alias = Barrier {
            kind: 1,
            flags: 0,
            first: title_a,
            second: title_b as u64,
            last: 0,
        };

        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out = resolve_legacy_barrier(
            &alias,
            |r, _| {
                if r == title_a {
                    Some(LegacyBarrierHost::Owned(host_a, Arc::clone(&owned_a)))
                } else {
                    None
                }
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        );

        assert!(out.is_none());
        assert!(held_twins.is_empty());
        assert!(held_owned.is_empty());
        assert_eq!(Arc::strong_count(&owned_a), 1);
    }

    #[test]
    fn null_and_title_managed_barriers_retain_nothing() {
        let null_uav = Barrier { kind: 2, flags: 0, first: std::ptr::null(), second: 0, last: 0 };
        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out_null = resolve_legacy_barrier(
            &null_uav,
            |_, _| -> Option<LegacyBarrierHost<Arc<u32>, Arc<u32>>> {
                panic!("null barrier should not resolve")
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("null UAV barrier");
        assert!(out_null.first.is_null());

        let title_uav = Barrier { kind: 2, flags: 0, first: 0x3000usize as This, second: 0, last: 0 };
        let out_title = resolve_legacy_barrier(
            &title_uav,
            |_, _| Some(LegacyBarrierHost::<Arc<u32>, Arc<u32>>::Null),
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("title-managed UAV barrier");
        assert!(out_title.first.is_null());
        assert!(held_twins.is_empty());
        assert!(held_owned.is_empty());
    }
}
