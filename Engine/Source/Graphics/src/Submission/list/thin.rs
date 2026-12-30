use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use crate::ownmem::PACKED;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

const CHUNK: usize = 384;

fn chunk() -> usize {
    CHUNK
}

const MOST_THREADS: usize = 32;

fn sched() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_THIN_SCHED");
        if on {
            tracing::info!("deferred lists: LEILA_THIN_SCHED=1 (demand priority, early and largest-first dispatch, 1-chunk quantum)");
        }
        on
    })
}

fn largest_first() -> bool {
    sched() && !crate::feed::asked()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SchedPriority {
    Normal,
    Demand,
    AboveNormal,
    Highest,
}

impl SchedPriority {
    fn parse(asked: Option<&str>) -> Self {
        match asked.map(str::trim) {
            Some("0" | "normal" | "off" | "NORMAL" | "OFF") => Self::Normal,
            Some("2" | "highest" | "HIGHEST" | "Highest") => Self::Highest,
            Some(
                "1" | "on" | "true" | "above" | "above_normal" | "always" | "ON" | "TRUE" | "ABOVE" | "ABOVE_NORMAL"
                | "ALWAYS",
            ) => Self::AboveNormal,
            _ => Self::Demand,
        }
    }

    fn peak_priority(self) -> i32 {
        match self {
            Self::Normal => 0,
            Self::Demand | Self::AboveNormal => 1,
            Self::Highest => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Demand => "demand_above_normal",
            Self::AboveNormal => "above normal",
            Self::Highest => "highest",
        }
    }
}

fn sched_priority() -> SchedPriority {
    static MODE: OnceLock<SchedPriority> = OnceLock::new();
    *MODE.get_or_init(|| SchedPriority::parse(std::env::var("LEILA_THIN_PRIORITY").ok().as_deref()))
}

const WORKER_QUANTUM: usize = 1;
static SUBMITTING: AtomicUsize = AtomicUsize::new(0);

struct Submission;

impl Submission {
    fn begin() -> Self {
        SUBMITTING.fetch_add(1, AcqRel);
        Self
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        SUBMITTING.fetch_sub(1, Release);
    }
}

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LEILA_DEFER_LISTS").ok().map(|v| v.trim().to_ascii_lowercase());
        let auto = asked.as_deref() == Some("auto");
        if !(auto || matches!(asked.as_deref(), Some("1" | "on" | "true" | "yes"))) {
            return false;
        }
        if crate::host::host().is_none() {
            tracing::warn!(asked = asked.as_deref(), "LEILA_DEFER_LISTS asked for before the host device was made: off for this run");
            return false;
        }
        let _ = AUTO.set(auto);
        start();
        true
    })
}

mod adapt;

static AUTO: OnceLock<bool> = OnceLock::new();
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

pub(crate) fn frame(now: std::time::Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!("deferred lists (auto): trying threads of ours and the title's own in turn");
        adapt::Adapt::new(now)
    });
    let verdict = adapt.frame(now, crate::draw::drawn());
    DEFERRING.store(adapt.defer(), Relaxed);
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer { "threads of ours" } else { "the title's threads" },
            adapt::HOLD.as_secs(),
        );
    }
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
unsafe fn com_add_ref(ptr: This) {
    if ptr.is_null() {
        return;
    }
    let vtable = unsafe { (*ptr).table() };
    let add_ref: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(1)) };
    add_ref(ptr);
}

#[inline]
unsafe fn com_release(ptr: This) {
    if ptr.is_null() {
        return;
    }
    let vtable = unsafe { (*ptr).table() };
    let release: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(2)) };
    release(ptr);
}

fn release_refs(refs: Vec<usize>) {
    for ptr in refs {
        unsafe { com_release(ptr as This) };
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Native {
    #[default]
    Words,
    Waiting(usize),
    Straight(usize),
}

#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    short: bool,
    saved: usize,
    tells: bool,
    told: u64,
    native: Native,
    calls: u64,
    checks: bool,
    bare: bool,
    refs: Vec<usize>,
    last_ref: usize,
    deferred_rr: bool,
    closed: bool,
    submitted: bool,
    unrecorded: Vec<Vec<u8>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    #[inline]
    fn retain(&mut self, ptr: This) {
        if self.closed || self.recording.is_none() || ptr.is_null() {
            return;
        }
        let addr = ptr as usize;
        if addr == self.last_ref {
            return;
        }
        unsafe { com_add_ref(ptr) };
        self.refs.push(addr);
        self.last_ref = addr;
    }

    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        if std::mem::take(&mut self.deferred_rr) && self.words.first().is_some_and(|w| w & 0xffff == RR_EVALUATE) {
            unsafe { drop(Box::from_raw(self.words[1] as *mut RrEvaluate)) };
        }
        self.native = Native::Words;
        self.words.clear();
        self.saved = 0;
        self.last_ref = 0;
        let refs = std::mem::take(&mut self.refs);
        if !refs.is_empty() {
            release_refs(refs);
        }
    }

    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        let way = crate::nativerecord::way();
        self.checks = way == crate::nativerecord::Way::Check;
        let mut recording = Recording::new(kind);
        recording.checked = self.checks;
        self.recording = Some(Arc::new(recording));
        self.unrecorded.clear();
        self.closed = false;
        self.submitted = false;
        self.short = crate::ownmem::words_on();
        self.tells = crate::nativedraws::on();
        self.told = 0;
        if way == crate::nativerecord::Way::Straight {
            if !SUBMITS.get() && of_the_pool() {
                self.calls = 0;
                self.native = Native::Waiting(pipeline as usize);
                return;
            }
            crate::nativerecord::others();
        }
        self.write_from(pipeline);
    }

    fn write_from(&mut self, pipeline: This) {
        self.word_room();
        self.retain(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    fn word_room(&mut self) {
        if std::mem::take(&mut self.bare) {
            self.words = if self.short { last_word_buf() } else { take_word_buf() };
        }
    }

    #[inline]
    fn straight(&mut self) -> Option<This> {
        if self.native == Native::Words {
            return None;
        }
        self.straight_now()
    }

    fn straight_now(&mut self) -> Option<This> {
        if REWRITING.get() {
            self.to_words();
            return None;
        }
        self.calls += 1;
        match self.native {
            Native::Words => None,
            Native::Straight(list) => Some(list as This),
            Native::Waiting(pipeline) => self.begin_straight(pipeline as This),
        }
    }

    #[cold]
    fn begin_straight(&mut self, pipeline: This) -> Option<This> {
        if SUBMITS.get() || !of_the_pool() {
            self.to_words();
            return None;
        }
        let recording = self.recording.as_ref()?;
        own_lane();
        let back = back_list(recording.kind);
        held(&recording.inner).back = back as usize;
        recording.back_ptr.store(back as usize, Release);
        self.native = Native::Straight(back as usize);
        let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
        super::reset(back, allocator, pipeline);
        Some(back)
    }

    #[cold]
    fn to_words(&mut self) {
        match std::mem::take(&mut self.native) {
            Native::Words => return,
            Native::Waiting(pipeline) => self.write_from(pipeline as This),
            Native::Straight(list) => {
                self.word_room();
                let state = unsafe { &(*(list as *const List)).state };
                let bound = state.lock().unwrap_or_else(|e| e.into_inner()).bound_objects();
                bound.into_iter().for_each(|o| self.retain(o));
            }
        }
        crate::nativerecord::left();
    }

    fn close_straight(&mut self, list: This) {
        super::close(list);
        (self.native, self.closed) = (Native::Words, true);
        crate::nativerecord::closed(self.calls);
        if let Some(recording) = &self.recording {
            held(&recording.inner).closed = true;
            recording.done.store(true, Release);
        }
    }

    fn tell(&mut self, op: u64, words: &[u64], blobs: &[&[u8]], table: u64) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let sum = crate::nativerecord::digest(op, words, blobs);
        self.words.extend_from_slice(&[TELL | 2 << 16, sum, table]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() + self.saved >= chunk() {
            self.hand_over();
        }
    }

    #[inline]
    fn put_plain(&mut self, op: u64, args: &[u64], wide: u32) {
        if !self.short {
            return self.put(op, args);
        }
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        crate::ownmem::pack(&mut self.words, op, args, wide);
        self.wrote_short(at, args.len() + 1);
    }

    #[inline]
    fn put_short(&mut self, op: u64, half: u32, args: &[u64], blob: &[u8], full: usize) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        let blob_words = blob.len().div_ceil(8);
        self.words.push(op | PACKED | ((args.len() + blob_words) as u64) << 16 | u64::from(half) << 32);
        self.words.extend_from_slice(args);
        let from = self.words.len();
        self.words.resize(from + blob_words, 0);
        unsafe { std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len()) };
        self.wrote_short(at, full);
    }

    #[inline]
    fn wrote_short(&mut self, at: usize, full: usize) {
        self.saved += full.saturating_sub(self.words.len() - at);
        if self.words.len() + self.saved >= chunk() {
            self.hand_over();
        }
    }

    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() + self.saved >= chunk() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() || self.deferred_rr {
            return;
        }
        self.bare = self.short && self.closed;
        let fresh = match (self.short, self.closed) {
            (false, _) => take_word_buf(),
            (true, false) => last_word_buf(),
            (true, true) => Vec::new(),
        };
        let words = std::mem::replace(&mut self.words, fresh);
        crate::ownmem::handed(&words, std::mem::take(&mut self.saved));
        let word_count = words.len() as u64;
        let refs = std::mem::take(&mut self.refs);
        recording.handed.fetch_add(1, Release);
        if sched() {
            recording.handed_words.fetch_add(word_count, Release);
        }
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            if !refs.is_empty() {
                inner.refs.extend(refs);
            }
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if !schedule {
            return;
        }
        if !deferring() && !REWRITING.get() {
            recording.clone().run_guarded();
            return;
        }
        {
            let mut ready = held(&READY);
            if sched() && recording.required.load(Acquire) {
                ready.push_front(recording.clone());
            } else {
                ready.push_back(recording.clone());
            }
        }
        WORK.notify_one();
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        if let Some(list) = self.straight() {
            return self.close_straight(list);
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }

    fn release_rr(&mut self) {
        if std::mem::take(&mut self.deferred_rr) {
            self.hand_over();
        }
    }
}

static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

const POOL_BYTES: usize = 8 << 20;

struct Pool {
    streams: Vec<Vec<u64>>,
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    fn keep(&mut self, mut s: Vec<u64>) {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024 && s.capacity() <= 16 * CHUNK && self.bytes + bytes <= POOL_BYTES {
            s.clear();
            self.bytes += bytes;
            self.streams.push(s);
        }
    }
}

const TLS_WORDS_MAX: usize = 8;
const TLS_WORDS_BATCH: usize = 4;

thread_local! {
    static TLS_WORDS: std::cell::RefCell<Vec<Vec<u64>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_word_buf() -> Vec<u64> {
    if let Ok(Some(buf)) = TLS_WORDS.try_with(|c| c.borrow_mut().pop()) {
        return buf;
    }
    let mut pulled = [const { None }; TLS_WORDS_BATCH];
    let mut n = 0;
    {
        let mut pool = held(&WORDS);
        while n < TLS_WORDS_BATCH {
            if let Some(s) = pool.take() {
                pulled[n] = Some(s);
                n += 1;
            } else {
                break;
            }
        }
    }
    if n == 0 {
        crate::ownmem::fresh();
        return Vec::with_capacity(chunk() + 256);
    }
    let first = pulled[0].take().unwrap();
    if n > 1 {
        let _ = TLS_WORDS.try_with(|c| {
            let mut local = c.borrow_mut();
            for slot in &mut pulled[1..n] {
                if let Some(s) = slot.take() {
                    local.push(s);
                }
            }
        });
    }
    first
}

fn last_word_buf() -> Vec<u64> {
    let last = held(&WORDS).take();
    last.unwrap_or_else(take_word_buf)
}

fn give_back(streams: Vec<Vec<u64>>) {
    if streams.is_empty() {
        return;
    }
    let mut spill = Vec::new();
    let kept_local = TLS_WORDS.try_with(|c| {
        let mut local = c.borrow_mut();
        for mut s in streams {
            if s.capacity() <= 16 * CHUNK && local.len() < TLS_WORDS_MAX {
                s.clear();
                local.push(s);
            } else {
                spill.push(s);
            }
        }
    });
    if kept_local.is_err() || !spill.is_empty() {
        let mut words = held(&WORDS);
        for s in spill {
            words.keep(s);
        }
    }
}

static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();

fn take_required(ready: &mut VecDeque<Arc<Recording>>, by_size: bool) -> Option<Arc<Recording>> {
    if !by_size {
        let index = ready.iter().position(|r| r.required.load(Acquire))?;
        return ready.remove(index);
    }
    let mut best: Option<(usize, u64)> = None;
    for (i, r) in ready.iter().enumerate() {
        if !r.required.load(Acquire) {
            continue;
        }
        let work = r.remaining_work();
        if best.is_none_or(|(_, best_work)| work > best_work) {
            best = Some((i, work));
        }
    }
    let (index, _) = best?;
    ready.remove(index)
}

fn take_ready(ready: &mut VecDeque<Arc<Recording>>, submitting: bool, by_size: bool) -> Option<Arc<Recording>> {
    if submitting && let Some(required) = take_required(ready, by_size) {
        return Some(required);
    }
    ready.pop_front()
}

fn handoff(
    ready: &mut VecDeque<Arc<Recording>>,
    current: &Arc<Recording>,
    by_size: bool,
) -> Option<Arc<Recording>> {
    if current.required.load(Acquire) || current.waiters.load(Acquire) != 0 {
        return None;
    }
    let next = take_required(ready, by_size)?;
    ready.push_back(current.clone());
    Some(next)
}

#[inline]
fn pack_owner(slot: usize, epoch: u64) -> u64 {
    ((slot as u64) + 1) | (epoch << 8)
}

#[inline]
fn unpack_owner(packed: u64) -> Option<(usize, u64)> {
    let tag = (packed & 0xff) as usize;
    if tag == 0 || tag > MOST_THREADS {
        return None;
    }
    Some((tag - 1, packed >> 8))
}

#[cfg(windows)]
fn duplicate_current_thread_handle() -> usize {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, THREAD_SET_INFORMATION};
    let mut handle: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        let proc = GetCurrentProcess();
        DuplicateHandle(
            proc,
            GetCurrentThread(),
            proc,
            &raw mut handle,
            THREAD_SET_INFORMATION,
            0,
            0,
        )
    };
    if ok != 0 { handle as usize } else { 0 }
}

#[cfg(not(windows))]
fn duplicate_current_thread_handle() -> usize {
    0
}

fn set_thread_priority_os(handle: usize, is_self: bool, level: i32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        let target: HANDLE = if handle != 0 {
            handle as HANDLE
        } else if is_self {
            unsafe { GetCurrentThread() }
        } else {
            return false;
        };
        unsafe { SetThreadPriority(target, level) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = (handle, is_self, level);
        false
    }
}

struct WorkerCtrl {
    handle: usize,
    boosted: bool,
    over: bool,
}

#[repr(align(64))]
struct WorkerSlot {
    epoch: AtomicU64,
    boosted: AtomicBool,
    over_since: AtomicU64,
    rest: std::sync::atomic::AtomicI32,
    ctrl: Mutex<WorkerCtrl>,
}

impl WorkerSlot {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            boosted: AtomicBool::new(false),
            over_since: AtomicU64::new(0),
            rest: std::sync::atomic::AtomicI32::new(0),
            ctrl: Mutex::new(WorkerCtrl { handle: 0, boosted: false, over: false }),
        }
    }

    fn register_current_thread(&self) {
        let handle = duplicate_current_thread_handle();
        held(&self.ctrl).handle = handle;
    }

    #[inline]
    fn is_boosted(&self) -> bool {
        self.boosted.load(SeqCst)
    }

    fn begin_recording(&self) -> u64 {
        self.epoch.fetch_add(1, SeqCst) + 1
    }

    fn end_recording(&self) {
        self.epoch.fetch_add(1, SeqCst);
    }

    fn boost_if_epoch(&self, ep: u64, is_self: bool) -> bool {
        if ep & 1 == 0 || self.epoch.load(Acquire) != ep || self.boosted.load(Acquire) {
            return false;
        }
        let mut ctrl = held(&self.ctrl);
        if ctrl.boosted || self.epoch.load(SeqCst) != ep {
            return false;
        }
        self.boosted.store(true, SeqCst);
        if self.epoch.load(SeqCst) != ep {
            self.boosted.store(false, Release);
            return false;
        }
        let over = crate::flip::take_over();
        let level = if over { 15 } else { crate::flip::wanted_translator() };
        if set_thread_priority_os(ctrl.handle, is_self, level) {
            ctrl.boosted = true;
            if over {
                ctrl.over = true;
                self.over_since.store(crate::host::now_us().max(1), Release);
            }
            true
        } else {
            if over {
                crate::flip::leave_over(None, false);
            }
            self.boosted.store(false, Release);
            false
        }
    }

    #[inline]
    fn step_down(&self) {
        let since = self.over_since.load(Acquire);
        if since == 0 {
            return;
        }
        let stayed = crate::host::now_us().saturating_sub(since);
        if stayed < crate::flip::OVER_US || !set_thread_priority_os(0, true, crate::flip::after_over()) {
            return;
        }
        self.over_since.store(0, Release);
        let over = std::mem::take(&mut held(&self.ctrl).over);
        if over {
            crate::flip::leave_over(Some(stayed), true);
        }
    }

    #[inline]
    fn rest(&self) {
        let rest = crate::flip::resting_translator();
        if rest == self.rest.load(Relaxed) || self.is_boosted() {
            return;
        }
        if set_thread_priority_os(0, true, rest) {
            self.rest.store(rest, Relaxed);
            crate::flip::rests_at(rest);
        }
    }

    fn ensure_normal(&self) -> bool {
        if !self.is_boosted() {
            return false;
        }
        let mut ctrl = held(&self.ctrl);
        if !ctrl.boosted {
            self.boosted.store(false, Release);
            return false;
        }
        let rest = crate::flip::resting_translator();
        let restored = set_thread_priority_os(ctrl.handle, true, rest)
            || (ctrl.handle != 0 && set_thread_priority_os(0, true, rest));
        if !restored {
            drop(ctrl);
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("deferred lists: could not restore normal worker priority"));
            return false;
        }
        self.rest.store(rest, Relaxed);
        crate::flip::rests_at(rest);
        if std::mem::take(&mut ctrl.over) {
            let since = self.over_since.swap(0, AcqRel);
            crate::flip::leave_over(Some(crate::host::now_us().saturating_sub(since)), false);
        }
        ctrl.boosted = false;
        self.boosted.store(false, Release);
        true
    }
}

static WORKER_SLOTS: [WorkerSlot; MOST_THREADS] = [const { WorkerSlot::new() }; MOST_THREADS];

struct OwnerGuard<'a> {
    owner: &'a AtomicU64,
    worker: &'a WorkerSlot,
    token: u64,
}

impl Drop for OwnerGuard<'_> {
    fn drop(&mut self) {
        let _ = self.owner.compare_exchange(self.token, 0, Release, Relaxed);
        self.worker.end_recording();
    }
}

fn boost_owner(rec: &Recording) {
    if !sched() || sched_priority() != SchedPriority::Demand {
        return;
    }
    let packed = rec.owner.load(Acquire);
    if let Some((slot, ep)) = unpack_owner(packed) {
        WORKER_SLOTS[slot].boost_if_epoch(ep, false);
    }
}

fn promote_pending(pending: &mut [Arc<Recording>], by_size: bool) -> (Option<Arc<Recording>>, usize) {
    if by_size && pending.len() > 1 {
        pending.sort_by_cached_key(|r| std::cmp::Reverse(r.remaining_work()));
    }
    let mut promoted: Vec<Arc<Recording>> = Vec::new();
    let mut ready = held(&READY);
    if ready.is_empty() {
        return (None, 0);
    }
    for rec in pending.iter() {
        if !rec.done()
            && let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec))
            && let Some(r) = ready.remove(pos)
        {
            promoted.push(r);
        }
    }
    let mut ordered = promoted.into_iter();
    let first = ordered.next();
    let remaining = ordered.len();
    for r in ordered.rev() {
        ready.push_front(r);
    }
    (first, remaining)
}

static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    done: AtomicBool,
    required: AtomicBool,
    waiters: std::sync::atomic::AtomicU32,
    back_ptr: std::sync::atomic::AtomicUsize,
    moved: Condvar,
    abandoned: AtomicBool,
    handed: AtomicU64,
    translated: AtomicU64,
    handed_words: AtomicU64,
    translated_words: AtomicU64,
    owner: AtomicU64,
    checked: bool,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    kept: Vec<Vec<u64>>,
    refs: Vec<usize>,
    scheduled: bool,
    back: usize,
    closed: bool,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            required: AtomicBool::new(false),
            waiters: std::sync::atomic::AtomicU32::new(0),
            back_ptr: std::sync::atomic::AtomicUsize::new(0),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            handed_words: AtomicU64::new(0),
            translated_words: AtomicU64::new(0),
            owner: AtomicU64::new(0),
            checked: false,
        }
    }

    #[inline]
    fn remaining_work(&self) -> u64 {
        let words = self.handed_words.load(Relaxed).saturating_sub(self.translated_words.load(Relaxed));
        if words != 0 {
            words
        } else {
            self.handed.load(Relaxed).saturating_sub(self.translated.load(Relaxed))
        }
    }

    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    fn back(&self) -> This {
        let p = self.back_ptr.load(Acquire);
        if p != 0 {
            return p as This;
        }
        held(&self.inner).back as This
    }

    fn claim(self: &Arc<Self>) -> bool {
        let mut ready = held(&READY);
        match ready.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.remove(i);
                true
            }
            None => false,
        }
    }

    fn wait(self: &Arc<Self>, whole: bool) {
        let target = self.handed.load(Acquire);
        loop {
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            if self.claim() {
                self.run_guarded();
                continue;
            }
            boost_owner(self);
            let inner = held(&self.inner);
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            self.waiters.fetch_add(1, AcqRel);
            let res = self.moved.wait_timeout(inner, std::time::Duration::from_millis(2));
            self.waiters.fetch_sub(1, Release);
            drop(res);
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        let _ = self.run_slice(None);
    }

    fn run_slice(self: &Arc<Self>, slot: Option<usize>) -> Option<Arc<Self>> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run_inner(slot.is_some(), slot)))
            .unwrap_or_else(|_| crate::host::fail(format_args!("a thread that translates lists panicked")))
    }

    #[cfg(test)]
    fn run(self: &Arc<Self>) {
        let _ = self.run_inner(false, None);
    }

    fn run_inner(self: &Arc<Self>, worker: bool, slot: Option<usize>) -> Option<Arc<Self>> {
        let sched_on = sched();
        let demand_prio = sched_on && slot.is_some() && sched_priority() == SchedPriority::Demand;
        let active_epoch = if demand_prio { slot.map(|s| (s, WORKER_SLOTS[s].begin_recording())) } else { None };
        let _owner_guard = active_epoch.map(|(s, ep)| {
            let token = pack_owner(s, ep);
            self.owner.store(token, Release);
            OwnerGuard { owner: &self.owner, worker: &WORKER_SLOTS[s], token }
        });
        if demand_prio
            && let Some((s, ep)) = active_epoch
            && self.required.load(Acquire)
            && SUBMITTING.load(Acquire) != 0
        {
            WORKER_SLOTS[s].boost_if_epoch(ep, true);
        }
        let by_size = largest_first();
        let mut completed = 0usize;
        let mut prev: Option<(Option<Vec<u64>>, u64, bool)> = None;
        let mut back: This = std::ptr::null();
        loop {
            let (chunk, wake_done) = {
                let mut inner = held(&self.inner);
                if let Some((done_chunk, done_words, closed)) = prev.take() {
                    inner.kept.extend(done_chunk);
                    self.translated.fetch_add(1, Release);
                    if sched_on {
                        self.translated_words.fetch_add(done_words, Release);
                    }
                    let wake = self.waiters.load(Acquire) != 0;
                    if closed {
                        inner.closed = true;
                        let kept = std::mem::take(&mut inner.kept);
                        let next_chunk = inner.chunks.pop_front();
                        let refs = if next_chunk.is_none() {
                            inner.scheduled = false;
                            std::mem::take(&mut inner.refs)
                        } else {
                            Vec::new()
                        };
                        self.done.store(true, Release);
                        drop(inner);
                        give_back(kept);
                        if !refs.is_empty() {
                            release_refs(refs);
                        }
                        if wake {
                            self.moved.notify_all();
                        }
                        let Some(next_chunk) = next_chunk else {
                            return None;
                        };
                        (next_chunk, false)
                    } else {
                        completed += 1;
                        if sched_on
                            && worker
                            && SUBMITTING.load(Acquire) != 0
                            && completed.is_multiple_of(WORKER_QUANTUM)
                            && !self.required.load(Acquire)
                            && !inner.chunks.is_empty()
                            && !wake
                            && let Ok(mut ready) = READY.try_lock()
                            && let Some(next) = handoff(&mut ready, self, by_size)
                        {
                            return Some(next);
                        }
                        let next_chunk = inner.chunks.pop_front();
                        if next_chunk.is_none() {
                            inner.scheduled = false;
                            drop(inner);
                            if wake {
                                self.moved.notify_all();
                            }
                            return None;
                        }
                        (next_chunk.unwrap(), wake)
                    }
                } else {
                    let Some(chunk) = inner.chunks.pop_front() else {
                        inner.scheduled = false;
                        let wake = self.waiters.load(Acquire) != 0;
                        drop(inner);
                        if wake {
                            self.moved.notify_all();
                        }
                        return None;
                    };
                    if inner.back == 0 {
                        let b = back_list(self.kind) as usize;
                        inner.back = b;
                        self.back_ptr.store(b, Release);
                    }
                    back = inner.back as This;
                    (chunk, false)
                }
            };
            if wake_done {
                self.moved.notify_all();
            }
            if demand_prio
                && let Some((s, ep)) = active_epoch
                && !WORKER_SLOTS[s].is_boosted()
                && self.required.load(Acquire)
                && SUBMITTING.load(Acquire) != 0
            {
                WORKER_SLOTS[s].boost_if_epoch(ep, true);
            }
            if let Some((s, _)) = active_epoch {
                WORKER_SLOTS[s].step_down();
            }
            let run = if self.checked { translate_checked } else { translate };
            let (_calls, closed) = crate::clear::timed(worker, || run(back, &chunk, &self.abandoned));
            let words = chunk.len() as u64;
            let chunk = if crate::ownmem::words_on() {
                held(&WORDS).keep(chunk);
                crate::ownmem::early();
                None
            } else {
                Some(chunk)
            };
            prev = Some((chunk, words, closed));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                super::close(inner.back as This);
            }
            const BACKS_MOST: usize = 256;
            let keep = {
                let mut backs = held(&BACKS);
                (backs.len() < BACKS_MOST).then(|| backs.push(inner.back)).is_some()
            };
            if !keep {
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
        let refs = std::mem::take(&mut inner.refs);
        if !refs.is_empty() {
            release_refs(refs);
        }
    }
}

fn back_list(kind: u32) -> This {
    let compute = crate::queues::compute_lists(kind);
    let kept = {
        let mut backs = held(&BACKS);
        let at = backs.iter().rposition(|&back| {
            let host = unsafe { &(*(back as *const List)).host };
            host.get().and_then(|host| host.as_ref()).is_some_and(|host| host.compute == compute)
        });
        at.map(|at| backs.swap_remove(at))
    };
    if let Some(back) = kept {
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind)).cast_const().cast()
}

thread_local! {
    static SUBMITS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn threads() -> usize {
    if let Ok(raw) = std::env::var("LEILA_THIN_THREADS")
        && let Ok(n) = raw.trim().parse::<usize>()
        && n >= 1
    {
        return n.min(MOST_THREADS);
    }
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    (cpus / 2).clamp(2, 8)
}

fn priority() -> Option<(i32, &'static str)> {
    match std::env::var("LEILA_THIN_PRIORITY").ok().as_deref().map(str::trim) {
        Some("0" | "off" | "normal" | "OFF" | "NORMAL") => None,
        Some("2" | "highest" | "HIGHEST") => Some((2, "highest")),
        _ => Some((1, "above normal")),
    }
}

pub(super) fn priority_level() -> i32 {
    priority().map_or(0, |(level, _)| level)
}

fn disable_thread_power_throttling() {
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
            THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
        };
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of_val(&state) as u32,
        );
    }
}

fn start() {
    let n = threads();
    let sched_on = sched();
    let sched_mode = sched_on.then(sched_priority);
    let priority = priority();
    let by_size = largest_first();
    let fast_cores = matches!(
        std::env::var("LEILA_THIN_CORES").ok().as_deref().map(str::trim),
        Some("1" | "fast" | "pcores" | "FAST" | "PCORES")
    );
    for i in 0..n {
        let worker = move || {
            TRANSLATOR.set(true);
            let slot = i.min(MOST_THREADS - 1);
            SHARD.set(slot);
            if fast_cores {
                crate::host::frame_thread();
            }
            crate::clear::translator();
            let demand = match sched_mode {
                Some(SchedPriority::Demand) => {
                    disable_thread_power_throttling();
                    WORKER_SLOTS[slot].register_current_thread();
                    true
                }
                Some(SchedPriority::Normal) => false,
                Some(SchedPriority::AboveNormal) => {
                    disable_thread_power_throttling();
                    let _ = set_thread_priority_os(0, true, 1);
                    false
                }
                Some(SchedPriority::Highest) => {
                    disable_thread_power_throttling();
                    let _ = set_thread_priority_os(0, true, 2);
                    false
                }
                None => {
                    if let Some((level, _)) = priority {
                        disable_thread_power_throttling();
                        unsafe {
                            use windows::Win32::System::Threading::{
                                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY,
                            };
                            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(level));
                        }
                    }
                    false
                }
            };
            loop {
                let mut recording = {
                    let mut ready = held(&READY);
                    if demand && ready.is_empty() && WORKER_SLOTS[slot].is_boosted() {
                        drop(ready);
                        WORKER_SLOTS[slot].ensure_normal();
                        ready = held(&READY);
                    }
                    loop {
                        let found = if sched_on {
                            take_ready(&mut ready, SUBMITTING.load(Acquire) != 0, by_size)
                        } else {
                            ready.pop_front()
                        };
                        if let Some(r) = found {
                            break r;
                        }
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                };
                if sched_on {
                    loop {
                        if demand
                            && WORKER_SLOTS[slot].is_boosted()
                            && (!recording.required.load(Acquire) || SUBMITTING.load(Acquire) == 0)
                        {
                            WORKER_SLOTS[slot].ensure_normal();
                        }
                        if demand {
                            WORKER_SLOTS[slot].rest();
                        }
                        match recording.run_slice(Some(slot)) {
                            Some(next) => recording = next,
                            None => break,
                        }
                    }
                } else {
                    recording.run_guarded();
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("leila-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        }
    }
    let shown_priority = match sched_mode {
        Some(mode) => mode.label(),
        None => priority.map_or("normal", |p| p.1),
    };
    let shown_level = match sched_mode {
        Some(mode) => mode.peak_priority(),
        None => priority.map_or(0, |p| p.0),
    };
    tracing::info!(
        threads = n,
        priority = shown_priority,
        priority_level = shown_level,
        sched = sched_on,
        early_priority = sched_on,
        largest_first = by_size,
        "deferred lists: list calls are written down and translated by threads of ours (LEILA_DEFER_LISTS=1, or auto: as tried; their priority: LEILA_THIN_PRIORITY, scheduling: LEILA_THIN_SCHED)"
    );
}

fn front<'a>(this: This) -> &'a mut Front {
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    let front = front(this);
    if front.deferred_rr {
        RR_EARLY.fetch_add(1, Relaxed);
        front.release_rr();
    }
    let _ = front.straight();
    front.hand_over();
    let Some(recording) = front.recording.clone() else {
        return std::ptr::null();
    };
    recording.wait(false);
    recording.back()
}

type RrEvaluate = Box<dyn FnOnce(This) + Send>;

static RR_EARLY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn rr_early() -> u64 {
    RR_EARLY.load(Relaxed)
}

pub(crate) fn defer_rr_evaluate(this: This, resources: &[This], run: impl FnOnce(This) + Send + 'static) -> bool {
    if !is_front(this) {
        return false;
    }
    let front = front(this);
    if front.closed || front.deferred_rr || front.recording.is_none() {
        return false;
    }
    front.to_words();
    front.hand_over();
    for &resource in resources {
        front.retain(resource);
    }
    let run: RrEvaluate = Box::new(run);
    front.deferred_rr = true;
    front.put(RR_EVALUATE, &[Box::into_raw(Box::new(run)) as u64]);
    true
}

pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

pub(crate) fn submitted(lists: &[This], mut early: Option<&mut crate::queue::Early>) -> Vec<This> {
    SUBMITS.set(true);
    let sched_on = sched();
    let by_size = largest_first();
    let demand_boost = sched_on && sched_priority() == SchedPriority::Demand;
    let mut priority: Option<Submission> = None;
    let mut out = Vec::with_capacity(lists.len());
    let mut slots: Vec<Option<Arc<Recording>>> = Vec::with_capacity(lists.len());
    let mut pending: Vec<Arc<Recording>> = Vec::new();
    let mut evaluates: Vec<(usize, This)> = Vec::new();
    if sched_on && lists.len() > 1 {
        for &l in lists {
            if is_front(l)
                && let Some(r) = &front(l).recording
                && !r.done()
            {
                priority.get_or_insert_with(Submission::begin);
                r.required.store(true, Release);
            }
        }
    }
    for &l in lists {
        if !is_front(l) {
            out.push(l);
            slots.push(None);
            continue;
        }
        let front = front(l);
        if sched_on
            && let Some(r) = &front.recording
            && !r.done()
        {
            priority.get_or_insert_with(Submission::begin);
            r.required.store(true, Release);
        }
        front.close();
        front.submitted = true;
        if front.deferred_rr {
            evaluates.push((slots.len(), l));
        }
        if let Some(recording) = front.recording.clone() {
            if !recording.done() {
                pending.push(recording.clone());
            }
            out.push(std::ptr::null());
            slots.push(Some(recording));
        }
    }
    for (slot, l) in evaluates {
        for before in slots[..slot].iter().flatten() {
            before.wait(true);
        }
        front(l).release_rr();
    }
    let mut sent = 0;
    if !pending.is_empty() {
        let mut waiting = crate::feed::Waiting::begin();
        if waiting.is_some() {
            crate::feed::add(crate::feed::WAITS, 1);
            crate::feed::add(crate::feed::WAITED_LISTS, pending.len() as u64);
        }
        let run_here = |rec: Arc<Recording>, counted: bool| {
            let began = counted.then(std::time::Instant::now);
            rec.run_guarded();
            if let Some(began) = began {
                crate::feed::add(crate::feed::OWN_US, began.elapsed().as_micros() as u64);
            }
        };
        if demand_boost {
            for rec in &pending {
                boost_owner(rec);
            }
        }
        let mut first_claimed: Option<Arc<Recording>> = None;
        if sched_on {
            let (first, rest) = promote_pending(&mut pending, by_size);
            first_claimed = first;
            for _ in 0..rest {
                WORK.notify_one();
            }
        } else {
            let mut ready = held(&READY);
            if !ready.is_empty() {
                let mut promoted: Vec<Arc<Recording>> = Vec::new();
                for rec in &pending {
                    if !rec.done()
                        && let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec))
                        && let Some(r) = ready.remove(pos)
                    {
                        promoted.push(r);
                    }
                }
                if let Some((first, rest)) = promoted.split_first() {
                    first_claimed = Some(first.clone());
                    for r in rest.iter().rev() {
                        ready.push_front(r.clone());
                    }
                }
            }
        }
        if let Some(rec) = first_claimed {
            run_here(rec, waiting.is_some());
        }
        let mut copies_ahead = if crate::flip::on(crate::flip::COPIES_AHEAD) { 2 } else { 0 };
        loop {
            pending.retain(|r| !r.done());
            if pending.is_empty() {
                break;
            }
            if sent == 0
                && let Some(early) = early.as_deref_mut()
            {
                let done = |slot: &Option<Arc<Recording>>| slot.as_ref().is_none_or(|r| r.done());
                let ready = slots.iter().take_while(|&slot| done(slot)).count();
                if early.wants(ready) {
                    let named = |i: usize| slots[i].as_ref().map_or(out[i], |r| r.back());
                    let first: Vec<This> = (0..ready).map(named).collect();
                    let later: Vec<This> = (ready..slots.len()).filter(|&i| done(&slots[i])).map(named).collect();
                    let counted = waiting.take().is_some();
                    sent = early.send(&first, &later);
                    if counted {
                        waiting = crate::feed::Waiting::begin();
                    }
                    continue;
                }
            }
            let claimed = {
                let mut ready = held(&READY);
                let mut found = None;
                for rec in &pending {
                    if let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec)) {
                        found = ready.remove(pos);
                        break;
                    }
                }
                found
            };
            if let Some(rec) = claimed {
                run_here(rec, waiting.is_some());
                continue;
            }
            if demand_boost {
                for rec in &pending {
                    boost_owner(rec);
                }
            }
            if copies_ahead != 0 && crate::host::copies_ahead() {
                copies_ahead -= 1;
                continue;
            }
            let target = &pending[0];
            let inner = held(&target.inner);
            if !target.done() {
                target.waiters.fetch_add(1, AcqRel);
                let res = target.moved.wait_timeout(inner, std::time::Duration::from_millis(1));
                target.waiters.fetch_sub(1, Release);
                drop(res);
            }
        }
    }
    drop(priority);
    let mut final_out = Vec::with_capacity(out.len());
    for (i, slot) in slots.into_iter().enumerate().skip(sent) {
        match slot {
            None => final_out.push(out[i]),
            Some(recording) => {
                let back = recording.back();
                if !back.is_null() {
                    final_out.push(back);
                }
            }
        }
    }
    final_out
}

pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

const TABLES: usize = 128;

#[repr(align(64))]
struct Shard(std::sync::RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1 + RECORDERS;
const RECORDERS: usize = 8;
static LOCKS: [[Shard; SHARDS]; TABLES] = [const { [const { Shard(std::sync::RwLock::new(())) }; SHARDS] }; TABLES];

fn lanes() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1 + if crate::nativerecord::possible() { RECORDERS } else { 0 })
}

fn of_the_pool() -> bool {
    thread_local! {
        static POOL: std::cell::OnceCell<bool> = const { std::cell::OnceCell::new() };
    }
    POOL.with(|pool| {
        *pool.get_or_init(|| {
            #[cfg(windows)]
            {
                use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
                crate::nativerecord::pool_priority(unsafe { GetThreadPriority(GetCurrentThread()) })
            }
            #[cfg(not(windows))]
            false
        })
    })
}

fn own_lane() {
    if SHARD.get() == MOST_THREADS && crate::nativerecord::possible() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        SHARD.set(lanes() - 1 - RECORDERS + NEXT.fetch_add(1, Relaxed) % RECORDERS);
    }
}

thread_local! {
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    static REWRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCKED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    static HELD: std::cell::RefCell<Vec<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) struct Rewriting(std::marker::PhantomData<*const ()>);

impl Rewriting {
    fn begin() -> Self {
        REWRITING.set(true);
        Rewriting(std::marker::PhantomData)
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        REWRITING.set(false);
        LOCKED.set(0);
        HELD.with_borrow_mut(Vec::clear);
    }
}

pub(crate) fn rewriting() -> bool {
    REWRITING.get()
}

pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(table = i, locks = TABLES, "deferred lists: a table past the lock count; it shares a lock"));
    }
    let table = i as usize % TABLES;
    if !REWRITING.get() || LOCKED.get() >> table & 1 != 0 {
        return;
    }
    HELD.with_borrow_mut(|held| {
        let shards = &LOCKS[table][..lanes()];
        held.reserve(shards.len());
        if !PARALLEL_REWRITES.load(Relaxed) {
            held.extend(shards.iter().map(|s| s.0.write().unwrap_or_else(|e| e.into_inner())));
            return;
        }
        let taken = held.len();
        let until = std::time::Instant::now() + REWRITE_TABLE_WAIT;
        for s in shards {
            let guard = loop {
                match s.0.try_write() {
                    Ok(guard) => break Some(guard),
                    Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() >= until => break None,
                    Err(std::sync::TryLockError::WouldBlock) => std::thread::yield_now(),
                }
            };
            match guard {
                Some(guard) => held.push(guard),
                None => {
                    held.truncate(taken);
                    REWRITE_TABLE_MISSES.fetch_add(1, Relaxed);
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::warn!(
                            table,
                            "deferred lists: a rewrite waited for a table another holds; it goes on without the \
                             table's locks (said once)"
                        )
                    });
                    break;
                }
            }
        }
    });
    LOCKED.set(LOCKED.get() | 1 << table);
}

static PARALLEL_REWRITES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const REWRITE_TABLE_WAIT: std::time::Duration = std::time::Duration::from_millis(50);
static REWRITE_TABLE_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn parallel_rewrites(on: bool) {
    PARALLEL_REWRITES.store(on, Relaxed);
}

pub(crate) fn reading(i: u32) -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    if !on() {
        return None;
    }
    let lane = SHARD.get().min(lanes() - 1);
    Some(LOCKS[i as usize % TABLES][lane].0.read().unwrap_or_else(|e| e.into_inner()))
}

trait Word: Copy {
    const WIDE: bool = size_of::<Self>() == 8;
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    #[inline]
    fn retain(self, _front: &mut Front) {}
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);
impl Word for This {
    #[inline]
    fn word(self) -> u64 {
        self as u64
    }
    #[inline]
    fn unword(w: u64) -> Self {
        w as This
    }
    #[inline]
    fn retain(self, front: &mut Front) {
        front.retain(self);
    }
}
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[derive(Clone, Copy)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let f = front(this);
            if let Some(list) = f.straight() {
                let _ = $was(list $(, $a)*);
                return;
            }
            if f.checks {
                f.tell(Plain::$op as u64, &[$(Word::word($a)),*], &[], 0);
            }
            $(Word::retain($a, f);)*
            const WIDE: u32 = crate::ownmem::wide([$(<$t as Word>::WIDE),*]);
            f.put_plain(Plain::$op as u64, &[$(Word::word($a)),*], WIDE);
        })*
        const SHAPES: [(usize, u32); Plain::END as usize] =
            [$(([$(<$t as Word>::WIDE),*].len(), crate::ownmem::wide([$(<$t as Word>::WIDE),*]))),*];
        #[inline(always)]
        fn run_plain<const CHECK: bool>(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    if CHECK {
                        made(Plain::$op as u64, &[$(Word::word($a)),*], &[], 0);
                    }
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
    SHADING_RATE shading_rate_written = super::shading_rate, (rate: u32);
}

extern "system" fn shading_rate(this: This, rate: u32) {
    if crate::feed::clock_log_all() {
        shading_rate_written(this, rate);
    }
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
const RR_EVALUATE: u64 = after(19);
const TABLE_TOLD: u64 = after(22);
const TELL: u64 = after(23);

thread_local! {
    static TOLD: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
    static COMPARED: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
thread_local! {
    static WRONG: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn made(op: u64, words: &[u64], blobs: &[&[u8]], table: u64) {
    let (sum, was) = TOLD.replace((0, 0));
    if sum == 0 {
        return;
    }
    let (calls, moved) = COMPARED.get();
    COMPARED.set((calls + 1, moved + u64::from(was != table)));
    if sum != crate::nativerecord::digest(op, words, blobs) {
        #[cfg(test)]
        WRONG.set(WRONG.get() + 1);
        crate::nativerecord::failed(op);
    }
}

fn filled_bytes<'a>(handle: u64, layout: Option<u64>) -> &'a [u8] {
    let reach = layout.and_then(crate::tablefill::reach).unwrap_or(0);
    bytes_of(handle as *const [u64; 4], reach as usize)
}

fn written_to(handle: u64, layout: Option<u64>) -> u64 {
    match layout {
        Some(_) => 0,
        None => match crate::tablefill::unfilled(handle) {
            crate::tablefill::Described::Persistent(i) => crate::tablefill::writes(i),
            _ => 0,
        },
    }
}

fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

fn at_or<T>(w: &[u64], from: usize) -> *const T {
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(front: &mut Front, view: Option<crate::descriptor::RtvRecord>) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if let Some(view) = view {
        front.retain(view.resource);
        unsafe { words.as_mut_ptr().cast::<crate::descriptor::RtvRecord>().write_unaligned(view) };
    }
    words
}

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    leila_tracy::title_thread_name("title: records lists");
    if crate::nativerecord::possible() {
        let _ = of_the_pool();
    }
    crate::host::recording_thread();
    super::recording_priority();
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

struct Upload(Vec<u8>, u64, u64);

extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let f = front(this);
    if let Some(list) = f.straight() {
        return super::allocate_upload(list, size as u32, alignment);
    }
    crate::ownmem::block(len);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || f.recording.is_none() {
        f.unrecorded.push(block);
        return place;
    }
    let upload = Box::new(Upload(block, place as u64, size));
    f.put(UPLOAD, &[Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        let f = front(this);
        if let Some(list) = f.straight() {
            return super::barrier(list, count, barriers);
        }
        if f.checks {
            f.tell(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)], 0);
        }
        let slice = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        for b in slice {
            f.retain(b.first);
            if b.kind == 1 {
                f.retain(b.second as This);
            }
        }
        f.put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        gs.iter().all(|g| {
            group_record_size(g.kind).is_some() && (g.count == 0 || (!g.records.is_null() && g.count <= MOST_RECORDS))
        })
    };
    if let Some(list) = front(this).straight() {
        return super::barrier_groups(list, count, if carried { groups } else { std::ptr::null() });
    }
    if !carried {
        front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]);
        return;
    }
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let f = front(this);
    let mut heads: Vec<u64> = Vec::with_capacity(gs.len());
    let mut blobs: Vec<&[u8]> = Vec::with_capacity(gs.len());
    for g in gs {
        heads.push(u64::from(g.kind) | u64::from(g.count) << 32);
        let size = group_record_size(g.kind).unwrap_or(0);
        let bytes = bytes_of(g.records, size * g.count as usize);
        let res_off = match g.kind {
            1 => Some(24usize),
            2 => Some(16usize),
            _ => None,
        };
        if let Some(off) = res_off
            && size >= off + size_of::<usize>()
        {
            for rec in bytes.chunks_exact(size) {
                let raw = usize::from_ne_bytes(rec[off..off + size_of::<usize>()].try_into().unwrap());
                f.retain(raw as This);
            }
        }
        blobs.push(bytes);
    }
    let mut args = vec![u64::from(count), 1];
    args.extend_from_slice(&heads);
    if f.checks {
        f.tell(BARRIER_GROUPS, &heads, &blobs, 0);
    }
    f.put_with(BARRIER_GROUPS, &args, &blobs);
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::viewports(list, count, items);
    }
    if f.checks {
        f.tell(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)], 0);
    }
    f.put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::scissors(list, count, items);
    }
    if f.checks {
        f.tell(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)], 0);
    }
    f.put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::blend_factor(list, factor);
    }
    if f.checks {
        f.tell(BLEND_FACTOR, &[], &[bytes_of(factor, usize::from(given))], 0);
    }
    f.put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::heaps(list, count, items);
    }
    if f.checks {
        f.tell(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)], 0);
    }
    if count > 0 {
        for &heap in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            f.retain(heap);
        }
    }
    f.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    let f = front(this);
    if let Some(list) = f.straight() {
        return made_constants::<false>(list, op, slot, count, values, offset);
    }
    if f.checks {
        f.tell(op, &[slot.into(), count.into(), offset.into()], &[bytes_of(values, count as usize)], 0);
    }
    if f.short && slot < 1 << 8 && count < 1 << 8 && offset < 1 << 16 {
        let values = bytes_of(values, count as usize);
        return f.put_short(op, slot | count << 8 | offset << 16, &[], values, 3 + values.len().div_ceil(8));
    }
    f.put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    let f = front(this);
    if let Some(list) = f.straight() {
        if f.tells
            && let Some(layout) = noted
            && let Some((way, same)) = crate::nativedraws::told(&mut f.told, compute, slot, handle, layout)
        {
            return with_state(list, |_, s| s.set_table_told(compute, slot, handle, layout, usize::from(way), same));
        }
        return with_state(list, |_, s| s.set_table_noted(compute, slot, handle, noted));
    }
    if f.checks {
        let words = [compute.into(), slot.into(), handle, noted.unwrap_or(0)];
        f.tell(TABLE, &words, &[filled_bytes(handle, noted)], written_to(handle, noted));
    }
    if f.tells
        && let Some(layout) = noted
        && !f.closed
        && let Some((way, same)) = crate::nativedraws::told(&mut f.told, compute, slot, handle, layout)
    {
        let half = u32::from(compute) | u32::from(way) << 1 | slot << 8;
        return f.put_short(TABLE_TOLD, half, &[handle, layout, same], &[], 4);
    }
    if f.short && slot < 1 << 16 {
        let half = u32::from(compute) | u32::from(noted.is_some()) << 1 | slot << 2;
        let args = [handle, noted.unwrap_or(0)];
        return f.put_short(TABLE, half, &args[..1 + usize::from(noted.is_some())], &[], 4);
    }
    f.put(
        TABLE,
        &[u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32, handle, noted.unwrap_or(0)],
    );
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    let f = front(this);
    if let Some(list) = f.straight() {
        return with_state(list, |_, s| s.set_view(compute, slot, address, size));
    }
    if f.checks {
        f.tell(ROOT_VIEW, &[compute.into(), slot.into(), address, size], &[], 0);
    }
    if f.short && slot < 1 << 16 {
        let args = [address, size];
        return f.put_short(ROOT_VIEW, u32::from(compute) | slot << 1, &args[..1 + usize::from(size != 0)], &[], 4);
    }
    f.put(ROOT_VIEW, &[u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::index_buffer(list, view);
    }
    if f.checks {
        f.tell(INDEX_BUFFER, &[], &[bytes_of(view, usize::from(given))], 0);
    }
    f.put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::vertex_buffers(list, start, count, views);
    }
    if f.checks {
        let bytes = bytes_of(views, if given { count as usize } else { 0 });
        f.tell(VERTEX_BUFFERS, &[start.into(), count.into(), given.into()], &[bytes], 0);
    }
    f.put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let f = front(this);
    if let Some(list) = f.straight() {
        return state::targets(list, count as u32, handles, one_range, &depth);
    }
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(f, crate::descriptor::rtv_record(handle)));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(f, crate::descriptor::dsv_record(depth)));
    let records = &records[..(count + 1) * RECORD];
    if f.checks {
        let bytes = bytes_of(records.as_ptr(), records.len());
        f.tell(TARGETS, &[count as u64, present, u64::from(depth != 0)], &[bytes], 0);
    }
    f.put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let f = front(this);
    if let Some(list) = f.straight() {
        return super::clear_rtv(list, handle, color, count, rects);
    }
    let view = record(f, crate::descriptor::rtv_record(handle));
    if f.checks {
        let blobs = [bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)];
        f.tell(CLEAR_RTV, &[count.into()], &blobs, 0);
    }
    f.put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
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
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let f = front(this);
    if let Some(list) = f.straight() {
        return super::clear_dsv(list, handle, flags, depth, stencil, count, rects);
    }
    let view = record(f, crate::descriptor::dsv_record(handle));
    if f.checks {
        let blobs = [bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)];
        f.tell(CLEAR_DSV, &[count.into(), flags.into(), stencil.into(), Word::word(depth)], &blobs, 0);
    }
    f.put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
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
    if dst.is_null() || src.is_null() {
        return;
    }
    let f = front(this);
    if let Some(list) = f.straight() {
        return super::copy_texture_region(list, dst, x, y, z, src, source_box);
    }
    if f.checks {
        let blobs = [bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(!source_box.is_null()))];
        f.tell(COPY_TEXTURE, &[x.into(), y.into(), z.into()], &blobs, 0);
    }
    unsafe {
        f.retain((*dst).resource);
        f.retain((*src).resource);
    }
    let boxed = !source_box.is_null();
    f.put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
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

#[inline]
fn in_full<'a>(op: u64, head: u64, w: &[u64], full: &'a mut [u64; crate::ownmem::MOST_ARGS]) -> &'a [u64] {
    let half = head >> 32;
    let more = w.get(1).copied().unwrap_or(0);
    match op {
        TABLE => full[..3].copy_from_slice(&[half & 3 | half >> 2 << 32, w[0], more]),
        ROOT_VIEW => full[..3].copy_from_slice(&[half & 1 | half >> 1 << 32, w[0], more]),
        _ => {
            let (count, wide) = SHAPES[op as usize];
            return crate::ownmem::unpack(head, w, count, wide, full);
        }
    }
    &full[..3]
}

fn is_draw(op: u64) -> bool {
    [Plain::DRAW, Plain::DRAW_INDEXED, Plain::DISPATCH_MESH, Plain::DISPATCH_MESH_X].iter().any(|&d| d as u64 == op)
}

fn passed_over(list: This, op: u64) -> bool {
    let indirect = op == Plain::EXECUTE_INDIRECT as u64;
    if !indirect && !is_draw(op) {
        return false;
    }
    let list = unsafe { &*list.cast::<List>() };
    if indirect && list.host.get().and_then(|h| h.as_ref()).is_none_or(|h| h.queries().open()) {
        return false;
    }
    list.state.lock().unwrap_or_else(|e| e.into_inner()).may_pass_over(indirect)
}

#[inline]
fn look_ahead(stream: &[u64], at: usize, ahead: &mut crate::listahead::Ahead) -> usize {
    let head = stream[at];
    let short = head & PACKED != 0;
    let (op, len) = if short {
        (head & 0xffff & !PACKED, (head >> 16 & 0xffff) as usize)
    } else {
        (head & 0xffff, (head >> 16) as usize)
    };
    let next = at + 1 + len;
    let w = &stream[at + 1..next.min(stream.len())];
    match (op, short, w) {
        (TABLE, true, [handle, more @ ..]) => ahead.table(*handle, more.first().copied()),
        (TABLE_TOLD, true, [handle, layout, ..]) => ahead.table(*handle, Some(*layout)),
        (TABLE, false, [flags, handle, layout, ..]) => ahead.table(*handle, (flags & 2 != 0).then_some(*layout)),
        (_, _, [pipeline, ..]) if op == Plain::SET_PIPELINE as u64 => ahead.pipeline(*pipeline as This),
        _ => {}
    }
    next
}

#[inline(never)]
fn short_call<const CHECK: bool>(list: This, head: u64, w: &[u64]) {
    let op = head & 0xffff & !PACKED;
    if matches!(op, COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS) {
        let half = (head >> 32) as u32;
        let (slot, count, offset) = (half & 0xff, half >> 8 & 0xff, half >> 16);
        return made_constants::<CHECK>(list, op, slot, count, at(w, 0, count as usize), offset);
    }
    if op == TABLE_TOLD {
        return told_table::<CHECK>(list, (head >> 32) as u32, w);
    }
    let mut full = [0u64; crate::ownmem::MOST_ARGS];
    let w = in_full(op, head, w, &mut full);
    match op {
        TABLE => made_table::<CHECK>(list, w),
        ROOT_VIEW => made_root_view::<CHECK>(list, w),
        _ => _ = run_plain::<CHECK>(op, list, w),
    }
}

#[inline]
fn made_constants<const CHECK: bool>(list: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    if CHECK {
        made(op, &[slot.into(), count.into(), offset.into()], &[bytes_of(values, count as usize)], 0);
    }
    if op == COMPUTE_CONSTANTS {
        state::compute_constants(list, slot, count, values, offset);
    } else {
        state::graphics_constants(list, slot, count, values, offset);
    }
}

#[cold]
fn table_made(compute: bool, slot: u32, handle: u64, layout: Option<u64>) {
    let words = [compute.into(), slot.into(), handle, layout.unwrap_or(0)];
    made(TABLE, &words, &[filled_bytes(handle, layout)], written_to(handle, layout));
}

#[inline]
fn made_table<const CHECK: bool>(list: This, w: &[u64]) {
    let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
    let (handle, layout) = (w[1], noted.then_some(w[2]));
    if CHECK {
        table_made(compute, slot, handle, layout);
    }
    with_state(list, |_, s| s.set_table_noted(compute, slot, handle, layout));
}

#[inline]
fn told_table<const CHECK: bool>(list: This, half: u32, w: &[u64]) {
    let &[handle, layout, same] = w else { return };
    let (compute, way, slot) = (half & 1 != 0, (half >> 1 & 0x7f) as usize, half >> 8);
    if CHECK {
        table_made(compute, slot, handle, Some(layout));
    }
    with_state(list, |_, s| s.set_table_told(compute, slot, handle, layout, way, same));
}

#[inline]
fn made_root_view<const CHECK: bool>(list: This, w: &[u64]) {
    let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
    let (address, size) = (w[1], w[2]);
    if CHECK {
        made(ROOT_VIEW, &[compute.into(), slot.into(), address, size], &[], 0);
    }
    with_state(list, |_, s| s.set_view(compute, slot, address, size));
}

fn translate(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    translate_as::<false>(list, stream, abandoned)
}

#[inline(never)]
fn translate_checked(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    let done = translate_as::<true>(list, stream, abandoned);
    TOLD.set((0, 0));
    let (calls, moved) = COMPARED.replace((0, 0));
    crate::nativerecord::compared(calls, moved);
    done
}

#[inline(always)]
fn translate_as<const CHECK: bool>(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = abandoned.load(Acquire);
    let unbound = crate::flip::on(crate::flip::LISTS_UNBOUND);
    let mut ahead = crate::listahead::on().then(|| (crate::listahead::Ahead::new(), 0));
    while i < stream.len() {
        if let Some((ahead, at)) = &mut ahead
            && !skip
            && !abandoned.load(Acquire)
        {
            ahead.step();
            while *at < stream.len().min(i + crate::listahead::WORDS) {
                *at = look_ahead(stream, *at, ahead);
            }
        }
        let head = stream[i];
        if head & PACKED != 0 {
            let len = (head >> 16 & 0xffff) as usize;
            let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
            i += 1 + len;
            calls += 1;
            if calls % 64 == 0 {
                skip = abandoned.load(Acquire);
            }
            if skip {
                continue;
            }
            if unbound && passed_over(list, head & 0xffff & !PACKED) {
                crate::ownmem::passed();
                continue;
            }
            short_call::<CHECK>(list, head, w);
            continue;
        }
        let (op, len) = (head & 0xffff, (head >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        if op == UPLOAD {
            let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            let back = unsafe { &mut *list.cast_mut().cast::<List>() };
            back.uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
            if back.host.get().is_some_and(|host| host.is_some()) && !skip {
                back.state.lock().unwrap_or_else(|e| e.into_inner()).upload_block(place, size);
            }
            continue;
        }
        if op == RR_EVALUATE {
            let run = unsafe { Box::from_raw(w[0] as *mut RrEvaluate) };
            if !skip {
                run(list);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if CHECK && op == TELL {
            TOLD.set((w[0], w[1]));
            calls -= 1;
            continue;
        }
        if unbound && passed_over(list, op) {
            crate::ownmem::passed();
            continue;
        }
        if run_plain::<CHECK>(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                if CHECK {
                    made(op, &w[..1], &[bytes_of(at_or::<Barrier>(w, 1), n)], 0);
                }
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(list, n as u32, std::ptr::null());
                    continue;
                }
                let mut groups: Vec<Group> = Vec::with_capacity(n);
                let mut from = 2 + n;
                for k in 0..n {
                    let head = w[2 + k];
                    let (kind, count) = (head as u32, (head >> 32) as u32);
                    let bytes = group_record_size(kind).unwrap_or(0) * count as usize;
                    groups.push(Group { kind, count, records: at(w, from, bytes) });
                    from += bytes.div_ceil(8);
                }
                if CHECK {
                    let size = |g: &Group| group_record_size(g.kind).unwrap_or(0) * g.count as usize;
                    let blobs: Vec<&[u8]> = groups.iter().map(|g| bytes_of(g.records, size(g))).collect();
                    made(op, &w[2..2 + n], &blobs, 0);
                }
                super::barrier_groups(list, n as u32, groups.as_ptr().cast());
            }
            VIEWPORTS => {
                let items = at(w, 1, n);
                if CHECK {
                    made(op, &w[..1], &[bytes_of(items, n)], 0);
                }
                state::viewports(list, n as u32, items);
            }
            SCISSORS => {
                let items = at(w, 1, n);
                if CHECK {
                    made(op, &w[..1], &[bytes_of(items, n)], 0);
                }
                state::scissors(list, n as u32, items);
            }
            BLEND_FACTOR => {
                let factor = at(w, 1, n);
                if CHECK {
                    made(op, &[], &[bytes_of(factor, n)], 0);
                }
                state::blend_factor(list, factor);
            }
            HEAPS => {
                let items = at(w, 1, n);
                if CHECK {
                    made(op, &w[..1], &[bytes_of(items, n)], 0);
                }
                state::heaps(list, n as u32, items);
            }
            COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS => {
                let values = at(w, 2, w[1] as usize);
                made_constants::<CHECK>(list, op, w[0] as u32, w[1] as u32, values, (w[0] >> 32) as u32);
            }
            TABLE => made_table::<CHECK>(list, w),
            ROOT_VIEW => made_root_view::<CHECK>(list, w),
            INDEX_BUFFER => {
                let view = at(w, 1, n);
                if CHECK {
                    made(op, &[], &[bytes_of(view, n)], 0);
                }
                state::index_buffer(list, view);
            }
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                if CHECK {
                    let count = w[0] >> 32;
                    let bytes = bytes_of(views, if w[1] != 0 { count as usize } else { 0 });
                    made(op, &[w[0] & 0xffff_ffff, count, w[1]], &[bytes], 0);
                }
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                if CHECK {
                    made(op, &w[..3], &[bytes_of(w[3..].as_ptr(), (n + 1) * RECORD)], 0);
                }
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                if CHECK {
                    let rects = bytes_of(at::<Rect>(w, 1 + RECORD + 2, n), n);
                    let blobs = [bytes_of(w[1..].as_ptr(), RECORD), bytes_of(at_or::<[f32; 4]>(w, 1 + RECORD), 1), rects];
                    made(op, &w[..1], &blobs, 0);
                }
                super::clear_rtv(list, w[1..].as_ptr() as u64, at_or(w, 1 + RECORD), n as u32, at(w, 1 + RECORD + 2, n));
            }
            CLEAR_DSV => {
                if CHECK {
                    let blobs = [bytes_of(w[3..].as_ptr(), RECORD), bytes_of(at::<Rect>(w, 3 + RECORD, n), n)];
                    made(op, &[w[0], w[1] & 0xffff_ffff, w[1] >> 32, w[2]], &blobs, 0);
                }
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                if CHECK {
                    let blobs = [
                        bytes_of(at_or::<CopyLocation>(w, 2), 1),
                        bytes_of(at_or::<CopyLocation>(w, 2 + step), 1),
                        bytes_of(at::<[u32; 6]>(w, 2 + 2 * step, boxed), boxed),
                    ];
                    made(op, &[w[0] & 0xffff_ffff, w[0] >> 32, w[1] & 0xffff_ffff], &blobs, 0);
                }
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (124, shading_rate as *const ()),
];

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        for _ in 0..1024 {
            pool.keep(Vec::with_capacity(16 * CHUNK));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        let before = pool.streams.len();
        let mut pool2 = Pool::new();
        pool2.keep(Vec::with_capacity(16 * CHUNK + 1));
        assert!(pool2.streams.is_empty() && pool2.bytes == 0);
        let s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.streams.len(), before - 1);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        pool.keep(s);
        assert_eq!(pool.streams.len(), before);
        assert!(pool.bytes <= POOL_BYTES);
    }

    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            pool.keep(Vec::with_capacity(chunk() + 256));
        }
        assert_eq!(pool.streams.len(), 1024);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    fn kept_as_is() -> [*const (); 11] {
        [
            super::super::list_query as *const (),
            super::super::list_release as *const (),
            object::parent_device as *const (),
            super::super::list_type as *const (),
            super::super::ignored_state as *const (),
            super::super::driver_hint as *const (),
            super::super::set_marker as *const (),
            super::super::begin_event as *const (),
            super::super::end_event as *const (),
            super::super::insert_gpu_marker as *const (),
            super::super::insert_timing_marker as *const (),
        ]
    }

    #[test]
    fn every_implemented_list_method_is_written_down_or_kept_on_purpose() {
        let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
        let kept = kept_as_is();
        for newer in [false, true] {
            let plain = super::super::list_table(newer);
            let thin = table(newer);
            for slot in 0..160 {
                if plain[slot] == missing[slot] {
                    assert_eq!(thin[slot], missing[slot], "slot {slot} (newer {newer}) is new in the thin table only");
                    continue;
                }
                if kept.contains(&plain[slot]) {
                    continue;
                }
                assert_ne!(
                    thin[slot], plain[slot],
                    "slot {slot} (newer {newer}): implemented by the list table but not written down (thin::MINE)"
                );
            }
        }
    }
}

#[cfg(test)]
mod table_lock_tests {
    use super::*;

    fn free(i: usize) -> bool {
        LOCKS[i][..lanes()].iter().all(|s| s.0.try_read().is_ok())
    }

    #[test]
    fn a_rewrite_covers_the_inline_lane_and_every_worker_until_drop() {
        const TABLE: usize = 23;
        let rewrite = Rewriting::begin();
        table_writing(TABLE as u32);
        table_writing(TABLE as u32);
        assert_eq!(HELD.with_borrow(Vec::len), lanes());
        for shard in &LOCKS[TABLE][..lanes()] {
            assert!(matches!(shard.0.try_read(), Err(std::sync::TryLockError::WouldBlock)));
        }
        drop(rewrite);
        assert!(free(TABLE));
        assert!(HELD.with_borrow(Vec::is_empty));
    }

    #[test]
    fn a_rewrite_keeps_draws_from_the_tables_it_writes_and_no_others() {
        table_writing(6);
        assert!(free(6));
        let rewrite = Rewriting::begin();
        assert!(free(6) && free(9));
        table_writing(6);
        table_writing(6);
        assert!(!free(6) && free(9));
        table_writing(9);
        assert!(!free(6) && !free(9));
        drop(rewrite);
        assert!(free(6) && free(9) && !rewriting());
    }
}

#[cfg(test)]
mod upload_tests {
    use super::super::*;
    use super::{COMPUTE_CONSTANTS, GRAPHICS_CONSTANTS, PACKED, ROOT_VIEW, TABLE};

    fn closed_list() -> Box<List> {
        let host = std::sync::OnceLock::new();
        let _ = host.set(None);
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
            host,
            auto_host: false,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            open_events: Default::default(),
            thin: thin::Front::default(),
        });
        list.thin.closed = true;
        list
    }

    #[test]
    fn a_closed_list_still_gets_an_upload_block() {
        let list = closed_list();
        let this: This = (&*list as *const List).cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert_eq!(place as usize % 256, 0);
        unsafe { std::ptr::write_bytes(place, 0xab, 100) };
        assert_eq!(list.thin.unrecorded.len(), 1);
        assert!(list.thin.words.is_empty(), "nothing is written down on a closed list");
    }

    fn calls(stream: &[u64]) -> Vec<(u64, Vec<u64>)> {
        let (mut i, mut calls) = (0, Vec::new());
        while i < stream.len() {
            let head = stream[i];
            let short = head & PACKED != 0;
            let len = (head >> 16 & 0xffff) as usize;
            let (op, w) = (head & 0xffff & !PACKED, &stream[i + 1..i + 1 + len]);
            i += 1 + len;
            let mut full = [0; crate::ownmem::MOST_ARGS];
            calls.push((op, match op {
                COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS if short => {
                    let half = head >> 32;
                    [&[half & 0xff | half >> 16 << 32, half >> 8 & 0xff][..], w].concat()
                }
                _ if short => super::in_full(op, head, w, &mut full).to_vec(),
                _ => w.to_vec(),
            }));
        }
        calls
    }

    #[test]
    fn calls_written_short_are_the_same_calls() {
        let written = |short: bool| {
            let mut list = closed_list();
            let this: This = (&*list as *const List).cast();
            list.thin.begin(0, std::ptr::null());
            list.thin.to_words();
            let recording = list.thin.recording.clone().unwrap();
            super::held(&recording.inner).scheduled = true;
            list.thin.short = short;
            super::topology(this, 4);
            super::draw_indexed(this, 36, 2, 5, 7, u32::MAX);
            super::draw(this, 3, 1, 2, 9);
            super::dispatch(this, 8, 9, 10);
            super::compute_view(this, 3, 0x1234_5678_9abc);
            super::graphics_constant(this, 1, u32::MAX, 2);
            super::compute_constants(this, 2, 3, [7u32, 8, 9].as_ptr(), 4);
            super::graphics_constants(this, 6, 2, [1u32, 2].as_ptr(), 300);
            super::depth_bounds(this, 0.25, 1.0);
            super::compute_table(this, 5, 0x7000_0000_1040);
            super::root_view(this, false, false, 7, 0x7000_0000_2000);
            super::stencil_ref(this, 255);
            (std::mem::take(&mut list.thin.words), std::mem::take(&mut list.thin.saved))
        };
        let ((full, none), (short, saved)) = (written(false), written(true));
        assert_eq!(none, 0);
        assert!(saved > 0 && short.len() + saved == full.len(), "a piece holds the same calls either way");
        assert_eq!(calls(&short), calls(&full));
    }

    #[test]
    fn a_checked_recording_makes_the_calls_it_was_told() {
        let layout = [0u32, 0, 2 | 2 << 24, 0, 0, 0, 0, 1 << 16];
        for (short, change) in [(false, false), (true, false), (true, true)] {
            let mut table = [[3u64; 4]; 2];
            let (l, t) = (layout.as_ptr() as u64, table.as_mut_ptr() as u64);
            let mut list = closed_list();
            let this: This = (&*list as *const List).cast();
            list.thin.begin(0, std::ptr::null());
            list.thin.to_words();
            let recording = list.thin.recording.clone().unwrap();
            super::held(&recording.inner).scheduled = true;
            (list.thin.short, list.thin.checks) = (short, true);
            list.thin.words.clear();
            super::topology(this, 4);
            super::draw_indexed(this, 36, 2, 5, -7, u32::MAX);
            super::depth_bounds(this, 0.25, 1.0);
            super::graphics_constants(this, 6, 3, [1u32, 2, 3].as_ptr(), 300);
            super::viewports(this, 1, &super::D3D12_VIEWPORT { Width: 9.0, ..Default::default() });
            super::scissors(this, 0, std::ptr::null());
            super::blend_factor(this, &[1.0, 2.0, 3.0, 4.0]);
            super::index_buffer(this, std::ptr::null());
            super::vertex_buffers(this, 1, 2, std::ptr::null());
            let null = 0u64;
            super::targets(this, 1, &null, 0, std::ptr::null());
            super::root_view(this, true, false, 7, 0x7000_0000_2000);
            let mut calls = 11;
            for _ in 0..2 {
                crate::tablefill::filled(t, l);
                super::graphics_table(this, 3, t);
                calls += 1;
            }
            let words = std::mem::take(&mut list.thin.words);
            if change {
                table[1][2] = 4;
                std::hint::black_box(&mut table);
            }
            let back = closed_list();
            let on: This = (&*back as *const List).cast();
            super::COMPARED.set((0, 0));
            super::WRONG.set(0);
            super::translate_as::<true>(on, &words, &super::AtomicBool::new(false));
            assert_eq!(super::COMPARED.replace((0, 0)), (calls, 0));
            assert_eq!(super::WRONG.get(), if change { 2 } else { 0 });
        }
    }

    #[test]
    fn a_told_table_is_written_with_its_way_and_its_same_slots() {
        let layout = [0u32, 0, 2 | 2 << 24, 0, 0, 0, 0, 1 << 16];
        let table = [[3u64; 4]; 2];
        let (l, t) = (layout.as_ptr() as u64, table.as_ptr() as u64);
        let written = |tells: bool| {
            let mut list = closed_list();
            let this: This = (&*list as *const List).cast();
            list.thin.begin(0, std::ptr::null());
            list.thin.to_words();
            let recording = list.thin.recording.clone().unwrap();
            super::held(&recording.inner).scheduled = true;
            (list.thin.tells, list.thin.short) = (tells, false);
            list.thin.words.clear();
            for _ in 0..2 {
                crate::tablefill::filled(t, l);
                super::graphics_table(this, 3, t);
            }
            super::graphics_table(this, 3, t);
            std::mem::take(&mut list.thin.words)
        };
        let told = |same: u64| [super::TABLE_TOLD | PACKED | 3 << 16 | 3 << 40, t, l, same];
        let bare = [TABLE | 3 << 16, 3 << 32, t, 0];
        assert_eq!(written(true), [told(0), told(3), bare].concat());
        let noted = [TABLE | 3 << 16, 2 | 3 << 32, t, l];
        assert_eq!(written(false), [noted, noted, bare].concat());
    }

    #[test]
    fn a_noted_table_and_a_sized_view_keep_both_their_words() {
        let mut full = [0; crate::ownmem::MOST_ARGS];
        let head = |op: u64, half: u64| op | PACKED | 2 << 16 | half << 32;
        assert_eq!(super::in_full(TABLE, head(TABLE, 1 | 2 | 9 << 2), &[5, 6], &mut full), [3 | 9 << 32, 5, 6]);
        assert_eq!(super::in_full(ROOT_VIEW, head(ROOT_VIEW, 9 << 1), &[5, 6], &mut full), [9 << 32, 5, 6]);
    }

    #[test]
    fn the_same_is_seen_ahead_in_short_and_full_words() {
        for short in [false, true] {
            let mut words: Vec<u64> = Vec::new();
            let mut call = |op: u64, args: &[u64], half: u64, few: &[u64]| {
                if short {
                    words.push(op | PACKED | (few.len() as u64) << 16 | half << 32);
                    words.extend_from_slice(few);
                } else {
                    words.push(op | (args.len() as u64) << 16);
                    words.extend_from_slice(args);
                }
            };
            let pipeline = super::Plain::SET_PIPELINE as u64;
            call(pipeline, &[0x7000], 0, &[0x7000]);
            call(TABLE, &[2 | 1 << 32, 0x1000, 0x9000], 2 | 1 << 2, &[0x1000, 0x9000]);
            call(TABLE, &[1 << 32, 0x2000, 0], 1 << 2, &[0x2000]);
            call(pipeline, &[0x7000], 0, &[0x7000]);
            call(pipeline, &[0], 0, &[0]);
            call(GRAPHICS_CONSTANTS, &[1, 2, 0x5555], 1, &[pipeline]);
            call(pipeline, &[0x8000], 0, &[0x8000]);
            let (mut ahead, mut at, mut calls) = (crate::listahead::Ahead::new(), 0, 0);
            while at < words.len() {
                at = super::look_ahead(&words, at, &mut ahead);
                calls += 1;
            }
            assert_eq!((at, calls), (words.len(), 7));
            assert_eq!(ahead.waiting(), (vec![0x7000, 0x8000], vec![(0x1000, 0x9000)]));
        }
    }

    #[test]
    fn a_closed_list_keeps_no_memory_for_its_next_words_when_short() {
        let mut list = closed_list();
        for short in [true, false] {
            list.thin.begin(0, std::ptr::null());
            list.thin.to_words();
            let recording = list.thin.recording.clone().unwrap();
            super::held(&recording.inner).scheduled = true;
            list.thin.short = short;
            assert!(list.thin.words.capacity() >= 2 && !list.thin.bare);
            list.thin.close();
            assert_eq!((list.thin.words.capacity() == 0, list.thin.bare), (short, short));
        }
    }

    #[test]
    fn target_and_clear_snapshots_pin_each_resource_through_delayed_replay() {
        static TABLE: Table<3> = Table([std::ptr::null(), object::add_ref as *const (), object::release as *const ()]);
        let null = std::ptr::null();
        for clear in [false, true] {
            let resources = [Object::new(&TABLE), Object::new(&TABLE), Object::new(&TABLE)];
            let mut list = closed_list();
            let this: This = (&*list as *const List).cast();
            list.thin.begin(0, null);
            list.thin.to_words();
            let recording = list.thin.recording.clone().unwrap();
            let back = closed_list();
            {
                let mut inner = super::held(&recording.inner);
                inner.scheduled = true;
                inner.back = Box::into_raw(back) as usize;
            }
            let mut slots = [[0u64; 16]; 3];
            let base = slots.as_mut_ptr() as u64;
            let depth = base + 256;
            for r in &resources {
                object::add_ref(r);
            }
            crate::descriptor::create_rtv(null, &resources[0], std::ptr::null(), base);
            crate::descriptor::create_rtv(null, &resources[1], std::ptr::null(), base + 128);
            crate::descriptor::create_dsv(null, &resources[2], std::ptr::null(), depth);
            if clear {
                for handle in [base, base + 128] {
                    super::clear_rtv(this, handle, &[0.0; 4], 0, std::ptr::null());
                }
                super::clear_dsv(this, depth, 1, 1.0, 0, 0, std::ptr::null());
            } else {
                super::targets(this, 2, &base, 1, &depth);
            }
            list.thin.close();
            slots.fill([0; 16]);
            for r in &resources {
                assert_eq!(object::release(r), 1);
            }
            recording.run();
            let back = std::mem::take(&mut super::held(&recording.inner).back);
            unsafe { drop(Box::from_raw(back as *mut List)) };
            assert!(recording.done());
            for r in &resources {
                assert_eq!(object::add_ref(r), 1, "worker released its pin");
                object::release(r);
            }
        }
    }

    #[test]
    fn deferred_recording_pins_com_objects_until_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[repr(C)]
        struct Dummy {
            object: Object,
            dropped: *const AtomicBool,
        }
        impl Drop for Dummy {
            fn drop(&mut self) {
                unsafe { (*self.dropped).store(true, Ordering::SeqCst) };
            }
        }
        extern "system" fn dummy_release(this: This) -> u32 {
            object::release_boxed::<Dummy>(this)
        }
        static DUMMY_TABLE: Table<8> = {
            let mut f = object::missing_table::<{ object::PIPELINE }, 8>();
            f[2] = dummy_release as *const ();
            Table(f)
        };

        let dropped = AtomicBool::new(false);
        let dummy = Box::into_raw(Box::new(Dummy {
            object: Object::new(&DUMMY_TABLE),
            dropped: &dropped,
        }))
        .cast_const()
        .cast::<Object>();
        object::add_ref(dummy);

        let mut list = closed_list();
        let this: This = (&*list as *const List).cast();
        list.thin.retain(dummy);
        assert!(list.thin.refs.is_empty());

        list.thin.begin(0, dummy);
        list.thin.to_words();
        super::set_pipeline(this, dummy);
        assert_eq!(list.thin.refs.len(), 1);

        assert_eq!(dummy_release(dummy), 1);
        assert!(!dropped.load(Ordering::SeqCst), "recording must keep COM object alive");

        list.thin.leave();
        assert!(dropped.load(Ordering::SeqCst), "pinned COM object must be released when recording ends");
    }
}

#[cfg(test)]
mod deferred_rr_tests {
    use super::*;

    #[test]
    fn an_evaluate_and_all_behind_it_wait_for_the_submission() {
        let live = Arc::new(());
        let evaluate = |front: &mut Front| {
            let held = live.clone();
            let run: RrEvaluate = Box::new(move |_| drop(held));
            front.deferred_rr = true;
            front.put(RR_EVALUATE, &[Box::into_raw(Box::new(run)) as u64]);
        };
        let recording = Arc::new(Recording::new(0));
        held(&recording.inner).scheduled = true;
        let mut front = Front::default();
        front.recording = Some(recording.clone());
        evaluate(&mut front);
        for _ in 0..chunk() {
            front.put(ROOT_VIEW, &[0, 0, 0]);
        }
        front.close();
        assert_eq!(recording.handed.load(Relaxed), 0);
        front.release_rr();
        assert_eq!(recording.handed.load(Relaxed), 1);
        let words = held(&recording.inner).chunks.pop_front().unwrap();
        assert_eq!(words[0] & 0xffff, RR_EVALUATE);
        assert_eq!(words.last().unwrap() & 0xffff, CLOSE);
        assert_eq!(Arc::strong_count(&live), 2);
        let abandoned = AtomicBool::new(true);
        translate(std::ptr::null(), &words[..2], &abandoned);
        assert_eq!(Arc::strong_count(&live), 1);
        front.closed = false;
        evaluate(&mut front);
        front.leave();
        assert_eq!(Arc::strong_count(&live), 1);
    }
}

#[cfg(test)]
mod scheduler_tests {
    use super::*;

    fn job(required: bool) -> Arc<Recording> {
        let r = Arc::new(Recording::new(0));
        r.required.store(required, Release);
        r
    }

    #[test]
    fn sched_priority_parses_legacy_and_demand_values() {
        for asked in [None, Some("demand"), Some("auto"), Some(""), Some("fast")] {
            assert_eq!(SchedPriority::parse(asked), SchedPriority::Demand);
        }
        for asked in ["normal", "NORMAL", " normal ", "0", "off", "OFF"] {
            assert_eq!(SchedPriority::parse(Some(asked)), SchedPriority::Normal);
        }
        for asked in ["1", "on", "true", "above", "above_normal", "always", " ABOVE "] {
            assert_eq!(SchedPriority::parse(Some(asked)), SchedPriority::AboveNormal);
        }
        for asked in ["2", "highest", "HIGHEST"] {
            assert_eq!(SchedPriority::parse(Some(asked)), SchedPriority::Highest);
        }
        assert_eq!(SchedPriority::Demand.peak_priority(), 1);
        assert_eq!(SchedPriority::Normal.peak_priority(), 0);
        assert_eq!(SchedPriority::Highest.peak_priority(), 2);
    }

    #[test]
    fn take_ready_picks_largest_required_first_and_breaks_ties_fifo() {
        let [bg, small, tie_a, huge, tie_b] = [job(false), job(true), job(true), job(true), job(true)];
        bg.handed_words.store(9999, Release);
        small.handed_words.store(100, Release);
        tie_a.handed_words.store(500, Release);
        huge.handed_words.store(2000, Release);
        tie_b.handed_words.store(500, Release);
        let mut queue = VecDeque::from([bg.clone(), small.clone(), tie_a.clone(), huge.clone(), tie_b.clone()]);
        for expected in [&huge, &tie_a, &tie_b, &small, &bg] {
            assert!(Arc::ptr_eq(&take_ready(&mut queue, true, true).unwrap(), expected));
        }
        assert!(queue.is_empty());
        let mut queue = VecDeque::from([bg.clone(), huge.clone()]);
        assert!(Arc::ptr_eq(&take_ready(&mut queue, false, true).unwrap(), &bg));
    }

    #[test]
    fn handoff_only_exchanges_a_background_job_for_a_required_one() {
        let background = job(false);
        let required = job(true);
        let mut queue = VecDeque::from([required.clone()]);
        let next = handoff(&mut queue, &background, true).unwrap();
        assert!(Arc::ptr_eq(&next, &required));
        assert!(queue.iter().any(|r| Arc::ptr_eq(r, &background)));
        let mut queue = VecDeque::from([required.clone()]);
        assert!(handoff(&mut queue, &required, true).is_none());
        let waited = job(false);
        waited.waiters.fetch_add(1, AcqRel);
        assert!(handoff(&mut queue, &waited, true).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_worker_above_the_job_threads_comes_down_and_leaves_nothing_raised() {
        use crate::flip::{OVER_MOST, OVER_US, TRANSLATORS_LEVEL, TRANSLATORS_OVER, TRANSLATORS_READY};
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        let _alone = crate::flip::STANDING.lock().unwrap_or_else(|e| e.into_inner());
        let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let slot = WorkerSlot::new();
        TRANSLATORS_LEVEL.store(true, Relaxed);
        TRANSLATORS_OVER.store(true, Relaxed);
        let ep = slot.begin_recording();
        assert!(slot.boost_if_epoch(ep, true));
        assert_eq!(priority(), 15);
        slot.step_down();
        assert!(priority() == 15 || slot.over_since.load(Relaxed) == 0);
        slot.over_since.store(crate::host::now_us().saturating_sub(OVER_US).max(1), Relaxed);
        std::thread::sleep(std::time::Duration::from_micros(OVER_US + 1000));
        slot.step_down();
        assert_eq!((priority(), slot.is_boosted(), held(&slot.ctrl).over), (2, true, false));
        slot.end_recording();
        assert!(slot.ensure_normal());
        assert_eq!(priority(), 0);
        let ep = slot.begin_recording();
        assert!(slot.boost_if_epoch(ep, true));
        slot.end_recording();
        assert!(slot.ensure_normal() && slot.over_since.load(Relaxed) == 0);
        assert_eq!(priority(), 0);
        let taken: Vec<bool> = (0..=OVER_MOST).map(|_| crate::flip::take_over()).collect();
        assert_eq!(taken.iter().filter(|&&t| t).count(), OVER_MOST);
        for _ in 0..OVER_MOST {
            crate::flip::leave_over(None, false);
        }
        TRANSLATORS_OVER.store(false, Relaxed);
        TRANSLATORS_READY.store(true, Relaxed);
        slot.rest();
        assert_eq!(priority(), 2);
        TRANSLATORS_READY.store(false, Relaxed);
        slot.rest();
        assert_eq!(priority(), 0);
        TRANSLATORS_LEVEL.store(false, Relaxed);
    }

    #[test]
    fn owner_tags_round_trip_and_remaining_work_falls_back_to_chunks() {
        for slot in 0..MOST_THREADS {
            let token = pack_owner(slot, 17);
            assert_eq!(unpack_owner(token), Some((slot, 17)));
        }
        assert_eq!(unpack_owner(0), None);
        let r = Recording::new(0);
        r.handed.fetch_add(3, Release);
        r.translated.fetch_add(1, Release);
        assert_eq!(r.remaining_work(), 2);
        r.handed_words.store(1000, Release);
        r.translated_words.store(250, Release);
        assert_eq!(r.remaining_work(), 750);
    }
}
