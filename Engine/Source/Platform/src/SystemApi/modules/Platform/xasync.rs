#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::xgameruntime::{Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing};

pub const PROVIDER: Guid = Guid {
    data1: 0x073b_7dcb,
    data2: 0x1fcf,
    data3: 0x4030,
    data4: [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28],
};

pub const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
pub const E_ABORT: HRESULT = 0x8000_4004_u32 as i32;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_NOT_SUFFICIENT_BUFFER: HRESULT = 0x8007_007A_u32 as i32;
pub const E_ILLEGAL_METHOD_CALL: HRESULT = 0x8000_000E_u32 as i32;

const WORK: u32 = 0;
const COMPLETION: u32 = 1;
const INFINITE: u32 = u32::MAX;

type Callback = extern "system" fn(*mut c_void, bool);
type DropContext = extern "system" fn(*mut c_void);
type MonitorCallback = extern "system" fn(*mut c_void, *const Queue, u32);
type TerminatedCallback = extern "system" fn(*mut c_void);
type CompletionRoutine = extern "system" fn(*mut AsyncBlock);
type Provider = extern "system" fn(u32, *const ProviderData) -> HRESULT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Manual,
    ThreadPool,
    Serialized,
    Immediate,
}

impl Mode {
    fn from_raw(mode: u32) -> Option<Mode> {
        [
            Mode::Manual,
            Mode::ThreadPool,
            Mode::Serialized,
            Mode::Immediate,
        ]
        .get(mode as usize)
        .copied()
    }
}

fn pool_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_XASYNC_POOL"))
}

fn tied_work_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_XASYNC_TIED_WORK"))
}

#[derive(Clone, Copy)]
struct Task {
    context: usize,
    callback: usize,
    on_drop: usize,
}

impl Task {
    fn new(context: *mut c_void, callback: Callback) -> Task {
        Task {
            context: context as usize,
            callback: callback as usize,
            on_drop: 0,
        }
    }

    fn owning(context: *mut c_void, callback: Callback, on_drop: DropContext) -> Task {
        Task {
            context: context as usize,
            callback: callback as usize,
            on_drop: on_drop as usize,
        }
    }

    fn reclaim(&self) {
        if self.on_drop != 0 {
            let on_drop: DropContext = unsafe { std::mem::transmute(self.on_drop) };
            on_drop(self.context as *mut c_void);
        }
    }

    fn run(self, canceled: bool) {
        let callback: Callback = unsafe { std::mem::transmute(self.callback) };
        callback(self.context as *mut c_void, canceled);
    }
}

struct TermCallback {
    context: usize,
    callback: usize,
}

impl TermCallback {
    fn new(context: *mut c_void, callback: TerminatedCallback) -> Self {
        Self {
            context: context as usize,
            callback: callback as usize,
        }
    }

    fn run(self) {
        let callback: TerminatedCallback = unsafe { std::mem::transmute(self.callback) };
        callback(self.context as *mut c_void);
    }
}

struct QueueAccounting {
    terminated: AtomicBool,
    term: Mutex<TermState>,
    term_cv: Condvar,
}

impl QueueAccounting {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            terminated: AtomicBool::new(false),
            term: Mutex::default(),
            term_cv: Condvar::new(),
        })
    }

    fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::Acquire)
    }

    fn try_acquire_work(self: &Arc<Self>) -> Option<WorkGuard> {
        let mut term = lock(&self.term);
        if term.terminated {
            return None;
        }
        term.outstanding += 1;
        Some(WorkGuard(Arc::clone(self)))
    }

    fn wait_delay(&self, deadline: Instant) -> bool {
        let mut term = lock(&self.term);
        while !term.terminated {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (guard, result) = self
                .term_cv
                .wait_timeout(term, remaining)
                .unwrap_or_else(|e| e.into_inner());
            term = guard;
            if result.timed_out() {
                return term.terminated;
            }
        }
        true
    }

    fn take_ready_termination_callbacks(
        self: &Arc<Self>,
        term: &mut TermState,
    ) -> Option<(Vec<TermCallback>, RunningCallbackGuard)> {
        if !term.terminated || term.outstanding != 0 || term.pending_callbacks.is_empty() {
            return None;
        }
        let callbacks = std::mem::take(&mut term.pending_callbacks);
        term.running_callbacks += 1;
        Some((callbacks, RunningCallbackGuard(Arc::clone(self))))
    }

    fn dispatch_pending_termination_callbacks(self: &Arc<Self>) {
        let dispatch = {
            let mut term = lock(&self.term);
            self.take_ready_termination_callbacks(&mut term)
        };
        if let Some((callbacks, guard)) = dispatch {
            Self::spawn_termination_callbacks(callbacks, guard);
        }
    }

    fn spawn_termination_callbacks(callbacks: Vec<TermCallback>, guard: RunningCallbackGuard) {
        std::thread::spawn(move || {
            leila_tracy::thread_name("xasync: terminated callback");
            super::placement::title_thread();
            let _guard = guard;
            for callback in callbacks {
                callback.run();
            }
        });
    }
}

struct WorkGuard(Arc<QueueAccounting>);

impl Drop for WorkGuard {
    fn drop(&mut self) {
        let dispatch = {
            let mut term = lock(&self.0.term);
            term.outstanding -= 1;
            if term.outstanding == 0 {
                self.0.term_cv.notify_all();
                self.0.take_ready_termination_callbacks(&mut term)
            } else {
                None
            }
        };
        if let Some((callbacks, guard)) = dispatch {
            QueueAccounting::spawn_termination_callbacks(callbacks, guard);
        }
    }
}

struct RunningCallbackGuard(Arc<QueueAccounting>);

impl Drop for RunningCallbackGuard {
    fn drop(&mut self) {
        let mut term = lock(&self.0.term);
        term.running_callbacks -= 1;
        if term.running_callbacks == 0 {
            self.0.term_cv.notify_all();
        }
    }
}

struct ScheduledTask {
    task: Task,
    work: WorkGuard,
}

impl ScheduledTask {
    fn belongs_to(&self, accounting: &Arc<QueueAccounting>) -> bool {
        Arc::ptr_eq(&self.work.0, accounting)
    }

    fn is_canceled(&self) -> bool {
        self.work.0.is_terminated()
    }

    fn run(self, canceled: bool) {
        let mut this = std::mem::ManuallyDrop::new(self);
        this.task.on_drop = 0;
        let task = this.task;
        task.run(canceled);
        unsafe { std::ptr::drop_in_place(&mut this.work) };
    }
}

impl Drop for ScheduledTask {
    fn drop(&mut self) {
        self.task.reclaim();
    }
}

fn drain_queue_tasks(
    deque: &mut VecDeque<ScheduledTask>,
    accounting: &Arc<QueueAccounting>,
) -> Vec<ScheduledTask> {
    let mut removed = Vec::new();
    let len = deque.len();
    for _ in 0..len {
        if let Some(task) = deque.pop_front() {
            if task.belongs_to(accounting) {
                removed.push(task);
            } else {
                deque.push_back(task);
            }
        }
    }
    removed
}

struct Port {
    mode: Mode,
    tasks: Mutex<VecDeque<ScheduledTask>>,
    ready: Condvar,
}

impl Port {
    fn new(mode: Mode) -> Arc<Port> {
        let port = Arc::new(Port {
            mode,
            tasks: Mutex::default(),
            ready: Condvar::new(),
        });
        if mode == Mode::Serialized {
            let worker = port.clone();
            std::thread::spawn(move || {
                leila_tracy::thread_name("xasync: serialized port");
                super::placement::title_thread();
                loop {
                    match worker.take(1000, || false) {
                        Some(task) => {
                            let canceled = task.is_canceled();
                            task.run(canceled);
                        }
                        None if Arc::strong_count(&worker) == 1 => break,
                        None => {}
                    }
                }
            });
        }
        port
    }

    fn submit(&self, task: ScheduledTask) -> Result<(), ScheduledTask> {
        match self.mode {
            Mode::Immediate => {
                if task.is_canceled() {
                    return Err(task);
                }
                task.run(false);
                Ok(())
            }
            Mode::ThreadPool => POOL.submit(task),
            Mode::Manual | Mode::Serialized => {
                let mut tasks = lock(&self.tasks);
                if task.is_canceled() {
                    return Err(task);
                }
                tasks.push_back(task);
                drop(tasks);
                self.ready.notify_one();
                Ok(())
            }
        }
    }

    fn drain_for(&self, accounting: &Arc<QueueAccounting>) -> Vec<ScheduledTask> {
        let mut tasks = lock(&self.tasks);
        let removed = drain_queue_tasks(&mut tasks, accounting);
        drop(tasks);
        self.ready.notify_all();
        removed
    }

    fn take(&self, timeout_ms: u32, ended: impl Fn() -> bool) -> Option<ScheduledTask> {
        let waiting = |t: &mut VecDeque<ScheduledTask>| t.is_empty() && !ended();
        let tasks = lock(&self.tasks);
        let mut tasks = if timeout_ms == INFINITE {
            self.ready
                .wait_while(tasks, waiting)
                .unwrap_or_else(|e| e.into_inner())
        } else {
            let timeout = Duration::from_millis(timeout_ms.into());
            self.ready
                .wait_timeout_while(tasks, timeout, waiting)
                .unwrap_or_else(|e| e.into_inner())
                .0
        };
        if ended() {
            return None;
        }
        tasks.pop_front()
    }
}

struct Pool {
    state: Mutex<(VecDeque<ScheduledTask>, usize, usize)>,
    ready: Condvar,
}

static POOL: Pool = Pool {
    state: Mutex::new((VecDeque::new(), 0, 0)),
    ready: Condvar::new(),
};

fn pool_worker_cap(parallelism: usize) -> usize {
    parallelism.clamp(2, 8)
}

fn max_pool_workers() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        pool_worker_cap(std::thread::available_parallelism().map_or(4, |n| n.get()))
    })
}

impl Pool {
    fn submit(&'static self, task: ScheduledTask) -> Result<(), ScheduledTask> {
        let mut state = lock(&self.state);
        if task.is_canceled() {
            return Err(task);
        }
        state.0.push_back(task);
        let cap = if pool_enabled() { max_pool_workers() } else { usize::MAX };
        if state.0.len() > state.1 && state.2 < cap {
            state.2 += 1;
            std::thread::spawn(move || {
                leila_tracy::thread_name("xasync: worker");
                super::placement::title_thread();
                self.work()
            });
        } else {
            self.ready.notify_one();
        }
        Ok(())
    }

    fn drain_for(&self, accounting: &Arc<QueueAccounting>) -> Vec<ScheduledTask> {
        let mut state = lock(&self.state);
        drain_queue_tasks(&mut state.0, accounting)
    }

    fn work(&self) {
        let mut state = lock(&self.state);
        loop {
            while state.0.is_empty() {
                state.1 += 1;
                state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
                state.1 -= 1;
            }
            let task = state.0.pop_front();
            drop(state);
            if let Some(task) = task {
                let canceled = task.is_canceled();
                task.run(canceled);
            }
            state = lock(&self.state);
        }
    }
}

struct DelayedItem {
    deadline: Instant,
    seq: u64,
    queue: Arc<Queue>,
    port: u32,
    scheduled: ScheduledTask,
}

impl PartialEq for DelayedItem {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}
impl Eq for DelayedItem {}
impl PartialOrd for DelayedItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for DelayedItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct DelayedScheduler {
    heap: Mutex<(BinaryHeap<Reverse<DelayedItem>>, u64)>,
    wake: Condvar,
}

impl DelayedScheduler {
    fn drain_for(&self, accounting: &Arc<QueueAccounting>) -> Vec<ScheduledTask> {
        let mut guard = lock(&self.heap);
        let old = std::mem::take(&mut guard.0);
        let mut kept = BinaryHeap::with_capacity(old.len());
        let mut drained = Vec::new();
        for Reverse(item) in old {
            if Arc::ptr_eq(&item.queue.accounting, accounting) {
                drained.push(item.scheduled);
            } else {
                kept.push(Reverse(item));
            }
        }
        guard.0 = kept;
        if !drained.is_empty() {
            self.wake.notify_one();
        }
        drained
    }
}

static DELAYED: LazyLock<DelayedScheduler> = LazyLock::new(|| {
    let sched = DelayedScheduler {
        heap: Mutex::new((BinaryHeap::new(), 0)),
        wake: Condvar::new(),
    };
    let _ = std::thread::Builder::new()
        .name("xasync: timer".to_owned())
        .spawn(|| {
            leila_tracy::thread_name("xasync: timer");
            super::placement::title_thread();
            loop {
                let mut guard = lock(&DELAYED.heap);
                let ready = loop {
                    let next = guard.0.peek().map(|Reverse(top)| top.deadline);
                    if let Some(deadline) = next {
                        let now = Instant::now();
                        if deadline <= now {
                            break guard.0.pop().map(|r| r.0);
                        }
                        let wait = deadline.saturating_duration_since(now);
                        guard = DELAYED
                            .wake
                            .wait_timeout(guard, wait)
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    } else {
                        guard = DELAYED.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                };
                drop(guard);
                if let Some(item) = ready {
                    if item.queue.is_terminated() {
                        item.scheduled.run(true);
                    } else if let Err(scheduled) = item.queue.deliver(item.port, item.scheduled) {
                        scheduled.run(true);
                    }
                }
            }
        });
    sched
});

#[derive(Default)]
struct TermState {
    terminated: bool,
    outstanding: usize,
    pending_callbacks: Vec<TermCallback>,
    running_callbacks: usize,
}

pub struct Queue {
    ports: [Arc<Port>; 2],
    monitors: Mutex<Vec<(u64, usize, usize)>>,
    accounting: Arc<QueueAccounting>,
}

impl Queue {
    fn new(ports: [Arc<Port>; 2]) -> Arc<Queue> {
        Arc::new(Queue {
            ports,
            monitors: Mutex::default(),
            accounting: QueueAccounting::new(),
        })
    }

    fn is_terminated(&self) -> bool {
        self.accounting.is_terminated()
    }

    fn submit(self: &Arc<Self>, port: u32, delay_ms: u32, task: Task) -> HRESULT {
        self.submit_with(port, delay_ms, task, pool_enabled())
    }

    fn submit_with(
        self: &Arc<Self>,
        port: u32,
        delay_ms: u32,
        task: Task,
        pooled: bool,
    ) -> HRESULT {
        if port > COMPLETION {
            task.reclaim();
            return E_INVALIDARG;
        }
        let Some(work) = self.accounting.try_acquire_work() else {
            task.reclaim();
            return E_ABORT;
        };
        let scheduled = ScheduledTask { task, work };
        if delay_ms == 0 {
            if let Err(scheduled) = self.deliver(port, scheduled) {
                drop(scheduled);
                return E_ABORT;
            }
        } else if pooled {
            let deadline = Instant::now() + Duration::from_millis(delay_ms.into());
            let mut guard = lock(&DELAYED.heap);
            if self.is_terminated() {
                drop(guard);
                scheduled.run(true);
                return S_OK;
            }
            let seq = guard.1;
            guard.1 = seq.wrapping_add(1);
            guard.0.push(Reverse(DelayedItem {
                deadline,
                seq,
                queue: self.clone(),
                port,
                scheduled,
            }));
            DELAYED.wake.notify_one();
        } else {
            let queue = self.clone();
            let deadline = Instant::now() + Duration::from_millis(delay_ms.into());
            std::thread::spawn(move || {
                super::placement::title_thread();
                if queue.accounting.wait_delay(deadline) {
                    scheduled.run(true);
                } else if let Err(scheduled) = queue.deliver(port, scheduled) {
                    scheduled.run(true);
                }
            });
        }
        S_OK
    }

    fn deliver(self: &Arc<Self>, port: u32, task: ScheduledTask) -> Result<(), ScheduledTask> {
        self.ports[port as usize].submit(task)?;
        let monitors = lock(&self.monitors).clone();
        for (_, context, callback) in monitors {
            let callback: MonitorCallback = unsafe { std::mem::transmute(callback) };
            callback(context as *mut c_void, Arc::as_ptr(self), port);
        }
        Ok(())
    }

    fn drain_pending_tasks(&self) -> Vec<ScheduledTask> {
        self.drain_pending_tasks_with(pool_enabled())
    }

    fn drain_pending_tasks_with(&self, pooled: bool) -> Vec<ScheduledTask> {
        let mut pending = Vec::new();
        let mut uses_pool = false;
        for port in &self.ports {
            if port.mode == Mode::ThreadPool {
                uses_pool = true;
            }
            pending.extend(port.drain_for(&self.accounting));
        }
        if uses_pool {
            pending.extend(POOL.drain_for(&self.accounting));
        }
        if pooled {
            pending.extend(DELAYED.drain_for(&self.accounting));
        }
        pending
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static PROCESS_QUEUE: Mutex<Option<Option<Arc<Queue>>>> = Mutex::new(None);

fn process_queue() -> Option<Arc<Queue>> {
    lock(&PROCESS_QUEUE)
        .get_or_insert_with(|| {
            Some(Queue::new([
                Port::new(Mode::ThreadPool),
                Port::new(Mode::ThreadPool),
            ]))
        })
        .clone()
}

fn queue(handle: *const Queue) -> Option<Arc<Queue>> {
    if handle.is_null() {
        return process_queue();
    }
    unsafe {
        Arc::increment_strong_count(handle);
        Some(Arc::from_raw(handle))
    }
}

pub fn XTaskQueueCreate(work: u32, completion: u32, out: *mut *const Queue) -> HRESULT {
    let (Some(work), Some(completion)) = (Mode::from_raw(work), Mode::from_raw(completion)) else {
        return E_INVALIDARG;
    };
    if out.is_null() {
        return E_INVALIDARG;
    }
    let queue = Queue::new([Port::new(work), Port::new(completion)]);
    unsafe { out.write(Arc::into_raw(queue)) };
    S_OK
}

pub fn XTaskQueueGetPort(handle: *const Queue, port: u32, out: *mut *const c_void) -> HRESULT {
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    if port > COMPLETION || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(Arc::as_ptr(&queue.ports[port as usize]).cast()) };
    S_OK
}

pub fn XTaskQueueCreateComposite(
    work: *const c_void,
    completion: *const c_void,
    out: *mut *const Queue,
) -> HRESULT {
    if work.is_null() || completion.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let port = |p: *const c_void| {
        unsafe {
            Arc::increment_strong_count(p.cast::<Port>());
            Arc::from_raw(p.cast::<Port>())
        }
    };
    let queue = Queue::new([port(work), port(completion)]);
    unsafe { out.write(Arc::into_raw(queue)) };
    S_OK
}

pub fn XTaskQueueDuplicateHandle(handle: *const Queue, out: *mut *const Queue) -> HRESULT {
    match queue(handle) {
        Some(queue) if !out.is_null() => {
            unsafe { out.write(Arc::into_raw(queue)) };
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

pub fn XTaskQueueCloseHandle(handle: *const Queue) {
    if !handle.is_null() {
        unsafe { Arc::decrement_strong_count(handle) };
    }
}

pub fn XTaskQueueDispatch(handle: *const Queue, port: u32, timeout_ms: u32) -> bool {
    let Some(queue) = queue(handle) else {
        return false;
    };
    let Some(port) = queue.ports.get(port as usize) else {
        return false;
    };
    if port.mode != Mode::Manual || queue.is_terminated() {
        return false;
    }
    match port.take(timeout_ms, || queue.is_terminated()) {
        Some(task) => {
            let canceled = task.is_canceled();
            task.run(canceled);
            true
        }
        None => false,
    }
}

pub fn XTaskQueueSubmitDelayedCallback(
    handle: *const Queue,
    port: u32,
    delay_ms: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    match (queue(handle), callback) {
        (Some(queue), Some(callback)) => queue.submit(port, delay_ms, Task::new(context, callback)),
        _ => E_INVALIDARG,
    }
}

pub fn XTaskQueueTerminate(
    handle: *const Queue,
    wait: bool,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    let mut term_cb = callback.map(|cb| TermCallback::new(context, cb));
    let accounting = Arc::clone(&queue.accounting);
    {
        let mut term = lock(&accounting.term);
        term.terminated = true;
        accounting.terminated.store(true, Ordering::Release);
        if !wait
            && let Some(cb) = term_cb.take()
        {
            term.pending_callbacks.push(cb);
        }
        accounting.term_cv.notify_all();
    }
    let pending = queue.drain_pending_tasks();
    if !wait {
        if !pending.is_empty() {
            std::thread::spawn(move || {
                leila_tracy::thread_name("xasync: cancel pending");
                super::placement::title_thread();
                for task in pending {
                    task.run(true);
                }
            });
        }
        accounting.dispatch_pending_termination_callbacks();
        return S_OK;
    }

    for task in pending {
        task.run(true);
    }
    accounting.dispatch_pending_termination_callbacks();
    let sync_cb = {
        let term = lock(&accounting.term);
        let mut term = accounting
            .term_cv
            .wait_while(term, |t| {
                t.outstanding > 0 || t.running_callbacks > 0 || !t.pending_callbacks.is_empty()
            })
            .unwrap_or_else(|e| e.into_inner());
        term_cb.map(|cb| {
            term.running_callbacks += 1;
            (cb, RunningCallbackGuard(Arc::clone(&accounting)))
        })
    };
    if let Some((cb, guard)) = sync_cb {
        cb.run();
        drop(guard);
    }
    S_OK
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

pub fn XTaskQueueRegisterMonitor(
    handle: *const Queue,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    let (Some(queue), Some(callback)) = (queue(handle), callback) else {
        return E_INVALIDARG;
    };
    if token.is_null() {
        return E_INVALIDARG;
    }
    let id = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    lock(&queue.monitors).push((id, context as usize, callback as usize));
    unsafe { token.write(id) };
    S_OK
}

pub fn XTaskQueueUnregisterMonitor(handle: *const Queue, token: u64) {
    if let Some(queue) = queue(handle) {
        lock(&queue.monitors).retain(|m| m.0 != token);
    }
}

pub fn XTaskQueueGetCurrentProcessTaskQueue(out: *mut *const Queue) -> bool {
    let found = process_queue();
    if !out.is_null() {
        unsafe { out.write(found.clone().map_or(std::ptr::null(), Arc::into_raw)) };
    }
    found.is_some()
}

pub fn XTaskQueueSetCurrentProcessTaskQueue(handle: *const Queue) {
    let new = if handle.is_null() {
        None
    } else {
        queue(handle)
    };
    *lock(&PROCESS_QUEUE) = Some(new);
}

#[repr(C)]
pub struct AsyncBlock {
    pub queue: *const Queue,
    pub context: *mut c_void,
    pub callback: Option<CompletionRoutine>,
    pub internal: [usize; 4],
}

#[repr(C)]
pub struct ProviderData {
    pub block: *mut AsyncBlock,
    pub buffer_size: usize,
    pub buffer: *mut c_void,
    pub context: *mut c_void,
}

const OP_BEGIN: u32 = 0;
const OP_DO_WORK: u32 = 1;
const OP_GET_RESULT: u32 = 2;
const OP_CANCEL: u32 = 3;
const OP_CLEANUP: u32 = 4;

#[derive(Default)]
struct CallState {
    completing: bool,
    done: bool,
}

struct Call {
    provider: Provider,
    context: usize,
    identity: usize,
    block: usize,
    state: Mutex<CallState>,
    finished: Condvar,
}

impl Call {
    fn provider(
        &self,
        op: u32,
        block: *mut AsyncBlock,
        size: usize,
        buffer: *mut c_void,
    ) -> HRESULT {
        let data = ProviderData {
            block,
            buffer_size: size,
            buffer,
            context: self.context as *mut c_void,
        };
        (self.provider)(op, &data)
    }
}

static CALLS: LazyLock<Mutex<HashMap<usize, Arc<Call>>>> = LazyLock::new(Default::default);

fn call(block: *mut AsyncBlock) -> Option<Arc<Call>> {
    lock(&CALLS).get(&(block as usize)).cloned()
}

fn words(block: *mut AsyncBlock) -> (&'static AtomicUsize, &'static AtomicUsize) {
    unsafe {
        let internal = std::ptr::addr_of_mut!((*block).internal).cast::<AtomicUsize>();
        (&*internal.add(1), &*internal.add(2))
    }
}

fn status(block: *mut AsyncBlock) -> HRESULT {
    words(block).0.load(Ordering::Acquire) as u32 as i32
}

pub fn XAsyncBegin(
    block: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    _identity_name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    let Some(provider) = provider else {
        return E_INVALIDARG;
    };
    if block.is_null() {
        return E_INVALIDARG;
    }
    let call = Arc::new(Call {
        provider,
        context: context as usize,
        identity: identity as usize,
        block: block as usize,
        state: Mutex::default(),
        finished: Condvar::new(),
    });
    {
        let mut calls = lock(&CALLS);
        if calls.contains_key(&(block as usize)) {
            return E_INVALIDARG;
        }
        let (status, size) = words(block);
        status.store(E_PENDING as u32 as usize, Ordering::Release);
        size.store(0, Ordering::Release);
        calls.insert(block as usize, call.clone());
    }
    let hr = call.provider(OP_BEGIN, block, 0, std::ptr::null_mut());
    if hr < 0 {
        XAsyncComplete(block, hr, 0);
    }
    S_OK
}

pub fn XAsyncSchedule(block: *mut AsyncBlock, delay_ms: u32) -> HRESULT {
    schedule_with(block, delay_ms, tied_work_enabled())
}

fn schedule_with(block: *mut AsyncBlock, delay_ms: u32, tied: bool) -> HRESULT {
    extern "system" fn work(block: *mut c_void, canceled: bool) {
        let block = block.cast::<AsyncBlock>();
        let Some(call) = call(block) else { return };
        let hr = if canceled {
            E_ABORT
        } else {
            call.provider(OP_DO_WORK, block, 0, std::ptr::null_mut())
        };
        if hr != E_PENDING {
            XAsyncComplete(block, hr, 0);
        }
    }
    extern "system" fn tied_work(context: *mut c_void, canceled: bool) {
        let scheduled = unsafe { Arc::from_raw(context.cast_const().cast::<Call>()) };
        let block = scheduled.block as *mut AsyncBlock;
        let current = call(block).is_some_and(|call| Arc::ptr_eq(&call, &scheduled));
        if !current || lock(&scheduled.state).completing {
            return;
        }
        let hr = if canceled {
            E_ABORT
        } else {
            scheduled.provider(OP_DO_WORK, block, 0, std::ptr::null_mut())
        };
        if hr != E_PENDING {
            complete_call(scheduled, block, hr, 0);
        }
    }
    extern "system" fn drop_call(context: *mut c_void) {
        drop(unsafe { Arc::from_raw(context.cast_const().cast::<Call>()) });
    }
    if block.is_null() {
        return E_INVALIDARG;
    }
    let Some(call) = call(block) else {
        return E_INVALIDARG;
    };
    let handle = unsafe { (*block).queue };
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    if tied {
        let context = Arc::into_raw(call);
        queue.submit(
            WORK,
            delay_ms,
            Task::owning(context.cast_mut().cast(), tied_work, drop_call),
        )
    } else {
        queue.submit(WORK, delay_ms, Task::new(block.cast(), work))
    }
}

pub fn XAsyncComplete(block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    let Some(call) = call(block) else { return };
    complete_call(call, block, result, required_size);
}

fn complete_with_context(
    block: *mut AsyncBlock,
    expected_context: usize,
    result: HRESULT,
    required_size: usize,
) {
    let Some(call) = call(block) else { return };
    if call.context != expected_context {
        return;
    }
    complete_call(call, block, result, required_size);
}

fn complete_call(call: Arc<Call>, block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    extern "system" fn complete(block: *mut c_void, _canceled: bool) {
        let block = block.cast::<AsyncBlock>();
        if let Some(routine) = unsafe { (*block).callback } {
            routine(block);
        }
    }
    if result == E_PENDING {
        return;
    }
    {
        let mut state = lock(&call.state);
        if state.completing {
            return;
        }
        state.completing = true;
    }
    let (handle, routine) = unsafe { ((*block).queue, (*block).callback) };
    let (status, size) = words(block);
    let release_now = result < 0 || required_size == 0;
    if release_now {
        call.provider(OP_CLEANUP, block, 0, std::ptr::null_mut());
    }
    {
        let mut calls = lock(&CALLS);
        let mut state = lock(&call.state);
        if release_now
            && calls
                .get(&(block as usize))
                .is_some_and(|cur| Arc::ptr_eq(cur, &call))
        {
            calls.remove(&(block as usize));
        }
        size.store(required_size, Ordering::Release);
        status.store(result as u32 as usize, Ordering::Release);
        state.done = true;
        call.finished.notify_all();
    }
    if routine.is_some() {
        let task = Task::new(block.cast(), complete);
        match queue(handle) {
            Some(queue) if queue.submit(COMPLETION, 0, task) == S_OK => {}
            _ => task.run(true),
        }
    }
}

pub fn XAsyncGetStatus(block: *mut AsyncBlock, wait: bool) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    if wait && let Some(call) = call(block) {
        let state = lock(&call.state);
        drop(call.finished.wait_while(state, |s| !s.done));
    }
    status(block)
}

pub fn XAsyncGetResultSize(block: *mut AsyncBlock, out: *mut usize) -> HRESULT {
    if block.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let hr = status(block);
    if hr >= 0 {
        unsafe { out.write(words(block).1.load(Ordering::Acquire)) };
    }
    hr
}

pub fn XAsyncCancel(block: *mut AsyncBlock) {
    if let Some(call) = call(block) {
        if lock(&call.state).completing {
            return;
        }
        call.provider(OP_CANCEL, block, 0, std::ptr::null_mut());
        complete_call(call, block, E_ABORT, 0);
    }
}

pub fn XAsyncGetResult(
    block: *mut AsyncBlock,
    identity: *const c_void,
    buffer_size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let hr = status(block);
    let size = words(block).1.load(Ordering::Acquire);
    if hr < 0 || size == 0 {
        if hr >= 0 && !used.is_null() {
            unsafe { used.write(0) };
        }
        return hr;
    }
    let call = {
        let mut calls = lock(&CALLS);
        let Some(call) = calls.get(&(block as usize)) else {
            return E_ILLEGAL_METHOD_CALL;
        };
        if call.identity != identity as usize {
            return E_INVALIDARG;
        }
        if buffer_size < size || buffer.is_null() {
            return E_NOT_SUFFICIENT_BUFFER;
        }
        calls.remove(&(block as usize)).expect("checked present")
    };
    let hr = call.provider(OP_GET_RESULT, block, buffer_size, buffer);
    if !used.is_null() {
        unsafe { used.write(size) };
    }
    call.provider(OP_CLEANUP, block, 0, std::ptr::null_mut());
    hr
}

pub fn finished(block: *mut AsyncBlock, identity: *const c_void, hr: HRESULT) -> HRESULT {
    finished_with(
        block,
        identity,
        if hr < 0 { Err(hr) } else { Ok(Vec::new()) },
    )
}

pub fn finished_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    result: Result<Vec<u8>, HRESULT>,
) -> HRESULT {
    type Data = Result<Vec<u8>, HRESULT>;
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        let data = unsafe { &*data };
        let result = data.context.cast::<Data>();
        match op {
            OP_CLEANUP => drop(unsafe { Box::from_raw(result) }),
            OP_BEGIN => {
                let (hr, len) = match unsafe { &*result } {
                    Ok(bytes) => (S_OK, bytes.len()),
                    Err(hr) => (*hr, 0),
                };
                XAsyncComplete(data.block, hr, len);
            }
            OP_GET_RESULT => unsafe {
                if let Ok(bytes) = &*result {
                    data.buffer
                        .cast::<u8>()
                        .copy_from(bytes.as_ptr(), bytes.len());
                }
            },
            _ => {}
        }
        S_OK
    }
    let context = Box::into_raw(Box::new(result));
    let hr = XAsyncBegin(
        block,
        context.cast(),
        identity,
        std::ptr::null(),
        Some(provider),
    );
    if hr < 0 {
        drop(unsafe { Box::from_raw(context) });
    }
    hr
}

pub fn pending_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    work: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    type WorkFn = Box<dyn FnOnce() -> Result<Vec<u8>, HRESULT> + Send>;
    struct PendingData {
        inner: Mutex<(Option<WorkFn>, Vec<u8>)>,
        cleaned: AtomicBool,
    }
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        let data = unsafe { &*data };
        let state = data.context.cast::<PendingData>();
        match op {
            OP_CLEANUP => {
                let arc = unsafe { Arc::from_raw(state) };
                arc.cleaned.store(true, Ordering::Release);
            }
            OP_BEGIN => {
                let worker_state = unsafe {
                    Arc::increment_strong_count(state);
                    Arc::from_raw(state)
                };
                let work = worker_state.inner.lock().unwrap_or_else(|e| e.into_inner()).0.take();
                let (block, context) = (data.block as usize, Arc::as_ptr(&worker_state) as usize);
                std::thread::spawn(move || {
                    leila_tracy::thread_name("xasync: asynchronous work");
                    super::placement::title_thread();
                    let result = work.map_or(Err(E_ABORT), |work| work());
                    if worker_state.cleaned.load(Ordering::Acquire) {
                        return;
                    }
                    let (hr, len) = match &result {
                        Ok(bytes) => (S_OK, bytes.len()),
                        Err(hr) => (*hr, 0),
                    };
                    if let Ok(bytes) = result {
                        worker_state.inner.lock().unwrap_or_else(|e| e.into_inner()).1 = bytes;
                    }
                    complete_with_context(block as *mut AsyncBlock, context, hr, len);
                });
            }
            OP_GET_RESULT => unsafe {
                let inner = (*state).inner.lock().unwrap_or_else(|e| e.into_inner());
                data.buffer
                    .cast::<u8>()
                    .copy_from(inner.1.as_ptr(), inner.1.len());
            },
            _ => {}
        }
        S_OK
    }
    let state = Arc::new(PendingData {
        inner: Mutex::new((Some(Box::new(work)), Vec::new())),
        cleaned: AtomicBool::new(false),
    });
    let context = Arc::into_raw(state);
    let hr = XAsyncBegin(block, context.cast_mut().cast(), identity, std::ptr::null(), Some(provider));
    if hr < 0 {
        drop(unsafe { Arc::from_raw(context) });
    }
    hr
}

pub fn result<T>(block: *mut AsyncBlock, identity: *const c_void, out: *mut T) -> HRESULT {
    XAsyncGetResult(
        block,
        identity,
        size_of::<T>(),
        out.cast(),
        std::ptr::null_mut(),
    )
}

pub fn bytes<T: Copy>(value: T) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts((&raw const value).cast::<u8>(), size_of::<T>()) }.to_vec()
}

type Work = extern "system" fn(*mut AsyncBlock) -> HRESULT;

pub fn XAsyncRun(block: *mut AsyncBlock, work: Option<Work>) -> HRESULT {
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        let data = unsafe { &*data };
        match op {
            OP_BEGIN => XAsyncSchedule(data.block, 0),
            OP_DO_WORK => {
                let work = unsafe { std::mem::transmute::<*mut c_void, Work>(data.context) };
                work(data.block)
            }
            _ => S_OK,
        }
    }
    let Some(work) = work else {
        return E_INVALIDARG;
    };
    let identity = XAsyncRun as *const c_void;
    XAsyncBegin(
        block,
        work as *mut c_void,
        identity,
        std::ptr::null(),
        Some(provider),
    )
}

pub static OBJECT: Object = Object::new("task queue", &VTABLE);

pub const INTERFACES: &[Interface] = &[(PROVIDER, PROVIDER, &OBJECT)];

type This = *const Object;
extern "system" fn m_get_status(_: This, b: *mut AsyncBlock, wait: u8) -> HRESULT {
    XAsyncGetStatus(b, wait != 0)
}
extern "system" fn m_get_result_size(_: This, b: *mut AsyncBlock, out: *mut usize) -> HRESULT {
    XAsyncGetResultSize(b, out)
}
extern "system" fn m_cancel(_: This, b: *mut AsyncBlock) {
    XAsyncCancel(b)
}
extern "system" fn m_run(_: This, b: *mut AsyncBlock, work: Option<Work>) -> HRESULT {
    XAsyncRun(b, work)
}
extern "system" fn m_begin(
    _: This,
    b: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    XAsyncBegin(b, context, identity, name, provider)
}
extern "system" fn m_schedule(_: This, b: *mut AsyncBlock, delay: u32) -> HRESULT {
    XAsyncSchedule(b, delay)
}
extern "system" fn m_complete(_: This, b: *mut AsyncBlock, hr: HRESULT, size: usize) {
    XAsyncComplete(b, hr, size)
}
extern "system" fn m_get_result(
    _: This,
    b: *mut AsyncBlock,
    identity: *const c_void,
    size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> HRESULT {
    XAsyncGetResult(b, identity, size, buffer, used)
}
extern "system" fn m_create(
    _: This,
    work: u32,
    completion: u32,
    out: *mut *const Queue,
) -> HRESULT {
    XTaskQueueCreate(work, completion, out)
}
extern "system" fn m_create_composite(
    _: This,
    work: *const c_void,
    completion: *const c_void,
    out: *mut *const Queue,
) -> HRESULT {
    XTaskQueueCreateComposite(work, completion, out)
}
extern "system" fn m_get_port(
    _: This,
    q: *const Queue,
    port: u32,
    out: *mut *const c_void,
) -> HRESULT {
    XTaskQueueGetPort(q, port, out)
}
extern "system" fn m_duplicate(_: This, q: *const Queue, out: *mut *const Queue) -> HRESULT {
    XTaskQueueDuplicateHandle(q, out)
}
extern "system" fn m_dispatch(_: This, q: *const Queue, port: u32, timeout: u32) -> bool {
    XTaskQueueDispatch(q, port, timeout)
}
extern "system" fn m_close(_: This, q: *const Queue) {
    XTaskQueueCloseHandle(q)
}
extern "system" fn m_submit(
    _: This,
    q: *const Queue,
    port: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(q, port, 0, context, callback)
}
extern "system" fn m_submit_delayed(
    _: This,
    q: *const Queue,
    port: u32,
    delay: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(q, port, delay, context, callback)
}
extern "system" fn m_terminate(
    _: This,
    q: *const Queue,
    wait: u8,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    XTaskQueueTerminate(q, wait != 0, context, callback)
}
extern "system" fn m_register_monitor(
    _: This,
    q: *const Queue,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    XTaskQueueRegisterMonitor(q, context, callback, token)
}
extern "system" fn m_unregister_monitor(_: This, q: *const Queue, token: u64) {
    XTaskQueueUnregisterMonitor(q, token)
}
extern "system" fn m_get_process_queue(_: This, out: *mut *const Queue) -> bool {
    XTaskQueueGetCurrentProcessTaskQueue(out)
}
extern "system" fn m_set_process_queue(_: This, q: *const Queue) {
    XTaskQueueSetCurrentProcessTaskQueue(q)
}
extern "system" fn m_check_thread(_: This) {}

static VTABLE: Methods<31> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    m_get_status as *const (),
    m_get_result_size as *const (),
    m_cancel as *const (),
    m_run as *const (),
    m_begin as *const (),
    missing::<8> as *const (),
    m_schedule as *const (),
    m_complete as *const (),
    m_get_result as *const (),
    m_create as *const (),
    m_create_composite as *const (),
    m_get_port as *const (),
    m_duplicate as *const (),
    m_dispatch as *const (),
    m_close as *const (),
    m_submit as *const (),
    m_submit_delayed as *const (),
    missing::<20> as *const (),
    missing::<21> as *const (),
    m_terminate as *const (),
    m_register_monitor as *const (),
    m_unregister_monitor as *const (),
    m_get_process_queue as *const (),
    m_set_process_queue as *const (),
    missing::<27> as *const (),
    missing::<28> as *const (),
    m_check_thread as *const (),
    missing::<30> as *const (),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn manual_queue() -> *const Queue {
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        assert!(!q.is_null());
        q
    }

    #[test]
    fn pending_with_cancel_before_worker_finishes_does_not_uaf_or_corrupt_reused_block() {
        let q = manual_queue();
        let mut block = Box::new(AsyncBlock {
            queue: q,
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        });
        let identity = 0x1111usize as *const c_void;
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        assert_eq!(
            pending_with(&mut *block, identity, move || {
                let _ = rx.recv();
                let _ = done_tx.send(());
                Ok(vec![1, 2, 3, 4])
            }),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut *block, false), E_PENDING);

        XAsyncCancel(&mut *block);
        assert_eq!(XAsyncGetStatus(&mut *block, false), E_ABORT);

        let (tx2, rx2) = std::sync::mpsc::channel::<()>();
        let identity2 = 0x2222usize as *const c_void;
        assert_eq!(
            pending_with(&mut *block, identity2, move || {
                let _ = rx2.recv();
                Ok(vec![9, 8])
            }),
            S_OK
        );

        tx.send(()).unwrap();
        done_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(XAsyncGetStatus(&mut *block, false), E_PENDING);

        tx2.send(()).unwrap();
        assert_eq!(XAsyncGetStatus(&mut *block, true), S_OK);
        let mut out = [0u8; 2];
        let mut used = 0usize;
        assert_eq!(XAsyncGetResult(&mut *block, identity2, out.len(), out.as_mut_ptr().cast(), &mut used), S_OK);
        assert_eq!(used, 2);
        assert_eq!(out, [9, 8]);
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn get_result_claims_call_exclusively_under_concurrent_callers() {
        let q = manual_queue();
        let identity = 0x3333usize as *const c_void;
        for _ in 0..32 {
            let mut block = Box::new(AsyncBlock {
                queue: q,
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            });
            assert_eq!(finished_with(&mut *block, identity, Ok(vec![0xDE, 0xAD, 0xBE, 0xEF])), S_OK);
            assert_eq!(XAsyncGetStatus(&mut *block, true), S_OK);

            let mut tiny = [0u8; 2];
            assert_eq!(
                XAsyncGetResult(&mut *block, identity, tiny.len(), tiny.as_mut_ptr().cast(), std::ptr::null_mut()),
                E_NOT_SUFFICIENT_BUFFER
            );

            let block_addr = (&mut *block as *mut AsyncBlock) as usize;
            let id_addr = identity as usize;
            let barrier = Arc::new(Barrier::new(2));
            let b1 = barrier.clone();
            let t1 = std::thread::spawn(move || {
                let mut buf = [0u8; 4];
                b1.wait();
                let hr = XAsyncGetResult(
                    block_addr as *mut AsyncBlock,
                    id_addr as *const c_void,
                    buf.len(),
                    buf.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                );
                (hr, buf)
            });
            let mut buf2 = [0u8; 4];
            barrier.wait();
            let hr2 = XAsyncGetResult(&mut *block, identity, buf2.len(), buf2.as_mut_ptr().cast(), std::ptr::null_mut());
            let (hr1, buf1) = t1.join().unwrap();

            assert!(
                (hr1 == S_OK && buf1 == [0xDE, 0xAD, 0xBE, 0xEF] && hr2 == E_ILLEGAL_METHOD_CALL)
                    || (hr2 == S_OK && buf2 == [0xDE, 0xAD, 0xBE, 0xEF] && hr1 == E_ILLEGAL_METHOD_CALL),
                "unexpected results: hr1={hr1:#x} hr2={hr2:#x}"
            );
        }
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn delayed_callback_on_terminated_queue_runs_canceled_and_is_not_enqueued() {
        extern "system" fn cb(ctx: *mut c_void, canceled: bool) {
            let flag = unsafe { &*ctx.cast::<AtomicUsize>() };
            flag.store(if canceled { 2 } else { 1 }, Ordering::Release);
        }

        let q = manual_queue();
        let state = Box::new(AtomicUsize::new(0));
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(
                q,
                WORK,
                25,
                (&*state as *const AtomicUsize).cast_mut().cast(),
                Some(cb),
            ),
            S_OK
        );
        assert_eq!(XTaskQueueTerminate(q, true, std::ptr::null_mut(), None), S_OK);

        assert_eq!(
            state.load(Ordering::Acquire),
            2,
            "delayed callback must complete with canceled=true before wait=true returns"
        );
        assert!(!XTaskQueueDispatch(q, WORK, 0), "terminated queue must not enqueue delayed task");
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn terminate_wait_true_cancels_long_delayed_callback_before_termination_callback() {
        struct Ctx {
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn delayed_cb(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<Ctx>() };
            lock(&ctx.events).push(if canceled { "delayed_canceled" } else { "delayed_ran" });
        }
        extern "system" fn term_cb(ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<Ctx>() };
            lock(&ctx.events).push("terminated");
        }

        let q = manual_queue();
        let ctx = Box::new(Ctx {
            events: Mutex::new(Vec::new()),
        });
        let raw_ctx = (&*ctx as *const Ctx).cast_mut().cast();

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 5_000, raw_ctx, Some(delayed_cb)),
            S_OK
        );
        let started = Instant::now();
        assert_eq!(XTaskQueueTerminate(q, true, raw_ctx, Some(term_cb)), S_OK);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "termination should wake delayed submissions promptly, took {:?}",
            started.elapsed()
        );
        assert_eq!(*lock(&ctx.events), vec!["delayed_canceled", "terminated"]);
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, raw_ctx, Some(delayed_cb)),
            E_ABORT
        );
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn terminate_wait_true_blocks_until_in_flight_manual_and_immediate_callbacks_finish() {
        struct InFlightCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn work_cb(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<InFlightCtx>() };
            assert!(!canceled, "in-flight callback started before termination");
            if let Some(tx) = lock(&ctx.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&ctx.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&ctx.events).push("in_flight_done");
        }
        extern "system" fn term_cb(ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<InFlightCtx>() };
            lock(&ctx.events).push("terminated");
        }

        for mode in [0u32, 3u32] {
            let mut q = std::ptr::null();
            assert_eq!(XTaskQueueCreate(mode, 0, &mut q), S_OK);

            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let ctx = Arc::new(InFlightCtx {
                entered_tx: Mutex::new(Some(entered_tx)),
                release_rx: Mutex::new(Some(release_rx)),
                events: Mutex::new(Vec::new()),
            });
            let ctx_ptr = Arc::as_ptr(&ctx) as usize;
            let q_addr = q as usize;

            let runner = if mode == 0 {
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(q, WORK, 0, ctx_ptr as *mut c_void, Some(work_cb)),
                    S_OK
                );
                std::thread::spawn(move || {
                    assert!(XTaskQueueDispatch(q_addr as *const Queue, WORK, INFINITE));
                })
            } else {
                std::thread::spawn(move || {
                    assert_eq!(
                        XTaskQueueSubmitDelayedCallback(
                            q_addr as *const Queue,
                            WORK,
                            0,
                            ctx_ptr as *mut c_void,
                            Some(work_cb),
                        ),
                        S_OK
                    );
                })
            };

            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let (term_done_tx, term_done_rx) = std::sync::mpsc::channel();
            let terminator = std::thread::spawn(move || {
                let hr = XTaskQueueTerminate(
                    q_addr as *const Queue,
                    true,
                    ctx_ptr as *mut c_void,
                    Some(term_cb),
                );
                let _ = term_done_tx.send(hr);
            });

            assert!(
                term_done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
                "wait=true must block while mode={mode} callback is in flight"
            );
            assert!(
                lock(&ctx.events).is_empty(),
                "termination callback must not run while mode={mode} callback is in flight"
            );

            release_tx.send(()).unwrap();
            assert_eq!(term_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), S_OK);
            terminator.join().unwrap();
            runner.join().unwrap();

            assert_eq!(*lock(&ctx.events), vec!["in_flight_done", "terminated"]);
            XTaskQueueCloseHandle(q);
        }
    }

    #[test]
    fn terminate_wait_true_tracks_thread_pool_and_serialized_ports() {
        struct PortCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn blocking_cb(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<PortCtx>() };
            assert!(!canceled, "first callback started before termination");
            if let Some(tx) = lock(&ctx.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&ctx.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&ctx.events).push("in_flight_done");
        }
        extern "system" fn queued_cb(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<PortCtx>() };
            lock(&ctx.events).push(if canceled { "queued_canceled" } else { "queued_ran" });
        }
        extern "system" fn term_cb(ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<PortCtx>() };
            lock(&ctx.events).push("terminated");
        }

        for mode in [1u32, 2u32] {
            let mut q = std::ptr::null();
            assert_eq!(XTaskQueueCreate(mode, mode, &mut q), S_OK);

            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let ctx = Arc::new(PortCtx {
                entered_tx: Mutex::new(Some(entered_tx)),
                release_rx: Mutex::new(Some(release_rx)),
                events: Mutex::new(Vec::new()),
            });
            let ctx_ptr = Arc::as_ptr(&ctx) as usize;
            let q_addr = q as usize;

            assert_eq!(
                XTaskQueueSubmitDelayedCallback(q, WORK, 0, ctx_ptr as *mut c_void, Some(blocking_cb)),
                S_OK
            );
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            if mode == 2 {
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(
                        q,
                        WORK,
                        0,
                        ctx_ptr as *mut c_void,
                        Some(queued_cb),
                    ),
                    S_OK
                );
            } else {
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(
                        q,
                        COMPLETION,
                        5_000,
                        ctx_ptr as *mut c_void,
                        Some(queued_cb),
                    ),
                    S_OK
                );
            }

            let (term_done_tx, term_done_rx) = std::sync::mpsc::channel();
            let terminator = std::thread::spawn(move || {
                let hr = XTaskQueueTerminate(
                    q_addr as *const Queue,
                    true,
                    ctx_ptr as *mut c_void,
                    Some(term_cb),
                );
                let _ = term_done_tx.send(hr);
            });

            assert!(
                term_done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
                "wait=true must wait for mode={mode} in-flight callback"
            );

            release_tx.send(()).unwrap();
            assert_eq!(term_done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), S_OK);
            terminator.join().unwrap();

            let events = lock(&ctx.events).clone();
            assert_eq!(events.len(), 3, "unexpected events for mode={mode}: {events:?}");
            assert!(events.contains(&"queued_canceled"), "missing queued_canceled: {events:?}");
            assert!(events.contains(&"in_flight_done"), "missing in_flight_done: {events:?}");
            assert_eq!(events.last(), Some(&"terminated"), "terminated must run last: {events:?}");
            XTaskQueueCloseHandle(q);
        }
    }

    #[test]
    fn terminate_wait_false_returns_promptly_and_runs_callback_asynchronously() {
        struct AsyncOnlyCtx {
            caller_tid: std::thread::ThreadId,
            allow_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            done_tx: Mutex<Option<std::sync::mpsc::Sender<std::thread::ThreadId>>>,
        }
        extern "system" fn async_only_term_cb(ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<AsyncOnlyCtx>() };
            if let Some(rx) = lock(&ctx.allow_rx).take() {
                let _ = rx.recv();
            }
            if let Some(tx) = lock(&ctx.done_tx).take() {
                let _ = tx.send(std::thread::current().id());
            }
        }

        let q = manual_queue();
        let (allow_tx, allow_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ctx = Box::new(AsyncOnlyCtx {
            caller_tid: std::thread::current().id(),
            allow_rx: Mutex::new(Some(allow_rx)),
            done_tx: Mutex::new(Some(done_tx)),
        });
        let raw_ctx = (&*ctx as *const AsyncOnlyCtx).cast_mut().cast();

        assert_eq!(XTaskQueueTerminate(q, false, raw_ctx, Some(async_only_term_cb)), S_OK);
        allow_tx.send(()).unwrap();
        let cb_tid = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_ne!(cb_tid, ctx.caller_tid, "wait=false callback must run asynchronously");
        XTaskQueueCloseHandle(q);

        struct DeferredCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            term_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            events: Mutex<Vec<&'static str>>,
        }
        extern "system" fn in_flight_cb(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<DeferredCtx>() };
            assert!(!canceled);
            if let Some(tx) = lock(&ctx.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&ctx.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&ctx.events).push("in_flight_done");
        }
        extern "system" fn deferred_term_cb(ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<DeferredCtx>() };
            lock(&ctx.events).push("terminated");
            if let Some(tx) = lock(&ctx.term_tx).take() {
                let _ = tx.send(());
            }
        }

        let mut q2 = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q2), S_OK);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (term_tx, term_rx) = std::sync::mpsc::channel();
        let ctx2 = Box::new(DeferredCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            term_tx: Mutex::new(Some(term_tx)),
            events: Mutex::new(Vec::new()),
        });
        let raw_ctx2 = (&*ctx2 as *const DeferredCtx).cast_mut().cast();

        assert_eq!(XTaskQueueSubmitDelayedCallback(q2, WORK, 0, raw_ctx2, Some(in_flight_cb)), S_OK);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        assert_eq!(XTaskQueueTerminate(q2, false, raw_ctx2, Some(deferred_term_cb)), S_OK);
        assert!(
            term_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "termination callback must wait for in-flight work even with wait=false"
        );

        release_tx.send(()).unwrap();
        term_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(*lock(&ctx2.events), vec!["in_flight_done", "terminated"]);
        XTaskQueueCloseHandle(q2);
    }

    #[test]
    fn terminate_composite_queue_only_cancels_terminating_queues_tasks() {
        struct Record {
            events: Mutex<Vec<(&'static str, bool)>>,
        }
        extern "system" fn base_cb(ctx: *mut c_void, canceled: bool) {
            let rec = unsafe { &*ctx.cast::<Record>() };
            lock(&rec.events).push(("base", canceled));
        }
        extern "system" fn comp_cb(ctx: *mut c_void, canceled: bool) {
            let rec = unsafe { &*ctx.cast::<Record>() };
            lock(&rec.events).push(("comp", canceled));
        }

        let base = manual_queue();
        let mut work_port = std::ptr::null();
        let mut comp_port = std::ptr::null();
        assert_eq!(XTaskQueueGetPort(base, WORK, &mut work_port), S_OK);
        assert_eq!(XTaskQueueGetPort(base, COMPLETION, &mut comp_port), S_OK);
        let mut composite = std::ptr::null();
        assert_eq!(XTaskQueueCreateComposite(work_port, comp_port, &mut composite), S_OK);

        let rec = Box::new(Record {
            events: Mutex::new(Vec::new()),
        });
        let raw_rec = (&*rec as *const Record).cast_mut().cast();

        assert_eq!(XTaskQueueSubmitDelayedCallback(base, WORK, 0, raw_rec, Some(base_cb)), S_OK);
        assert_eq!(XTaskQueueSubmitDelayedCallback(composite, WORK, 0, raw_rec, Some(comp_cb)), S_OK);
        assert_eq!(XTaskQueueSubmitDelayedCallback(base, WORK, 0, raw_rec, Some(base_cb)), S_OK);
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(composite, COMPLETION, 0, raw_rec, Some(comp_cb)),
            S_OK
        );

        assert_eq!(XTaskQueueTerminate(composite, true, std::ptr::null_mut(), None), S_OK);
        assert_eq!(
            *lock(&rec.events),
            vec![("comp", true), ("comp", true)],
            "only composite queue tasks should be canceled on terminate"
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(composite, WORK, 0, raw_rec, Some(comp_cb)),
            E_ABORT
        );
        assert!(!XTaskQueueDispatch(composite, WORK, 0));

        assert!(XTaskQueueDispatch(base, WORK, 0));
        assert!(XTaskQueueDispatch(base, WORK, 0));
        assert!(!XTaskQueueDispatch(base, WORK, 0));
        assert_eq!(
            *lock(&rec.events),
            vec![("comp", true), ("comp", true), ("base", false), ("base", false)]
        );

        XTaskQueueCloseHandle(composite);
        XTaskQueueCloseHandle(base);

        struct SerCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            done_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            events: Mutex<Vec<(&'static str, bool)>>,
        }
        extern "system" fn ser_blocker(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<SerCtx>() };
            if let Some(tx) = lock(&ctx.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&ctx.release_rx).take() {
                let _ = rx.recv();
            }
            lock(&ctx.events).push(("base_first", canceled));
        }
        extern "system" fn ser_comp(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<SerCtx>() };
            lock(&ctx.events).push(("comp_queued", canceled));
        }
        extern "system" fn ser_base_second(ctx: *mut c_void, canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<SerCtx>() };
            lock(&ctx.events).push(("base_second", canceled));
            if let Some(tx) = lock(&ctx.done_tx).take() {
                let _ = tx.send(());
            }
        }

        let mut ser_base = std::ptr::null();
        assert_eq!(XTaskQueueCreate(2, 2, &mut ser_base), S_OK);
        let mut ser_w = std::ptr::null();
        let mut ser_c = std::ptr::null();
        assert_eq!(XTaskQueueGetPort(ser_base, WORK, &mut ser_w), S_OK);
        assert_eq!(XTaskQueueGetPort(ser_base, COMPLETION, &mut ser_c), S_OK);
        let mut ser_comp_q = std::ptr::null();
        assert_eq!(XTaskQueueCreateComposite(ser_w, ser_c, &mut ser_comp_q), S_OK);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let ser_ctx = Box::new(SerCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            done_tx: Mutex::new(Some(done_tx)),
            events: Mutex::new(Vec::new()),
        });
        let raw_ser = (&*ser_ctx as *const SerCtx).cast_mut().cast();

        assert_eq!(XTaskQueueSubmitDelayedCallback(ser_base, WORK, 0, raw_ser, Some(ser_blocker)), S_OK);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        assert_eq!(XTaskQueueSubmitDelayedCallback(ser_comp_q, WORK, 0, raw_ser, Some(ser_comp)), S_OK);
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(ser_base, WORK, 0, raw_ser, Some(ser_base_second)),
            S_OK
        );

        assert_eq!(XTaskQueueTerminate(ser_comp_q, true, std::ptr::null_mut(), None), S_OK);
        assert_eq!(*lock(&ser_ctx.events), vec![("comp_queued", true)]);

        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            *lock(&ser_ctx.events),
            vec![("comp_queued", true), ("base_first", false), ("base_second", false)]
        );

        XTaskQueueCloseHandle(ser_comp_q);
        XTaskQueueCloseHandle(ser_base);
    }

    #[test]
    fn closing_last_handle_with_queued_work_does_not_leak_queue() {
        extern "system" fn noop_cb(_ctx: *mut c_void, _canceled: bool) {}

        let q = Queue::new([Port::new(Mode::Manual), Port::new(Mode::Manual)]);
        let weak_q = Arc::downgrade(&q);
        let weak_port = Arc::downgrade(&q.ports[WORK as usize]);
        let weak_acc = Arc::downgrade(&q.accounting);
        let handle = Arc::into_raw(q);

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(handle, WORK, 0, std::ptr::null_mut(), Some(noop_cb)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(handle, WORK, 0, std::ptr::null_mut(), Some(noop_cb)),
            S_OK
        );
        XTaskQueueCloseHandle(handle);

        assert!(
            weak_q.upgrade().is_none(),
            "closing the last handle with queued manual tasks must not leak Queue"
        );
        assert!(
            weak_port.upgrade().is_none(),
            "closing the last handle with queued manual tasks must not leak Port"
        );
        assert!(
            weak_acc.upgrade().is_none(),
            "closing the last handle with queued manual tasks must not leak QueueAccounting"
        );

        struct SerCloseCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            second_done_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        }
        extern "system" fn ser_block(ctx: *mut c_void, _canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<SerCloseCtx>() };
            if let Some(tx) = lock(&ctx.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&ctx.release_rx).take() {
                let _ = rx.recv();
            }
        }
        extern "system" fn ser_second(ctx: *mut c_void, _canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<SerCloseCtx>() };
            if let Some(tx) = lock(&ctx.second_done_tx).take() {
                let _ = tx.send(());
            }
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (second_done_tx, second_done_rx) = std::sync::mpsc::channel();
        let ser_ctx = Box::new(SerCloseCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            second_done_tx: Mutex::new(Some(second_done_tx)),
        });
        let raw_ser = (&*ser_ctx as *const SerCloseCtx).cast_mut().cast();

        let ser_q = Queue::new([Port::new(Mode::Serialized), Port::new(Mode::Manual)]);
        let weak_ser_q = Arc::downgrade(&ser_q);
        let weak_ser_acc = Arc::downgrade(&ser_q.accounting);
        let ser_handle = Arc::into_raw(ser_q);

        assert_eq!(XTaskQueueSubmitDelayedCallback(ser_handle, WORK, 0, raw_ser, Some(ser_block)), S_OK);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(XTaskQueueSubmitDelayedCallback(ser_handle, WORK, 0, raw_ser, Some(ser_second)), S_OK);

        XTaskQueueCloseHandle(ser_handle);
        assert!(
            weak_ser_q.upgrade().is_none(),
            "closing the last handle with queued serialized tasks must free Queue immediately"
        );

        release_tx.send(()).unwrap();
        second_done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while weak_ser_acc.upgrade().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            weak_ser_acc.upgrade().is_none(),
            "QueueAccounting must drop once the serialized worker finishes queued tasks"
        );
    }

    #[test]
    fn terminate_wait_false_then_close_still_runs_callback_and_frees_state() {
        struct CloseAfterTermCtx {
            entered_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            term_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        }
        extern "system" fn in_flight(ctx: *mut c_void, _canceled: bool) {
            let ctx = unsafe { &*ctx.cast::<CloseAfterTermCtx>() };
            if let Some(tx) = lock(&ctx.entered_tx).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&ctx.release_rx).take() {
                let _ = rx.recv();
            }
        }
        extern "system" fn term_cb(ctx: *mut c_void) {
            let ctx = unsafe { &*ctx.cast::<CloseAfterTermCtx>() };
            if let Some(tx) = lock(&ctx.term_tx).take() {
                let _ = tx.send(());
            }
        }

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (term_tx, term_rx) = std::sync::mpsc::channel();
        let ctx = Box::new(CloseAfterTermCtx {
            entered_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
            term_tx: Mutex::new(Some(term_tx)),
        });
        let raw_ctx = (&*ctx as *const CloseAfterTermCtx).cast_mut().cast();

        let q = Queue::new([Port::new(Mode::ThreadPool), Port::new(Mode::ThreadPool)]);
        let weak_q = Arc::downgrade(&q);
        let weak_acc = Arc::downgrade(&q.accounting);
        let handle = Arc::into_raw(q);

        assert_eq!(XTaskQueueSubmitDelayedCallback(handle, WORK, 0, raw_ctx, Some(in_flight)), S_OK);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        assert_eq!(XTaskQueueTerminate(handle, false, raw_ctx, Some(term_cb)), S_OK);
        XTaskQueueCloseHandle(handle);
        assert!(
            weak_q.upgrade().is_none(),
            "Queue must drop immediately when closed after wait=false terminate"
        );

        release_tx.send(()).unwrap();
        term_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while weak_acc.upgrade().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            weak_acc.upgrade().is_none(),
            "QueueAccounting must drop once the async termination callback finishes"
        );
    }

    #[test]
    fn get_status_wait_never_returns_e_pending_during_cleanup_window_and_allows_reuse() {
        struct CleanupGate {
            in_cleanup_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            saw_status_in_cleanup: AtomicUsize,
        }
        extern "system" fn gated_provider(op: u32, data: *const ProviderData) -> HRESULT {
            let data = unsafe { &*data };
            if op == OP_CLEANUP {
                let gate = unsafe { &*data.context.cast::<CleanupGate>() };
                let st = XAsyncGetStatus(data.block, false);
                gate.saw_status_in_cleanup.store(st as u32 as usize, Ordering::Release);
                XAsyncComplete(data.block, E_INVALIDARG, 0);
                if let Some(tx) = lock(&gate.in_cleanup_tx).take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = lock(&gate.release_rx).take() {
                    let _ = rx.recv();
                }
            }
            S_OK
        }
        extern "system" fn noop_provider(_op: u32, _data: *const ProviderData) -> HRESULT {
            S_OK
        }

        let q = manual_queue();
        for terminal in [S_OK, E_ABORT] {
            let mut block = Box::new(AsyncBlock {
                queue: q,
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            });
            let (in_cleanup_tx, in_cleanup_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let gate = Box::new(CleanupGate {
                in_cleanup_tx: Mutex::new(Some(in_cleanup_tx)),
                release_rx: Mutex::new(Some(release_rx)),
                saw_status_in_cleanup: AtomicUsize::new(0),
            });
            let raw_gate = (&*gate as *const CleanupGate).cast_mut().cast();

            assert_eq!(
                XAsyncBegin(&mut *block, raw_gate, std::ptr::null(), std::ptr::null(), Some(gated_provider)),
                S_OK
            );

            let block_addr = (&mut *block as *mut AsyncBlock) as usize;
            let completer = std::thread::spawn(move || {
                XAsyncComplete(block_addr as *mut AsyncBlock, terminal, 0);
            });
            in_cleanup_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                gate.saw_status_in_cleanup.load(Ordering::Acquire) as u32 as i32,
                E_PENDING,
                "status must stay E_PENDING while OP_CLEANUP runs"
            );
            assert_eq!(XAsyncGetStatus(&mut *block, false), E_PENDING);

            let (waiter_tx, waiter_rx) = std::sync::mpsc::channel();
            let waiter = std::thread::spawn(move || {
                let hr = XAsyncGetStatus(block_addr as *mut AsyncBlock, true);
                let _ = waiter_tx.send(hr);
            });
            assert!(
                waiter_rx.recv_timeout(Duration::from_millis(50)).is_err(),
                "XAsyncGetStatus(wait=true) must block during OP_CLEANUP instead of returning E_PENDING"
            );

            release_tx.send(()).unwrap();
            let got = waiter_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(got, terminal, "wait=true must observe exact terminal status");
            waiter.join().unwrap();
            completer.join().unwrap();

            assert_eq!(
                XAsyncBegin(&mut *block, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), Some(noop_provider)),
                S_OK
            );
            XAsyncComplete(&mut *block, S_OK, 0);
            assert_eq!(XAsyncGetStatus(&mut *block, true), S_OK);
        }
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn get_status_wait_concurrent_stress_never_returns_e_pending() {
        extern "system" fn noop_provider(_op: u32, _data: *const ProviderData) -> HRESULT {
            S_OK
        }

        let q = manual_queue();
        for round in 0..128usize {
            let terminal = if round % 2 == 0 { S_OK } else { E_ABORT };
            let mut block = Box::new(AsyncBlock {
                queue: q,
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            });
            assert_eq!(
                XAsyncBegin(&mut *block, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), Some(noop_provider)),
                S_OK
            );

            let block_addr = (&mut *block as *mut AsyncBlock) as usize;
            let barrier = Arc::new(Barrier::new(2));
            let b1 = Arc::clone(&barrier);
            let completer = std::thread::spawn(move || {
                b1.wait();
                XAsyncComplete(block_addr as *mut AsyncBlock, terminal, 0);
            });
            barrier.wait();
            let hr = XAsyncGetStatus(&mut *block, true);
            completer.join().unwrap();
            assert_eq!(hr, terminal, "round {round}: wait=true must never return E_PENDING");
        }
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn pool_worker_cap_is_bounded_for_small_machines() {
        assert_eq!(pool_worker_cap(1), 2);
        assert_eq!(pool_worker_cap(4), 4);
        assert_eq!(pool_worker_cap(6), 6);
        assert_eq!(pool_worker_cap(8), 8);
        assert_eq!(pool_worker_cap(64), 8);
    }

    #[test]
    fn pooled_timer_delivers_a_delayed_callback() {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        static LAST_CANCELED: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn cb(_ctx: *mut c_void, canceled: bool) {
            LAST_CANCELED.store(usize::from(canceled), Ordering::SeqCst);
            RUNS.fetch_add(1, Ordering::SeqCst);
        }
        RUNS.store(0, Ordering::SeqCst);
        let q = Queue::new([Port::new(Mode::Manual), Port::new(Mode::Manual)]);
        let handle = Arc::into_raw(Arc::clone(&q));
        assert_eq!(
            q.submit_with(WORK, 10, Task::new(std::ptr::null_mut(), cb), true),
            S_OK
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut dispatched = false;
        while Instant::now() < deadline {
            if XTaskQueueDispatch(handle, WORK, 10) {
                dispatched = true;
                break;
            }
        }
        assert!(dispatched, "delayed callback must reach the manual work port");
        assert_eq!(RUNS.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_CANCELED.load(Ordering::SeqCst), 0);
        XTaskQueueCloseHandle(handle);
    }

    #[test]
    fn pooled_timer_drain_cancels_a_pending_delayed_callback() {
        static LAST_CANCELED: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn cb(_ctx: *mut c_void, canceled: bool) {
            LAST_CANCELED.store(usize::from(canceled), Ordering::SeqCst);
        }
        LAST_CANCELED.store(0, Ordering::SeqCst);
        let q = Queue::new([Port::new(Mode::Manual), Port::new(Mode::Manual)]);
        assert_eq!(
            q.submit_with(WORK, 60_000, Task::new(std::ptr::null_mut(), cb), true),
            S_OK
        );
        q.accounting.terminated.store(true, Ordering::Release);
        let pending = q.drain_pending_tasks_with(true);
        assert_eq!(pending.len(), 1, "the delayed item must be drained from the timer");
        assert_eq!(LAST_CANCELED.load(Ordering::SeqCst), 0);
        for task in pending {
            task.run(true);
        }
        assert_eq!(LAST_CANCELED.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn tied_work_runs_once_for_its_own_call() {
        static WORK_RUNS: AtomicUsize = AtomicUsize::new(0);
        WORK_RUNS.store(0, Ordering::SeqCst);
        extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
            let data = unsafe { &*data };
            match op {
                OP_BEGIN => schedule_with(data.block, 0, true),
                OP_DO_WORK => {
                    WORK_RUNS.fetch_add(1, Ordering::SeqCst);
                    S_OK
                }
                _ => S_OK,
            }
        }
        let q = manual_queue();
        let mut block = Box::new(AsyncBlock {
            queue: q,
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        });
        assert_eq!(
            XAsyncBegin(&mut *block, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), Some(provider)),
            S_OK
        );
        assert_eq!(WORK_RUNS.load(Ordering::SeqCst), 0);
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert_eq!(WORK_RUNS.load(Ordering::SeqCst), 1);
        assert_eq!(XAsyncGetStatus(&mut *block, false), S_OK);
        assert!(call(&mut *block).is_none(), "completed zero-size call is released");
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn tied_work_from_a_canceled_call_does_not_touch_the_next_call() {
        static FIRST_WORK: AtomicUsize = AtomicUsize::new(0);
        static SECOND_WORK: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn first(op: u32, data: *const ProviderData) -> HRESULT {
            let data = unsafe { &*data };
            match op {
                OP_BEGIN => schedule_with(data.block, 0, true),
                OP_DO_WORK => {
                    FIRST_WORK.fetch_add(1, Ordering::SeqCst);
                    S_OK
                }
                _ => S_OK,
            }
        }
        extern "system" fn second(op: u32, _: *const ProviderData) -> HRESULT {
            if op == OP_DO_WORK {
                SECOND_WORK.fetch_add(1, Ordering::SeqCst);
            }
            S_OK
        }

        for terminate in [false, true] {
            FIRST_WORK.store(0, Ordering::SeqCst);
            SECOND_WORK.store(0, Ordering::SeqCst);
            let q = manual_queue();
            let block = Box::into_raw(Box::new(AsyncBlock {
                queue: q,
                context: std::ptr::null_mut(),
                callback: None,
                internal: [0; 4],
            }));
            assert_eq!(
                XAsyncBegin(block, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), Some(first)),
                S_OK
            );
            XAsyncCancel(block);
            assert_eq!(XAsyncGetStatus(block, false), E_ABORT);
            assert_eq!(
                XAsyncBegin(block, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), Some(second)),
                S_OK
            );
            if terminate {
                assert_eq!(XTaskQueueTerminate(q, true, std::ptr::null_mut(), None), S_OK);
            } else {
                assert!(XTaskQueueDispatch(q, WORK, 0));
            }
            assert_eq!(FIRST_WORK.load(Ordering::SeqCst), 0, "stale work must not run");
            assert_eq!(SECOND_WORK.load(Ordering::SeqCst), 0, "new call's DoWork must not run");
            assert_eq!(
                XAsyncGetStatus(block, false),
                E_PENDING,
                "terminate={terminate}: the new call must stay pending"
            );
            XAsyncComplete(block, S_OK, 0);
            assert_eq!(XAsyncGetStatus(block, false), S_OK);
            drop(unsafe { Box::from_raw(block) });
            XTaskQueueCloseHandle(q);
        }
    }
}
