#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, with_spare,
};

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

thread_local! {
    static RUNNING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone)]
struct Task {
    context: usize,
    callback: usize,
    queue: Weak<Queue>,
}

impl Task {
    fn new(context: *mut c_void, callback: Callback) -> Task {
        Task {
            context: context as usize,
            callback: callback as usize,
            queue: Weak::new(),
        }
    }

    fn run(self, canceled: bool) {
        let callback: Callback = unsafe { std::mem::transmute(self.callback) };
        RUNNING.with_borrow_mut(|r| r.push(self.queue.as_ptr() as usize));
        callback(self.context as *mut c_void, canceled);
        RUNNING.with_borrow_mut(|r| r.pop());
        if let Some(queue) = self.queue.upgrade() {
            queue.ran();
        }
    }

    fn of(&self, queue: &Arc<Queue>) -> bool {
        std::ptr::eq(self.queue.as_ptr(), Arc::as_ptr(queue))
    }
}

struct Port {
    mode: Mode,
    tasks: Mutex<VecDeque<Task>>,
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
                loop {
                    match worker.take(1000, || false) {
                        Some(task) => task.run(false),
                        None if Arc::strong_count(&worker) == 1 => break,
                        None => {}
                    }
                }
            });
        }
        port
    }

    fn submit(&self, task: Task) {
        match self.mode {
            Mode::Immediate => task.run(false),
            Mode::ThreadPool => POOL.submit(Pooled::Task(task)),
            Mode::Manual | Mode::Serialized => {
                lock(&self.tasks).push_back(task);
                self.ready.notify_one();
            }
        }
    }

    fn take(&self, timeout_ms: u32, ended: impl Fn() -> bool) -> Option<Task> {
        let waiting = |t: &mut VecDeque<Task>| t.is_empty() && !ended();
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
        tasks.pop_front()
    }
}

type Job = Box<dyn FnOnce() + Send>;

enum Pooled {
    Task(Task),
    Job(Job),
}

impl Pooled {
    fn run(self) {
        match self {
            Pooled::Task(task) => task.run(false),
            Pooled::Job(job) => job(),
        }
    }
}

const IDLE_EXIT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(30)
};

const STALL: Duration = Duration::from_millis(50);

struct Pool {
    state: Mutex<PoolState>,
    ready: Condvar,
    cap: usize,
}

struct PoolState {
    tasks: VecDeque<Pooled>,
    idle: usize,
    workers: usize,
    taken: u64,
    watching: bool,
}

static POOL: Pool = Pool::new(0);

impl Pool {
    const fn new(cap: usize) -> Pool {
        Pool {
            state: Mutex::new(PoolState {
                tasks: VecDeque::new(),
                idle: 0,
                workers: 0,
                taken: 0,
                watching: false,
            }),
            ready: Condvar::new(),
            cap,
        }
    }

    fn cap(&self) -> usize {
        static CORES: LazyLock<usize> =
            LazyLock::new(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
        if self.cap > 0 {
            self.cap
        } else {
            (*CORES * 2).max(4)
        }
    }

    fn submit(&'static self, work: Pooled) {
        let mut state = lock(&self.state);
        state.tasks.push_back(work);
        if state.tasks.len() <= state.idle {
            self.ready.notify_one();
        } else if state.workers < self.cap() {
            self.start(&mut state);
        } else {
            self.watch(&mut state);
        }
    }

    fn start(&'static self, state: &mut PoolState) {
        state.workers += 1;
        std::thread::spawn(move || self.work());
    }

    fn watch(&'static self, state: &mut PoolState) {
        if !state.watching {
            state.watching = true;
            let seen = state.taken;
            TIMER.after(STALL, Box::new(move || self.check(seen)));
        }
    }

    fn check(&'static self, seen: u64) {
        let mut state = lock(&self.state);
        state.watching = false;
        if state.tasks.len() <= state.idle {
            return;
        }
        if state.taken == seen {
            self.start(&mut state);
        }
        self.watch(&mut state);
    }

    fn work(&self) {
        let mut state = lock(&self.state);
        loop {
            while state.tasks.is_empty() {
                state.idle += 1;
                let (guard, wait) = self
                    .ready
                    .wait_timeout(state, IDLE_EXIT)
                    .unwrap_or_else(|e| e.into_inner());
                state = guard;
                state.idle -= 1;
                if wait.timed_out() && state.tasks.is_empty() {
                    state.workers -= 1;
                    return;
                }
            }
            let work = state.tasks.pop_front();
            state.taken += 1;
            drop(state);
            if let Some(work) = work {
                work.run();
            }
            state = lock(&self.state);
        }
    }

    fn take_tasks(&self, queue: &Arc<Queue>) -> VecDeque<Task> {
        let mut state = lock(&self.state);
        let (ours, others) = std::mem::take(&mut state.tasks)
            .into_iter()
            .partition::<VecDeque<_>, _>(|w| matches!(w, Pooled::Task(t) if t.of(queue)));
        state.tasks = others;
        ours.into_iter()
            .filter_map(|w| match w {
                Pooled::Task(task) => Some(task),
                Pooled::Job(_) => None,
            })
            .collect()
    }
}

type Due = BTreeMap<(Instant, u64), Job>;

struct Timer {
    state: Mutex<(Due, bool)>,
    ready: Condvar,
}

static TIMER: Timer = Timer {
    state: Mutex::new((BTreeMap::new(), false)),
    ready: Condvar::new(),
};

impl Timer {
    fn after(&'static self, delay: Duration, job: Job) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = Instant::now();
        let due = now.checked_add(delay).unwrap_or(now);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut state = lock(&self.state);
        state.0.insert((due, id), job);
        if state.1 {
            self.ready.notify_one();
        } else {
            state.1 = true;
            std::thread::spawn(move || self.run());
        }
    }

    fn run(&self) {
        let mut state = lock(&self.state);
        loop {
            let now = Instant::now();
            state = match state.0.first_key_value().map(|(&(due, _), _)| due) {
                None => self.ready.wait(state).unwrap_or_else(|e| e.into_inner()),
                Some(due) if due > now => {
                    self.ready
                        .wait_timeout(state, due - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                Some(_) => {
                    let job = state.0.pop_first().map(|(_, job)| job);
                    drop(state);
                    if let Some(job) = job {
                        job();
                    }
                    lock(&self.state)
                }
            };
        }
    }
}

struct Monitor {
    token: u64,
    context: usize,
    callback: usize,
    removed: bool,
    running: Vec<std::thread::ThreadId>,
}

#[derive(Default)]
struct Monitors {
    entries: Mutex<Vec<Monitor>>,
    done: Condvar,
}

impl Monitors {
    fn register(&self, token: u64, context: usize, callback: usize) {
        lock(&self.entries).push(Monitor {
            token,
            context,
            callback,
            removed: false,
            running: Vec::new(),
        });
    }

    fn notify(&self, queue: *const Queue, port: u32) {
        let tokens: Vec<u64> = {
            let entries = lock(&self.entries);
            if entries.is_empty() {
                return;
            }
            entries
                .iter()
                .filter(|m| !m.removed)
                .map(|m| m.token)
                .collect()
        };
        let me = std::thread::current().id();
        for token in tokens {
            let invocation = {
                let mut entries = lock(&self.entries);
                entries
                    .iter_mut()
                    .find(|m| m.token == token && !m.removed)
                    .map(|m| {
                        m.running.push(me);
                        (m.context, m.callback)
                    })
            };
            let Some((context, callback)) = invocation else {
                continue;
            };
            struct Active<'a> {
                monitors: &'a Monitors,
                token: u64,
                thread: std::thread::ThreadId,
            }
            impl Drop for Active<'_> {
                fn drop(&mut self) {
                    let mut entries = lock(&self.monitors.entries);
                    if let Some(pos) = entries.iter().position(|m| m.token == self.token) {
                        let entry = &mut entries[pos];
                        if let Some(i) = entry.running.iter().position(|&t| t == self.thread) {
                            entry.running.swap_remove(i);
                        }
                        if entry.removed && entry.running.is_empty() {
                            entries.remove(pos);
                            self.monitors.done.notify_all();
                        }
                    }
                }
            }
            let _active = Active {
                monitors: self,
                token,
                thread: me,
            };
            let callback: MonitorCallback = unsafe { std::mem::transmute(callback) };
            callback(context as *mut c_void, queue, port);
        }
    }

    fn unregister(&self, token: u64) {
        let me = std::thread::current().id();
        let mut entries = lock(&self.entries);
        let Some(pos) = entries.iter().position(|m| m.token == token) else {
            return;
        };
        entries[pos].removed = true;
        if entries[pos].running.is_empty() {
            entries.remove(pos);
            return;
        }
        if entries[pos].running.contains(&me) {
            return;
        }
        drop(
            self.done
                .wait_while(entries, |entries| entries.iter().any(|m| m.token == token))
                .unwrap_or_else(|e| e.into_inner()),
        );
    }
}

pub struct Queue {
    ports: [Arc<Port>; 2],
    monitors: Monitors,
    terminated: AtomicBool,
    delayed: Mutex<BTreeMap<u64, Task>>,
    running: Mutex<(usize, Option<(usize, usize)>)>,
    idle: Condvar,
}

impl Queue {
    fn new(ports: [Arc<Port>; 2]) -> Arc<Queue> {
        Arc::new(Queue {
            ports,
            monitors: Monitors::default(),
            terminated: AtomicBool::new(false),
            delayed: Mutex::default(),
            running: Mutex::default(),
            idle: Condvar::new(),
        })
    }

    fn submit(self: &Arc<Self>, port: u32, delay_ms: u32, mut task: Task) -> HRESULT {
        static NEXT_DELAYED: AtomicU64 = AtomicU64::new(0);
        if port > COMPLETION {
            return E_INVALIDARG;
        }
        if self.terminated.load(Ordering::Acquire) {
            return E_ABORT;
        }
        task.queue = Arc::downgrade(self);
        if delay_ms == 0 {
            return self.deliver(port, task, false);
        }
        let id = NEXT_DELAYED.fetch_add(1, Ordering::Relaxed);
        {
            let mut delayed = lock(&self.delayed);
            if self.terminated.load(Ordering::Acquire) {
                return E_ABORT;
            }
            lock(&self.running).0 += 1;
            delayed.insert(id, task);
        }
        let queue = self.clone();
        let delay = Duration::from_millis(delay_ms.into());
        TIMER.after(
            delay,
            Box::new(move || {
                POOL.submit(Pooled::Job(Box::new(move || {
                    let task = lock(&queue.delayed).remove(&id);
                    if let Some(task) = task {
                        queue.deliver(port, task, true);
                    }
                })));
            }),
        );
        S_OK
    }

    fn deliver(self: &Arc<Self>, port: u32, task: Task, counted: bool) -> HRESULT {
        let target = &self.ports[port as usize];
        let inline = {
            let mut running = lock(&self.running);
            if self.terminated.load(Ordering::Acquire) {
                drop(running);
                if counted {
                    task.run(true);
                }
                return E_ABORT;
            }
            running.0 += usize::from(!counted);
            if target.mode == Mode::Immediate {
                Some(task)
            } else {
                target.submit(task);
                None
            }
        };
        if let Some(task) = inline {
            target.submit(task);
        }
        self.monitors.notify(Arc::as_ptr(self), port);
        S_OK
    }

    fn ran(&self) {
        let terminated = {
            let mut running = lock(&self.running);
            running.0 -= 1;
            self.idle.notify_all();
            if running.0 > 0 {
                return;
            }
            running.1.take()
        };
        if let Some((context, callback)) = terminated {
            let callback: TerminatedCallback = unsafe { std::mem::transmute(callback) };
            callback(context as *mut c_void);
        }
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
    if port.mode != Mode::Manual {
        return false;
    }
    match port.take(timeout_ms, || queue.terminated.load(Ordering::Acquire)) {
        Some(task) => {
            task.run(false);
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

fn take_tasks(tasks: &mut VecDeque<Task>, queue: &Arc<Queue>) -> VecDeque<Task> {
    let (ours, others) = std::mem::take(tasks).into_iter().partition(|t| t.of(queue));
    *tasks = others;
    ours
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
    {
        let _running = lock(&queue.running);
        queue.terminated.store(true, Ordering::Release);
    }
    let mut pending = Vec::new();
    for port in &queue.ports {
        pending.extend(take_tasks(&mut lock(&port.tasks), &queue));
        port.ready.notify_all();
    }
    pending.extend(POOL.take_tasks(&queue));
    pending.extend(std::mem::take(&mut *lock(&queue.delayed)).into_values());
    for task in pending {
        task.run(true);
    }
    let me = Arc::as_ptr(&queue) as usize;
    let own = RUNNING.with_borrow(|r| r.iter().filter(|&&q| q == me).count());
    let mut running = lock(&queue.running);
    if wait {
        running = queue.idle.wait_while(running, |r| r.0 > own).unwrap_or_else(|e| e.into_inner());
        drop(running);
        if let Some(callback) = callback {
            callback(context);
        }
        return S_OK;
    }
    if running.0 > 0 {
        running.1 = callback.map(|callback| (context as usize, callback as usize));
    } else if let Some(callback) = callback {
        drop(running);
        callback(context);
    }
    S_OK
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[cfg(windows)]
struct Waiter {
    queue: Arc<Queue>,
    port: u32,
    context: usize,
    callback: Callback,
}

#[cfg(windows)]
static WAITERS: LazyLock<Mutex<HashMap<u64, (usize, usize)>>> = LazyLock::new(Default::default);

#[cfg(windows)]
unsafe extern "system" fn waiter_signaled(waiter: *mut c_void, _timed_out: bool) {
    let w = unsafe { &*waiter.cast::<Waiter>() };
    let hr = w
        .queue
        .submit(w.port, 0, Task::new(w.context as *mut c_void, w.callback));
    if hr < 0 {
        tracing::warn!(
            hr = format_args!("{:#010x}", hr as u32),
            "a signaled waiter's callback was refused"
        );
    }
}

pub fn XTaskQueueRegisterWaiter(
    handle: *const Queue,
    port: u32,
    wait_on: *mut c_void,
    context: *mut c_void,
    callback: Option<Callback>,
    token: *mut u64,
) -> HRESULT {
    let (Some(queue), Some(callback)) = (queue(handle), callback) else {
        return E_INVALIDARG;
    };
    if token.is_null() || wait_on.is_null() || port > COMPLETION {
        return E_INVALIDARG;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            INFINITE, RegisterWaitForSingleObject, WT_EXECUTEONLYONCE,
        };
        let waiter = Box::into_raw(Box::new(Waiter {
            queue,
            port,
            context: context as usize,
            callback,
        }));
        let mut wait = std::ptr::null_mut();
        let ok = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                wait_on,
                Some(waiter_signaled),
                waiter.cast(),
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        };
        if ok == 0 {
            drop(unsafe { Box::from_raw(waiter) });
            return E_INVALIDARG;
        }
        let id = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        lock(&WAITERS).insert(id, (wait as usize, waiter as usize));
        unsafe { token.write(id) };
        S_OK
    }
    #[cfg(not(windows))]
    {
        let _ = (queue, context, callback);
        E_NOTIMPL
    }
}

pub fn XTaskQueueUnregisterWaiter(_handle: *const Queue, token: u64) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Threading::UnregisterWaitEx;
        let Some((wait, waiter)) = lock(&WAITERS).remove(&token) else {
            return;
        };
        unsafe {
            UnregisterWaitEx(wait as *mut c_void, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(waiter as *mut Waiter));
        }
    }
    #[cfg(not(windows))]
    let _ = token;
}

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
    unsafe { token.write(id) };
    queue
        .monitors
        .register(id, context as usize, callback as usize);
    S_OK
}

pub fn XTaskQueueUnregisterMonitor(handle: *const Queue, token: u64) {
    if let Some(queue) = queue(handle) {
        queue.monitors.unregister(token);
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

struct Call {
    provider: Provider,
    context: usize,
    identity: usize,
    done: Mutex<Option<HRESULT>>,
    finished: Condvar,
    busy: Mutex<(usize, bool)>,
    logged: u64,
}

impl Call {
    fn run(
        &self,
        op: u32,
        block: *mut AsyncBlock,
        size: usize,
        buffer: *mut c_void,
    ) -> Option<HRESULT> {
        {
            let mut busy = lock(&self.busy);
            if busy.1 {
                return None;
            }
            busy.0 += 1;
        }
        let hr = self.provider(op, block, size, buffer);
        let last = {
            let mut busy = lock(&self.busy);
            busy.0 -= 1;
            busy.0 == 0 && busy.1
        };
        if last {
            self.provider(OP_CLEANUP, block, 0, std::ptr::null_mut());
        }
        Some(hr)
    }

    fn cleanup(&self, block: *mut AsyncBlock) {
        let now = {
            let mut busy = lock(&self.busy);
            if busy.1 {
                return;
            }
            busy.1 = true;
            busy.0 == 0
        };
        if now {
            self.provider(OP_CLEANUP, block, 0, std::ptr::null_mut());
        }
    }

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

fn pending_call(block: *mut AsyncBlock) -> Option<Arc<Call>> {
    call(block).filter(|call| lock(&call.done).is_none())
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

fn zeroed(block: *mut AsyncBlock) -> bool {
    unsafe { std::ptr::addr_of!((*block).internal).read_volatile() == [0; 4] }
}

fn release(block: *mut AsyncBlock) {
    let removed = lock(&CALLS).remove(&(block as usize));
    if let Some(call) = removed {
        call.cleanup(block);
    }
}

pub fn XAsyncBegin(
    block: *mut AsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    identity_name: *const u8,
    provider: Option<Provider>,
) -> HRESULT {
    let Some(provider) = provider else {
        return E_INVALIDARG;
    };
    if block.is_null() {
        return E_INVALIDARG;
    }
    if let Some(left) = call(block) {
        let over = lock(&left.done).is_some();
        if !(over && zeroed(block)) {
            return E_INVALIDARG;
        }
        release(block);
    }
    let (status, size) = words(block);
    status.store(E_PENDING as u32 as usize, Ordering::Release);
    size.store(0, Ordering::Release);
    let call = Arc::new(Call {
        provider,
        context: context as usize,
        identity: identity as usize,
        done: Mutex::new(None),
        finished: Condvar::new(),
        busy: Mutex::default(),
        logged: log::begun(block, identity, identity_name, provider),
    });
    lock(&CALLS).insert(block as usize, call.clone());
    let hr = call.run(OP_BEGIN, block, 0, std::ptr::null_mut());
    if let Some(hr) = hr.filter(|hr| *hr < 0) {
        complete_call(&call, block, hr, 0);
    }
    S_OK
}

pub fn XAsyncSchedule(block: *mut AsyncBlock, delay_ms: u32) -> HRESULT {
    struct Work {
        call: Arc<Call>,
        block: *mut AsyncBlock,
    }
    extern "system" fn work(context: *mut c_void, canceled: bool) {
        let Work { call, block } = *unsafe { Box::from_raw(context.cast::<Work>()) };
        if !pending_call(block).is_some_and(|current| Arc::ptr_eq(&call, &current)) {
            return;
        }
        let hr = if canceled {
            E_ABORT
        } else {
            match call.run(OP_DO_WORK, block, 0, std::ptr::null_mut()) {
                Some(hr) => hr,
                None => return,
            }
        };
        complete_call(&call, block, hr, 0);
    }
    if block.is_null() {
        return E_INVALIDARG;
    }
    let Some(call) = pending_call(block) else {
        return E_INVALIDARG;
    };
    let handle = unsafe { (*block).queue };
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    let context = Box::into_raw(Box::new(Work { call, block }));
    let hr = queue.submit(WORK, delay_ms, Task::new(context.cast(), work));
    if hr < 0 {
        drop(unsafe { Box::from_raw(context) });
    }
    hr
}

pub fn XAsyncComplete(block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    if let Some(call) = call(block) {
        complete_call(&call, block, result, required_size);
    }
}

fn complete_call(call: &Call, block: *mut AsyncBlock, result: HRESULT, required_size: usize) {
    extern "system" fn complete(block: *mut c_void, _canceled: bool) {
        let block = block.cast::<AsyncBlock>();
        let logged = log::routine_runs(block);
        if let Some(routine) = unsafe { (*block).callback } {
            routine(block);
        }
        log::routine_ran(logged);
    }
    if result == E_PENDING {
        return;
    }
    let publish = || {
        let (status, size) = words(block);
        size.store(required_size, Ordering::Release);
        status.store(result as u32 as usize, Ordering::Release);
    };
    let mut done = lock(&call.done);
    if done.is_some() {
        return;
    }
    let (handle, routine) = unsafe { ((*block).queue, (*block).callback) };
    if result < 0 || required_size == 0 {
        *done = Some(result);
        drop(done);
        call.cleanup(block);
        let mut calls = lock(&CALLS);
        if calls.get(&(block as usize)).is_some_and(|c| std::ptr::eq(&**c, call)) {
            publish();
            calls.remove(&(block as usize));
        }
    } else {
        publish();
        *done = Some(result);
        drop(done);
    }
    call.finished.notify_all();
    log::completed(call.logged, block, handle, result, routine.is_some());
    if routine.is_some() {
        let task = Task::new(block.cast(), complete);
        match queue(handle) {
            Some(queue) if queue.submit(COMPLETION, 0, task.clone()) == S_OK => {}
            _ => task.run(true),
        }
    }
}

pub fn XAsyncGetStatus(block: *mut AsyncBlock, wait: bool) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    if wait && let Some(call) = call(block) {
        let mut done = lock(&call.done);
        #[cfg(test)]
        tests::resume_cleanup_if_waiting();
        loop {
            if let Some(result) = *done {
                return result;
            }
            done = call.finished.wait(done).unwrap_or_else(|e| e.into_inner());
        }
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
        if lock(&call.done).is_some() {
            return;
        }
        call.run(OP_CANCEL, block, 0, std::ptr::null_mut());
        complete_call(&call, block, E_ABORT, 0);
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
    let Some(call) = call(block) else {
        return E_ILLEGAL_METHOD_CALL;
    };
    if call.identity != identity as usize {
        return E_INVALIDARG;
    }
    if buffer_size < size || buffer.is_null() {
        return E_NOT_SUFFICIENT_BUFFER;
    }
    let Some(hr) = call.run(OP_GET_RESULT, block, buffer_size, buffer) else {
        return E_ILLEGAL_METHOD_CALL;
    };
    if !used.is_null() {
        unsafe { used.write(size) };
    }
    release(block);
    hr
}

pub fn finished(block: *mut AsyncBlock, identity: *const c_void, hr: HRESULT) -> HRESULT {
    finished_status(block, identity, hr, Vec::new())
}

pub fn finished_with(
    block: *mut AsyncBlock,
    identity: *const c_void,
    result: Result<Vec<u8>, HRESULT>,
) -> HRESULT {
    let (hr, bytes) = match result {
        Ok(bytes) => (S_OK, bytes),
        Err(hr) => (hr, Vec::new()),
    };
    finished_status(block, identity, hr, bytes)
}

fn finished_status(
    block: *mut AsyncBlock,
    identity: *const c_void,
    hr: HRESULT,
    bytes: Vec<u8>,
) -> HRESULT {
    struct Data {
        hr: HRESULT,
        bytes: Vec<u8>,
    }

    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        let data = unsafe { &*data };
        let result = data.context.cast::<Data>();
        match op {
            OP_CLEANUP => drop(unsafe { Box::from_raw(result) }),
            OP_BEGIN => {
                let (hr, len) = unsafe {
                    let result = &*result;
                    (result.hr, result.bytes.len())
                };
                XAsyncComplete(data.block, hr, len);
            }
            OP_GET_RESULT => unsafe {
                let bytes = &(*result).bytes;
                data.buffer
                    .cast::<u8>()
                    .copy_from(bytes.as_ptr(), bytes.len());
            },
            _ => {}
        }
        S_OK
    }
    let context = Box::into_raw(Box::new(Data { hr, bytes }));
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
    type Data = Mutex<(Option<Box<dyn FnOnce() -> Result<Vec<u8>, HRESULT> + Send>>, Vec<u8>)>;
    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        let data = unsafe { &*data };
        let state = data.context.cast::<Data>();
        match op {
            OP_CLEANUP => drop(unsafe { Arc::from_raw(state) }),
            OP_BEGIN => {
                let Some(call) = call(data.block) else {
                    return E_INVALIDARG;
                };
                let state = unsafe {
                    Arc::increment_strong_count(state);
                    Arc::from_raw(state)
                };
                let work = state.lock().unwrap_or_else(|e| e.into_inner()).0.take();
                let block = data.block as usize;
                std::thread::spawn(move || {
                    let result = work.map_or(Err(E_ABORT), |work| work());
                    let (hr, len) = match &result {
                        Ok(bytes) => (S_OK, bytes.len()),
                        Err(hr) => (*hr, 0),
                    };
                    if let Ok(bytes) = result {
                        state.lock().unwrap_or_else(|e| e.into_inner()).1 = bytes;
                    }
                    complete_call(&call, block as *mut AsyncBlock, hr, len);
                });
            }
            OP_GET_RESULT => unsafe {
                let state = (*state).lock().unwrap_or_else(|e| e.into_inner());
                data.buffer
                    .cast::<u8>()
                    .copy_from(state.1.as_ptr(), state.1.len());
            },
            _ => {}
        }
        S_OK
    }
    let state: Arc<Data> = Arc::new(Mutex::new((Some(Box::new(work)), Vec::new())));
    let context = Arc::into_raw(state);
    let hr = XAsyncBegin(
        block,
        context.cast_mut().cast(),
        identity,
        std::ptr::null(),
        Some(provider),
    );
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

mod log {
    use std::collections::HashMap;
    use std::ffi::{CStr, c_void};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex, Once};
    use std::time::{Duration, Instant};

    use super::{AsyncBlock, HRESULT, Provider, Queue, lock, queue};

    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("LEILA_ASYNC_LOG").is_some_and(|v| v == "1"));
    static LATE_MS: LazyLock<u64> = LazyLock::new(|| {
        std::env::var("LEILA_ASYNC_LOG_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(5000)
    });
    static NEXT: AtomicU64 = AtomicU64::new(1);

    struct Watched {
        what: String,
        queue: String,
        begun: Instant,
        completed: Option<Instant>,
        late: bool,
    }

    static WATCHED: LazyLock<Mutex<HashMap<u64, Watched>>> = LazyLock::new(Default::default);
    static ROUTINES: LazyLock<Mutex<HashMap<usize, u64>>> = LazyLock::new(Default::default);

    fn title(address: usize) -> String {
        match crate::runtime::main_image() {
            Some(base) if address >= base => format!("{address:#x} (title+{:#x})", address - base),
            _ => format!("{address:#x}"),
        }
    }

    fn describe(handle: *const Queue) -> String {
        let whose = if handle.is_null() { "process" } else { "own" };
        match queue(handle) {
            Some(q) => format!(
                "{whose} queue {:#x}, work {:?} {:#x}, completion {:?} {:#x}",
                Arc::as_ptr(&q) as usize,
                q.ports[0].mode,
                Arc::as_ptr(&q.ports[0]) as usize,
                q.ports[1].mode,
                Arc::as_ptr(&q.ports[1]) as usize,
            ),
            None => format!("{whose} queue none"),
        }
    }

    pub(super) fn begun(
        block: *mut AsyncBlock,
        identity: *const c_void,
        name: *const u8,
        provider: Provider,
    ) -> u64 {
        if !*ON {
            return 0;
        }
        static WATCHER: Once = Once::new();
        WATCHER.call_once(|| {
            std::thread::spawn(watch);
        });
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut what = format!(
            "block {:#x} identity {} provider {}",
            block as usize,
            title(identity as usize),
            title(provider as usize)
        );
        if !name.is_null() {
            let name = unsafe { CStr::from_ptr(name.cast()) };
            what += &format!(" {}", name.to_string_lossy());
        }
        let queue = describe(unsafe { (*block).queue });
        tracing::info!("async {id} begins: {what} on {queue}");
        lock(&WATCHED).insert(
            id,
            Watched {
                what,
                queue,
                begun: Instant::now(),
                completed: None,
                late: false,
            },
        );
        id
    }

    pub(super) fn completed(
        id: u64,
        block: *mut AsyncBlock,
        handle: *const Queue,
        result: HRESULT,
        routine: bool,
    ) {
        if id == 0 {
            return;
        }
        let mut watched = lock(&WATCHED);
        let Some(w) = watched.get_mut(&id) else {
            return;
        };
        let ms = w.begun.elapsed().as_millis();
        if routine {
            w.completed = Some(Instant::now());
            w.late = false;
            lock(&ROUTINES).insert(block as usize, id);
            tracing::info!(
                "async {id} completes {:#010x} after {ms} ms, routine to {}",
                result as u32,
                describe(handle)
            );
        } else {
            watched.remove(&id);
            tracing::info!("async {id} completes {:#010x} after {ms} ms, no routine", result as u32);
        }
    }

    pub(super) fn routine_runs(block: *mut AsyncBlock) -> u64 {
        if !*ON {
            return 0;
        }
        lock(&ROUTINES).remove(&(block as usize)).unwrap_or(0)
    }

    pub(super) fn routine_ran(id: u64) {
        if id == 0 {
            return;
        }
        let Some(w) = lock(&WATCHED).remove(&id) else {
            return;
        };
        let waited = w.completed.map_or(0, |c| c.elapsed().as_millis());
        tracing::info!(
            "async {id} routine done {waited} ms after completing, {} ms after begin",
            w.begun.elapsed().as_millis()
        );
    }

    fn watch() {
        let late = Duration::from_millis(*LATE_MS);
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let mut watched = lock(&WATCHED);
            let waiting = watched.values().filter(|w| w.completed.is_some()).count();
            let pending = watched.len() - waiting;
            for (id, w) in watched.iter_mut().filter(|(_, w)| !w.late) {
                let since = w.completed.unwrap_or(w.begun).elapsed();
                if since < late {
                    continue;
                }
                w.late = true;
                let state = if w.completed.is_some() { "routine not run" } else { "still pending" };
                tracing::warn!(
                    "async {id} {state} after {} ms: {} on {} ({pending} pending, {waiting} routines waiting)",
                    since.as_millis(),
                    w.what,
                    w.queue
                );
            }
        }
    }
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
extern "system" fn m_register_waiter(
    _: This,
    q: *const Queue,
    port: u32,
    wait_on: *mut c_void,
    context: *mut c_void,
    callback: Option<Callback>,
    token: *mut u64,
) -> HRESULT {
    XTaskQueueRegisterWaiter(q, port, wait_on, context, callback, token)
}
extern "system" fn m_unregister_waiter(_: This, q: *const Queue, token: u64) {
    XTaskQueueUnregisterWaiter(q, token)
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

thread_local! {
    static TIME_SENSITIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

extern "system" fn m_set_time_sensitive(_: This, sensitive: bool) -> HRESULT {
    TIME_SENSITIVE.with(|s| s.set(sensitive));
    S_OK
}

extern "system" fn m_is_time_sensitive(_: This) -> bool {
    TIME_SENSITIVE.with(std::cell::Cell::get)
}

static VTABLE: Methods<39> = with_spare([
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
    m_register_waiter as *const (),
    m_unregister_waiter as *const (),
    m_terminate as *const (),
    m_register_monitor as *const (),
    m_unregister_monitor as *const (),
    m_get_process_queue as *const (),
    m_set_process_queue as *const (),
    m_set_time_sensitive as *const (),
    missing::<28> as *const (),
    m_check_thread as *const (),
    m_is_time_sensitive as *const (),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn the_task_queue_table_has_room_after_its_last_method() {
        crate::modules::xgameruntime::assert_room(&super::VTABLE, 31);
    }

    fn slot<F: Copy>(offset: usize) -> F {
        crate::modules::xgameruntime::method(&OBJECT, offset)
    }

    #[test]
    fn time_sensitivity_is_per_thread() {
        type Set = extern "system" fn(This, bool) -> HRESULT;
        type Is = extern "system" fn(This) -> bool;
        let (set, is) = (slot::<Set>(0xd8), slot::<Is>(0xf0));
        assert!(!is(&OBJECT), "off until set");
        assert_eq!(set(&OBJECT, true), S_OK);
        assert!(is(&OBJECT));
        assert!(!std::thread::spawn(move || is(&OBJECT)).join().unwrap(), "another thread");
        set(&OBJECT, false);
        assert!(!is(&OBJECT));
    }

    static RAN: AtomicU32 = AtomicU32::new(0);
    extern "system" fn count(context: *mut c_void, canceled: bool) {
        RAN.fetch_add(
            if canceled { 100 } else { context as u32 },
            Ordering::SeqCst,
        );
    }

    #[test]
    fn manual_ports_run_callbacks_when_dispatched() {
        type Create = extern "system" fn(This, u32, u32, *mut *const Queue) -> HRESULT;
        type Submit = extern "system" fn(This, *const Queue, u32, *mut c_void, Callback) -> HRESULT;
        type Dispatch = extern "system" fn(This, *const Queue, u32, u32) -> bool;
        type Close = extern "system" fn(This, *const Queue);
        let this: This = &OBJECT;
        let mut q = std::ptr::null();
        assert_eq!(slot::<Create>(0x60)(this, 0, 0, &mut q), S_OK);
        assert_eq!(
            slot::<Submit>(0x90)(this, q, COMPLETION, 5 as *mut c_void, count),
            S_OK
        );
        assert_eq!(RAN.load(Ordering::SeqCst), 0, "manual: nothing runs yet");
        assert!(
            !slot::<Dispatch>(0x80)(this, q, WORK, 0),
            "work port is empty"
        );
        assert!(slot::<Dispatch>(0x80)(this, q, COMPLETION, 0));
        assert_eq!(RAN.load(Ordering::SeqCst), 5);
        assert!(!slot::<Dispatch>(0x80)(this, q, COMPLETION, 0));
        slot::<Close>(0x88)(this, q);
    }

    extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        let data = unsafe { &*data };
        match op {
            OP_BEGIN => XAsyncSchedule(data.block, 0),
            OP_DO_WORK => {
                XAsyncComplete(data.block, S_OK, 8);
                S_OK
            }
            OP_GET_RESULT => {
                unsafe { data.buffer.cast::<u64>().write(data.context as u64) };
                S_OK
            }
            _ => S_OK,
        }
    }

    static COMPLETED: AtomicU32 = AtomicU32::new(0);
    extern "system" fn completed(_: *mut AsyncBlock) {
        COMPLETED.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn a_new_block_where_a_result_was_left_begins_a_call() {
        static CLEANED: AtomicU32 = AtomicU32::new(0);
        extern "system" fn left(op: u32, data: *const ProviderData) -> HRESULT {
            match op {
                OP_BEGIN => XAsyncComplete(unsafe { (*data).block }, S_OK, 1),
                OP_CLEANUP => drop(CLEANED.fetch_add(1, Ordering::SeqCst)),
                _ => {}
            }
            S_OK
        }
        extern "system" fn idle(_: u32, _: *const ProviderData) -> HRESULT {
            S_OK
        }
        let fresh = || AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let (none, identity) = (std::ptr::null_mut(), 0x1e as *const c_void);
        let begin = |block: &mut AsyncBlock, provider: Provider| {
            XAsyncBegin(block, none, identity, std::ptr::null(), Some(provider))
        };

        let mut block = fresh();
        assert_eq!(begin(&mut block, left), S_OK);
        assert_eq!(XAsyncGetStatus(&mut block, false), S_OK);
        assert_eq!(begin(&mut block, left), E_INVALIDARG);
        assert_eq!(CLEANED.load(Ordering::SeqCst), 0);

        block = fresh();
        assert_eq!(finished_with(&mut block, identity, Ok(vec![9])), S_OK);
        assert_eq!(CLEANED.load(Ordering::SeqCst), 1, "the call left behind");
        let mut value = 0u8;
        assert_eq!(result(&mut block, identity, &mut value), S_OK);
        assert_eq!(value, 9);
        assert!(call(&mut block).is_none());

        let mut block = fresh();
        assert_eq!(begin(&mut block, idle), S_OK);
        block = fresh();
        assert_eq!(begin(&mut block, left), E_INVALIDARG);
        XAsyncComplete(&mut block, E_ABORT, 0);
        assert!(call(&mut block).is_none());
    }

    #[test]
    fn async_calls_complete_and_return_results() {
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 0, &mut q), S_OK);
        let mut block = AsyncBlock {
            queue: q,
            context: std::ptr::null_mut(),
            callback: Some(completed),
            internal: [0; 4],
        };
        let identity = 0x1d as *const c_void;
        assert_eq!(
            XAsyncBegin(
                &mut block,
                42 as *mut c_void,
                identity,
                std::ptr::null(),
                Some(provider)
            ),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut block, true), S_OK);
        let mut size = 0;
        assert_eq!(XAsyncGetResultSize(&mut block, &mut size), S_OK);
        assert_eq!(size, 8);
        assert_eq!(COMPLETED.load(Ordering::SeqCst), 0, "completion is manual");
        assert!(XTaskQueueDispatch(q, COMPLETION, INFINITE));
        assert_eq!(COMPLETED.load(Ordering::SeqCst), 1);

        let mut value = 0u64;
        let mut small = 0u32;
        let out = (&mut small as *mut u32).cast();
        assert_eq!(
            XAsyncGetResult(&mut block, identity, 4, out, std::ptr::null_mut()),
            E_NOT_SUFFICIENT_BUFFER
        );
        let out = (&mut value as *mut u64).cast();
        let mut used = 0;
        assert_eq!(
            XAsyncGetResult(&mut block, identity, 8, out, &mut used),
            S_OK
        );
        assert_eq!((value, used), (42, 8));
        assert!(call(&mut block).is_none(), "the call ends with its result");
        XTaskQueueCloseHandle(q);
    }

    #[derive(Default)]
    struct Reuse {
        completions: AtomicU32,
        next_begun: AtomicBool,
        next_worked: AtomicBool,
    }

    fn reused_block(queue: *const Queue, reuse: &Reuse) -> AsyncBlock {
        AsyncBlock {
            queue,
            context: std::ptr::from_ref(reuse).cast_mut().cast(),
            callback: Some(begin_next),
            internal: [0; 4],
        }
    }

    fn begin(block: *mut AsyncBlock, context: *mut c_void, provider: Provider) -> HRESULT {
        let none = std::ptr::null();
        XAsyncBegin(block, context, none, none.cast(), Some(provider))
    }

    extern "system" fn begin_next(block: *mut AsyncBlock) {
        let context = unsafe { (*block).context };
        let reuse = unsafe { &*context.cast::<Reuse>() };
        if reuse.completions.fetch_add(1, Ordering::SeqCst) == 0 {
            let hr = begin(block, context, next_call);
            reuse.next_begun.store(hr == S_OK, Ordering::SeqCst);
        }
    }

    extern "system" fn next_call(op: u32, data: *const ProviderData) -> HRESULT {
        let reuse = unsafe { &*(*data).context.cast::<Reuse>() };
        if op == OP_DO_WORK {
            reuse.next_worked.store(true, Ordering::SeqCst);
            return E_PENDING;
        }
        S_OK
    }

    extern "system" fn ends_itself(op: u32, data: *const ProviderData) -> HRESULT {
        let block = unsafe { (*data).block };
        match op {
            OP_DO_WORK => XAsyncComplete(block, S_OK, 0),
            OP_CANCEL => XAsyncComplete(block, E_ABORT, 0),
            _ => {}
        }
        S_OK
    }

    #[test]
    fn a_finished_calls_work_result_leaves_the_next_call_alone() {
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 3, &mut q), S_OK);
        let reuse = Reuse::default();
        let mut block = reused_block(q, &reuse);
        assert_eq!(begin(&mut block, std::ptr::null_mut(), ends_itself), S_OK);
        assert_eq!(XAsyncSchedule(&mut block, 0), S_OK);
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert!(reuse.next_begun.load(Ordering::SeqCst));
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);
        assert_eq!(reuse.completions.load(Ordering::SeqCst), 1);

        XAsyncCancel(&mut block);
        assert_eq!(XAsyncGetStatus(&mut block, false), E_ABORT);
        XTaskQueueCloseHandle(q);
    }

    #[cfg(windows)]
    #[test]
    fn a_signaled_waiter_submits_its_callback() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
        static RAN: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn ran(context: *mut c_void, canceled: bool) {
            assert!(!canceled);
            RAN.fetch_add(context as usize, Ordering::SeqCst);
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let (event, other) = unsafe {
            (
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
                CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()),
            )
        };
        let (mut token, mut gone) = (0, 0);
        let (one, hundred) = (
            std::ptr::without_provenance_mut(1),
            std::ptr::without_provenance_mut(100),
        );
        assert_eq!(
            XTaskQueueRegisterWaiter(q, WORK, event, one, Some(ran), &mut token),
            S_OK
        );
        assert_eq!(
            XTaskQueueRegisterWaiter(q, WORK, other, hundred, Some(ran), &mut gone),
            S_OK
        );
        assert_ne!(token, gone);
        XTaskQueueUnregisterWaiter(q, gone);
        unsafe {
            SetEvent(event);
            SetEvent(other);
        }
        assert!(XTaskQueueDispatch(q, WORK, 5000));
        assert_eq!(RAN.load(Ordering::SeqCst), 1);
        unsafe { SetEvent(event) };
        assert!(!XTaskQueueDispatch(q, WORK, 50));
        assert_eq!(RAN.load(Ordering::SeqCst), 1);
        XTaskQueueUnregisterWaiter(q, token);
        let mut none = 0;
        assert_eq!(
            XTaskQueueRegisterWaiter(
                q,
                WORK,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                Some(ran),
                &mut none
            ),
            E_INVALIDARG
        );
        unsafe {
            CloseHandle(event);
            CloseHandle(other);
        }
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn a_canceled_call_leaves_the_next_call_alone() {
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 3, &mut q), S_OK);
        let reuse = Reuse::default();
        let mut block = reused_block(q, &reuse);
        assert_eq!(begin(&mut block, std::ptr::null_mut(), ends_itself), S_OK);
        assert_eq!(XAsyncSchedule(&mut block, 0), S_OK);
        XAsyncCancel(&mut block);
        assert!(reuse.next_begun.load(Ordering::SeqCst));
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert!(!reuse.next_worked.load(Ordering::SeqCst));
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);
        assert_eq!(reuse.completions.load(Ordering::SeqCst), 1);

        XAsyncCancel(&mut block);
        assert_eq!(XAsyncGetStatus(&mut block, false), E_ABORT);
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn a_nonnegative_completion_still_returns_its_payload() {
        const S_FALSE: HRESULT = 1;
        extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
            let data = unsafe { &*data };
            match op {
                OP_BEGIN => XAsyncSchedule(data.block, 0),
                OP_DO_WORK => {
                    XAsyncComplete(data.block, S_FALSE, 8);
                    S_OK
                }
                OP_GET_RESULT => {
                    unsafe { data.buffer.cast::<u64>().write(0x1234) };
                    S_OK
                }
                _ => S_OK,
            }
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let mut block = AsyncBlock {
            queue: q,
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let identity = 0x77 as *const c_void;
        assert_eq!(
            XAsyncBegin(&mut block, std::ptr::null_mut(), identity, std::ptr::null(), Some(provider)),
            S_OK
        );
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert_eq!(XAsyncGetStatus(&mut block, false), S_FALSE);
        let mut size = 0;
        assert_eq!(XAsyncGetResultSize(&mut block, &mut size), S_FALSE);
        assert_eq!(size, 8);
        let mut value = 0u64;
        let mut used = 0;
        assert_eq!(
            XAsyncGetResult(&mut block, identity, 8, (&mut value as *mut u64).cast(), &mut used),
            S_OK
        );
        assert_eq!((value, used), (0x1234, 8));
        assert!(call(&raw mut block).is_none(), "the call ends with its result");
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn canceling_a_completed_call_leaves_it_alone() {
        static CANCELS: AtomicU32 = AtomicU32::new(0);
        extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
            let data = unsafe { &*data };
            match op {
                OP_BEGIN => {
                    XAsyncComplete(data.block, S_OK, 1);
                    S_OK
                }
                OP_CANCEL => {
                    CANCELS.fetch_add(1, Ordering::SeqCst);
                    S_OK
                }
                OP_GET_RESULT => {
                    unsafe { data.buffer.cast::<u8>().write(0x5a) };
                    S_OK
                }
                _ => S_OK,
            }
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let mut block = AsyncBlock {
            queue: q,
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let identity = 0x78 as *const c_void;
        assert_eq!(
            XAsyncBegin(
                &mut block,
                std::ptr::null_mut(),
                identity,
                std::ptr::null(),
                Some(provider),
            ),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut block, false), S_OK);
        XAsyncCancel(&mut block);
        assert_eq!(CANCELS.load(Ordering::SeqCst), 0);
        assert_eq!(XAsyncGetStatus(&mut block, false), S_OK);
        let mut byte = 0u8;
        let mut used = 0;
        assert_eq!(
            XAsyncGetResult(
                &mut block,
                identity,
                1,
                (&mut byte as *mut u8).cast(),
                &mut used,
            ),
            S_OK
        );
        assert_eq!((byte, used), (0x5a, 1));
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn a_canceled_pending_call_cannot_complete_the_next_call_on_its_block() {
        extern "system" fn idle(_: u32, _: *const ProviderData) -> HRESULT {
            S_OK
        }
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let mut block = AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let first = 0x91 as *const c_void;
        assert_eq!(
            pending_with(&mut block, first, move || {
                let _ = gate.recv();
                Ok(vec![1, 2])
            }),
            S_OK
        );
        XAsyncCancel(&mut block);
        assert_eq!(XAsyncGetStatus(&mut block, false), E_ABORT);

        block.internal = [0; 4];
        let second = 0x92 as *const c_void;
        assert_eq!(
            XAsyncBegin(
                &mut block,
                std::ptr::null_mut(),
                second,
                std::ptr::null(),
                Some(idle)
            ),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut block, false), E_PENDING);

        assert!(release.send(()).is_ok());
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            XAsyncGetStatus(&mut block, false),
            E_PENDING,
            "the second call is still pending"
        );
        XAsyncComplete(&mut block, S_OK, 0);
    }

    #[test]
    fn a_pending_call_hands_out_what_its_work_returns() {
        let mut block = AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let identity = 0x93 as *const c_void;
        assert_eq!(
            pending_with(&mut block, identity, || Ok(vec![7, 8, 9])),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut block, true), S_OK);
        let mut size = 0;
        assert_eq!(XAsyncGetResultSize(&mut block, &mut size), S_OK);
        assert_eq!(size, 3);
        let mut out = [0u8; 3];
        assert_eq!(
            XAsyncGetResult(
                &mut block,
                identity,
                out.len(),
                out.as_mut_ptr().cast(),
                std::ptr::null_mut()
            ),
            S_OK
        );
        assert_eq!(out, [7, 8, 9]);
    }

    thread_local! {
        static RESUME_CLEANUP: std::cell::Cell<Option<Arc<std::sync::Barrier>>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) fn resume_cleanup_if_waiting() {
        if let Some(resume) = RESUME_CLEANUP.take() {
            resume.wait();
        }
    }

    #[test]
    fn status_waits_for_cleanup_to_publish_the_result() {
        use std::sync::Barrier;

        extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
            if op == OP_CLEANUP {
                let gate = unsafe { &*(*data).context.cast::<Barrier>() };
                gate.wait();
                gate.wait();
            }
            S_OK
        }

        let gate = Arc::new(Barrier::new(2));
        let context = Arc::as_ptr(&gate).cast_mut().cast();
        let mut block = AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        assert_eq!(begin(&raw mut block, context, provider), S_OK);
        let address = (&raw mut block) as usize;
        let (poll, waited) = std::thread::scope(|scope| {
            scope.spawn(move || XAsyncComplete(address as *mut AsyncBlock, E_ABORT, 0));
            gate.wait();
            let poll = XAsyncGetStatus(address as *mut AsyncBlock, false);
            RESUME_CLEANUP.set(Some(gate.clone()));
            let result = XAsyncGetStatus(address as *mut AsyncBlock, true);
            resume_cleanup_if_waiting();
            (poll, result)
        });
        assert_eq!(poll, E_PENDING);
        assert_eq!(waited, E_ABORT);
    }

    #[test]
    fn a_block_reused_during_cleanup_keeps_its_new_call() {
        use std::sync::Barrier;
        static CLEANUPS: AtomicUsize = AtomicUsize::new(0);

        extern "system" fn first(op: u32, data: *const ProviderData) -> HRESULT {
            if op == OP_CLEANUP && CLEANUPS.fetch_add(1, Ordering::SeqCst) == 0 {
                let gate = unsafe { &*(*data).context.cast::<Barrier>() };
                gate.wait();
                gate.wait();
            }
            S_OK
        }
        extern "system" fn second(_: u32, _: *const ProviderData) -> HRESULT {
            S_OK
        }

        let gate = Arc::new(Barrier::new(2));
        let context = Arc::as_ptr(&gate).cast_mut().cast();
        let mut block = AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        assert_eq!(begin(&raw mut block, context, first), S_OK);
        let address = (&raw mut block) as usize;
        std::thread::scope(|scope| {
            scope.spawn(move || XAsyncComplete(address as *mut AsyncBlock, E_ABORT, 0));
            gate.wait();
            assert_eq!(XAsyncGetStatus(address as *mut AsyncBlock, true), E_ABORT);
            unsafe { (*(address as *mut AsyncBlock)).internal = [0; 4] };
            assert_eq!(begin(address as *mut AsyncBlock, std::ptr::null_mut(), second), S_OK);
            gate.wait();
        });
        assert_eq!(CLEANUPS.load(Ordering::SeqCst), 1, "the first call is cleaned up once");
        assert_eq!(XAsyncGetStatus(&raw mut block, false), E_PENDING, "the new call is still in flight");
        assert!(call(&raw mut block).is_some(), "and still filed");
        XAsyncComplete(&raw mut block, E_ABORT, 0);
        assert!(call(&raw mut block).is_none());
    }

    #[test]
    fn run_returns_the_work_result() {
        extern "system" fn work(_: *mut AsyncBlock) -> HRESULT {
            E_ABORT
        }
        let mut block = AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        assert_eq!(
            slot::<extern "system" fn(This, *mut AsyncBlock, Option<Work>) -> HRESULT>(0x30)(
                &OBJECT,
                &mut block,
                Some(work)
            ),
            S_OK
        );
        assert_eq!(XAsyncGetStatus(&mut block, true), E_ABORT);
    }

    #[test]
    fn pool_callbacks_may_wait_for_each_other() {
        static SECOND: AtomicBool = AtomicBool::new(false);
        static FIRST: AtomicBool = AtomicBool::new(false);
        extern "system" fn waits(_: *mut c_void, _: bool) {
            let start = std::time::Instant::now();
            while !SECOND.load(Ordering::SeqCst) && start.elapsed().as_secs() < 5 {
                std::thread::yield_now();
            }
            FIRST.store(SECOND.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        extern "system" fn releases(_: *mut c_void, _: bool) {
            SECOND.store(true, Ordering::SeqCst);
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q), S_OK);
        let none = std::ptr::null_mut();
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, none, Some(waits)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, none, Some(releases)),
            S_OK
        );
        let start = std::time::Instant::now();
        while !FIRST.load(Ordering::SeqCst) && start.elapsed().as_secs() < 10 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(FIRST.load(Ordering::SeqCst));
        XTaskQueueCloseHandle(q);
    }

    fn eventually(done: impl Fn() -> bool) -> bool {
        let start = std::time::Instant::now();
        while !done() && start.elapsed().as_secs() < 10 {
            std::thread::sleep(Duration::from_millis(1));
        }
        done()
    }

    #[test]
    fn idle_pool_workers_end() {
        static PAUSE: Pool = Pool::new(4);
        static RAN: AtomicU32 = AtomicU32::new(0);
        let pause = || {
            Pooled::Job(Box::new(|| {
                std::thread::sleep(Duration::from_millis(20));
                RAN.fetch_add(1, Ordering::SeqCst);
            }))
        };
        for _ in 0..3 {
            PAUSE.submit(pause());
        }
        assert_eq!(lock(&PAUSE.state).workers, 3);
        assert!(eventually(|| RAN.load(Ordering::SeqCst) == 3));
        assert!(eventually(|| lock(&PAUSE.state).workers == 0));
        PAUSE.submit(pause());
        assert!(eventually(|| RAN.load(Ordering::SeqCst) == 4));
    }

    #[test]
    fn a_burst_starts_no_more_workers_than_the_cap() {
        static CAPPED: Pool = Pool::new(2);
        static NOW: AtomicU32 = AtomicU32::new(0);
        static MOST: AtomicU32 = AtomicU32::new(0);
        static RAN: AtomicU32 = AtomicU32::new(0);
        for _ in 0..40 {
            CAPPED.submit(Pooled::Job(Box::new(|| {
                let now = NOW.fetch_add(1, Ordering::SeqCst) + 1;
                MOST.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(2));
                NOW.fetch_sub(1, Ordering::SeqCst);
                RAN.fetch_add(1, Ordering::SeqCst);
            })));
        }
        assert!(eventually(|| RAN.load(Ordering::SeqCst) == 40));
        assert_eq!(MOST.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_stalled_pool_grows_past_its_cap() {
        static CAPPED: Pool = Pool::new(2);
        static RELEASED: AtomicBool = AtomicBool::new(false);
        static WAITED: AtomicU32 = AtomicU32::new(0);
        for _ in 0..2 {
            CAPPED.submit(Pooled::Job(Box::new(|| {
                let start = std::time::Instant::now();
                while !RELEASED.load(Ordering::SeqCst) && start.elapsed().as_secs() < 10 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if RELEASED.load(Ordering::SeqCst) {
                    WAITED.fetch_add(1, Ordering::SeqCst);
                }
            })));
        }
        CAPPED.submit(Pooled::Job(Box::new(|| {
            RELEASED.store(true, Ordering::SeqCst)
        })));
        assert!(eventually(|| WAITED.load(Ordering::SeqCst) == 2));
        assert!(lock(&CAPPED.state).workers > 2, "started past the cap");
    }

    #[test]
    fn delayed_callbacks_do_not_start_a_thread_each() {
        static THREADS: LazyLock<Mutex<std::collections::HashSet<std::thread::ThreadId>>> =
            LazyLock::new(Default::default);
        static RAN: AtomicU32 = AtomicU32::new(0);
        extern "system" fn note(_: *mut c_void, canceled: bool) {
            assert!(!canceled);
            lock(&THREADS).insert(std::thread::current().id());
            RAN.fetch_add(1, Ordering::SeqCst);
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(3, 3, &mut q), S_OK);
        let none = std::ptr::null_mut();
        for _ in 0..200 {
            let hr = XTaskQueueSubmitDelayedCallback(q, WORK, 20, none, Some(note));
            assert_eq!(hr, S_OK);
        }
        assert!(eventually(|| RAN.load(Ordering::SeqCst) == 200));
        let threads = lock(&THREADS).len();
        assert!(
            threads <= POOL.cap() + 4,
            "{threads} threads for 200 callbacks"
        );
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn terminate_ends_a_waiting_dispatch() {
        static RAN: AtomicU32 = AtomicU32::new(0);
        extern "system" fn ran(_: *mut c_void, _: bool) {
            RAN.fetch_add(1, Ordering::SeqCst);
        }
        fn dispatcher(queue: *const Queue) -> std::sync::mpsc::Receiver<()> {
            let (done, ended) = std::sync::mpsc::channel();
            let queue = queue as usize;
            std::thread::spawn(move || {
                while XTaskQueueDispatch(queue as *const Queue, WORK, INFINITE) {}
                let _ = done.send(());
            });
            ended
        }
        let run_one = |queue, total| {
            let none = std::ptr::null_mut();
            assert_eq!(
                XTaskQueueSubmitDelayedCallback(queue, WORK, 0, none, Some(ran)),
                S_OK
            );
            for _ in 0..500 {
                if RAN.load(Ordering::SeqCst) == total {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("callback {total} did not run");
        };
        let (long, short) = (Duration::from_secs(5), Duration::from_millis(200));
        let none = std::ptr::null_mut();

        let (mut a, mut b) = (std::ptr::null(), std::ptr::null());
        assert_eq!(XTaskQueueCreate(0, 0, &mut a), S_OK);
        let (mut work, mut completion) = (std::ptr::null(), std::ptr::null());
        assert_eq!(XTaskQueueGetPort(a, WORK, &mut work), S_OK);
        assert_eq!(XTaskQueueGetPort(a, COMPLETION, &mut completion), S_OK);
        assert_eq!(XTaskQueueCreateComposite(work, completion, &mut b), S_OK);

        let ended = dispatcher(a);
        run_one(a, 1);
        assert_eq!(XTaskQueueTerminate(b, false, none, None), S_OK);
        assert!(
            ended.recv_timeout(short).is_err(),
            "ended with another queue"
        );
        run_one(a, 2);
        assert_eq!(XTaskQueueTerminate(a, false, none, None), S_OK);
        assert!(
            ended.recv_timeout(long).is_ok(),
            "still waiting on a terminated queue"
        );
        assert!(!XTaskQueueDispatch(a, WORK, INFINITE));
        XTaskQueueCloseHandle(a);
        XTaskQueueCloseHandle(b);
    }

    #[test]
    fn terminate_cancels_what_is_queued() {
        static TERMINATED: AtomicBool = AtomicBool::new(false);
        extern "system" fn terminated(_: *mut c_void) {
            TERMINATED.store(true, Ordering::SeqCst);
        }
        extern "system" fn note(context: *mut c_void, canceled: bool) {
            unsafe { *context.cast::<bool>() = canceled };
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let mut canceled = false;
        let flag = (&mut canceled as *mut bool).cast();
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, flag, Some(note)),
            S_OK
        );
        assert_eq!(
            XTaskQueueTerminate(q, true, std::ptr::null_mut(), Some(terminated)),
            S_OK
        );
        assert!(canceled && TERMINATED.load(Ordering::SeqCst));
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, flag, Some(note)),
            E_ABORT
        );
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn terminate_cancels_delayed_callbacks() {
        static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        extern "system" fn delayed(_: *mut c_void, canceled: bool) {
            lock(&EVENTS).push(if canceled { "canceled" } else { "ran" });
        }
        extern "system" fn terminated(_: *mut c_void) {
            lock(&EVENTS).push("terminated");
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q), S_OK);
        let none = std::ptr::null_mut();
        let hr = XTaskQueueSubmitDelayedCallback(q, WORK, 50, none, Some(delayed));
        assert_eq!(hr, S_OK);
        assert_eq!(XTaskQueueTerminate(q, true, none, Some(terminated)), S_OK);
        assert_eq!(*lock(&EVENTS), ["canceled", "terminated"]);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(*lock(&EVENTS), ["canceled", "terminated"]);
        XTaskQueueCloseHandle(q);
    }

    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn cleanup_waits_for_work_under_way() {
        use std::sync::mpsc::{Receiver, Sender, channel};
        struct Gate {
            entered: Sender<()>,
            go: Mutex<Receiver<()>>,
            cleaned: Sender<bool>,
            worked: AtomicBool,
        }
        extern "system" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
            let (data, gate) = unsafe { (&*data, &*(*data).context.cast::<Gate>()) };
            match op {
                OP_BEGIN => return XAsyncSchedule(data.block, 0),
                OP_DO_WORK => {
                    gate.entered.send(()).unwrap();
                    let _ = lock(&gate.go).recv();
                    gate.worked.store(true, Ordering::SeqCst);
                }
                OP_CLEANUP => gate.cleaned.send(gate.worked.load(Ordering::SeqCst)).unwrap(),
                _ => {}
            }
            S_OK
        }
        let (entered, entered_rx) = channel();
        let (go, go_rx) = channel();
        let (cleaned, cleaned_rx) = channel();
        let gate: &'static Gate = Box::leak(Box::new(Gate {
            entered,
            go: Mutex::new(go_rx),
            cleaned,
            worked: AtomicBool::new(false),
        }));
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q), S_OK);
        let mut block = AsyncBlock {
            queue: q,
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let context = std::ptr::from_ref(gate).cast_mut().cast();
        assert_eq!(begin(&mut block, context, provider), S_OK);
        entered_rx.recv_timeout(LONG).unwrap();
        XAsyncCancel(&mut block);
        assert_eq!(XAsyncGetStatus(&mut block, false), E_ABORT);
        assert!(cleaned_rx.try_recv().is_err(), "cleaned up under DoWork");
        go.send(()).unwrap();
        assert!(cleaned_rx.recv_timeout(LONG).unwrap(), "cleaned up before DoWork returned");
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn terminate_completes_once_running_callbacks_return() {
        use std::sync::mpsc::{Receiver, Sender, channel};
        struct Hold {
            entered: Sender<()>,
            go: Mutex<Receiver<()>>,
            release: Sender<()>,
            events: Mutex<Vec<&'static str>>,
            done: Sender<()>,
        }
        fn hold(context: *mut c_void) -> &'static Hold {
            unsafe { &*context.cast::<Hold>() }
        }
        extern "system" fn holds(context: *mut c_void, _: bool) {
            let hold = hold(context);
            hold.entered.send(()).unwrap();
            let _ = lock(&hold.go).recv();
            lock(&hold.events).push("ran");
        }
        extern "system" fn releases(context: *mut c_void, canceled: bool) {
            let hold = hold(context);
            lock(&hold.events).push(if canceled { "canceled" } else { "released" });
            hold.release.send(()).unwrap();
        }
        extern "system" fn terminated(context: *mut c_void) {
            let hold = hold(context);
            lock(&hold.events).push("terminated");
            hold.done.send(()).unwrap();
        }
        for wait in [true, false] {
            let (entered, entered_rx) = channel();
            let (release, go) = channel();
            let (done, done_rx) = channel();
            let hold: &'static Hold = Box::leak(Box::new(Hold {
                entered,
                go: Mutex::new(go),
                release,
                events: Mutex::default(),
                done,
            }));
            let context = std::ptr::from_ref(hold).cast_mut().cast();
            let mut q = std::ptr::null();
            assert_eq!(XTaskQueueCreate(1, 0, &mut q), S_OK);
            let submit = |port, callback: Callback| {
                XTaskQueueSubmitDelayedCallback(q, port, 0, context, Some(callback))
            };
            assert_eq!(submit(WORK, holds), S_OK);
            entered_rx.recv_timeout(LONG).unwrap();
            assert_eq!(submit(COMPLETION, releases), S_OK);
            assert_eq!(XTaskQueueTerminate(q, wait, context, Some(terminated)), S_OK);
            if !wait {
                done_rx.recv_timeout(LONG).unwrap();
            }
            assert_eq!(*lock(&hold.events), ["canceled", "ran", "terminated"], "wait: {wait}");
            XTaskQueueCloseHandle(q);
        }
    }

    #[test]
    fn terminate_leaves_other_queues_on_the_port_alone() {
        extern "system" fn note(context: *mut c_void, canceled: bool) {
            unsafe { *context.cast::<u32>() = if canceled { 2 } else { 1 } };
        }
        let (mut a, mut b) = (std::ptr::null(), std::ptr::null());
        assert_eq!(XTaskQueueCreate(0, 0, &mut a), S_OK);
        let (mut work, mut completion) = (std::ptr::null(), std::ptr::null());
        assert_eq!(XTaskQueueGetPort(a, WORK, &mut work), S_OK);
        assert_eq!(XTaskQueueGetPort(a, COMPLETION, &mut completion), S_OK);
        assert_eq!(XTaskQueueCreateComposite(work, completion, &mut b), S_OK);
        let (mut of_a, mut of_b) = (0u32, 0u32);
        let (to_a, to_b) = ((&raw mut of_a).cast(), (&raw mut of_b).cast());
        assert_eq!(XTaskQueueSubmitDelayedCallback(a, WORK, 0, to_a, Some(note)), S_OK);
        assert_eq!(XTaskQueueSubmitDelayedCallback(b, WORK, 0, to_b, Some(note)), S_OK);
        assert_eq!(XTaskQueueTerminate(b, false, std::ptr::null_mut(), None), S_OK);
        assert_eq!((of_a, of_b), (0, 2));
        assert!(XTaskQueueDispatch(a, WORK, 0));
        assert_eq!(of_a, 1);
        XTaskQueueCloseHandle(a);
        XTaskQueueCloseHandle(b);
    }

    #[test]
    fn terminate_waiting_from_its_own_callback_returns() {
        struct Own {
            queue: usize,
            events: Mutex<Vec<&'static str>>,
            done: std::sync::mpsc::Sender<()>,
        }
        fn own(context: *mut c_void) -> &'static Own {
            unsafe { &*context.cast::<Own>() }
        }
        extern "system" fn terminates(context: *mut c_void, _: bool) {
            let own = own(context);
            let queue = own.queue as *const Queue;
            assert_eq!(XTaskQueueTerminate(queue, true, context, Some(terminated)), S_OK);
            lock(&own.events).push("returned");
        }
        extern "system" fn terminated(context: *mut c_void) {
            let own = own(context);
            lock(&own.events).push("terminated");
            own.done.send(()).unwrap();
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q), S_OK);
        let (done, done_rx) = std::sync::mpsc::channel();
        let own: &'static Own = Box::leak(Box::new(Own {
            queue: q as usize,
            events: Mutex::default(),
            done,
        }));
        let context = std::ptr::from_ref(own).cast_mut().cast();
        assert_eq!(XTaskQueueSubmitDelayedCallback(q, WORK, 0, context, Some(terminates)), S_OK);
        done_rx.recv_timeout(LONG).expect("the termination never completed");
        let deadline = std::time::Instant::now() + LONG;
        while !lock(&own.events).contains(&"returned") {
            assert!(std::time::Instant::now() < deadline, "the terminate never returned");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(*lock(&own.events), ["terminated", "returned"]);
        XTaskQueueCloseHandle(q);
    }

    fn until(done: impl Fn() -> bool) -> bool {
        (0..5000).any(|_| {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
            false
        })
    }

    #[test]
    fn terminating_a_composite_queue_leaves_its_ports_other_queues_alone() {
        static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        extern "system" fn first(_: *mut c_void, canceled: bool) {
            lock(&EVENTS).push(if canceled {
                "first canceled"
            } else {
                "first ran"
            });
        }
        extern "system" fn composite(_: *mut c_void, canceled: bool) {
            lock(&EVENTS).push(if canceled {
                "composite canceled"
            } else {
                "composite ran"
            });
        }
        let none = std::ptr::null_mut();
        let mut a = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut a), S_OK);
        let (mut work, mut done) = (std::ptr::null(), std::ptr::null());
        assert_eq!(XTaskQueueGetPort(a, WORK, &mut work), S_OK);
        assert_eq!(XTaskQueueGetPort(a, COMPLETION, &mut done), S_OK);
        let mut b = std::ptr::null();
        assert_eq!(XTaskQueueCreateComposite(work, done, &mut b), S_OK);
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(a, WORK, 0, none, Some(first)),
            S_OK
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(b, WORK, 0, none, Some(composite)),
            S_OK
        );

        assert_eq!(XTaskQueueTerminate(b, true, none, None), S_OK);
        assert_eq!(*lock(&EVENTS), ["composite canceled"]);
        assert!(
            XTaskQueueDispatch(a, WORK, 0),
            "the other queue's callback is still queued"
        );
        assert_eq!(*lock(&EVENTS), ["composite canceled", "first ran"]);
        XTaskQueueCloseHandle(b);
        XTaskQueueCloseHandle(a);
    }

    #[test]
    fn the_termination_callback_waits_for_a_running_callback() {
        static STARTED: AtomicBool = AtomicBool::new(false);
        static RELEASE: AtomicBool = AtomicBool::new(false);
        static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        extern "system" fn work(_: *mut c_void, _: bool) {
            STARTED.store(true, Ordering::SeqCst);
            until(|| RELEASE.load(Ordering::SeqCst));
            lock(&EVENTS).push("work done");
        }
        extern "system" fn terminated(_: *mut c_void) {
            lock(&EVENTS).push("terminated");
        }
        let none = std::ptr::null_mut();
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q), S_OK);
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, none, Some(work)),
            S_OK
        );
        assert!(until(|| STARTED.load(Ordering::SeqCst)));

        assert_eq!(XTaskQueueTerminate(q, false, none, Some(terminated)), S_OK);
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            lock(&EVENTS).is_empty(),
            "ended before its running callback"
        );
        RELEASE.store(true, Ordering::SeqCst);
        assert!(until(|| lock(&EVENTS).len() == 2));
        assert_eq!(*lock(&EVENTS), ["work done", "terminated"]);
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn terminate_with_wait_returns_after_its_running_callback_and_its_end() {
        static STARTED: AtomicBool = AtomicBool::new(false);
        static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        extern "system" fn work(_: *mut c_void, _: bool) {
            STARTED.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(100));
            lock(&EVENTS).push("work done");
        }
        extern "system" fn terminated(_: *mut c_void) {
            lock(&EVENTS).push("terminated");
        }
        let none = std::ptr::null_mut();
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(1, 1, &mut q), S_OK);
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, none, Some(work)),
            S_OK
        );
        assert!(until(|| STARTED.load(Ordering::SeqCst)));

        assert_eq!(XTaskQueueTerminate(q, true, none, Some(terminated)), S_OK);
        assert_eq!(*lock(&EVENTS), ["work done", "terminated"]);
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn a_callback_may_terminate_its_own_queue_and_wait() {
        static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
        extern "system" fn terminated(_: *mut c_void) {
            lock(&EVENTS).push("terminated");
        }
        extern "system" fn work(queue: *mut c_void, _: bool) {
            let queue = queue.cast_const().cast::<Queue>();
            let hr = XTaskQueueTerminate(queue, true, std::ptr::null_mut(), Some(terminated));
            assert_eq!(hr, S_OK);
            lock(&EVENTS).push("returned");
        }
        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let context = q.cast_mut().cast();
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, context, Some(work)),
            S_OK
        );
        assert!(XTaskQueueDispatch(q, WORK, 0));
        assert_eq!(*lock(&EVENTS), ["terminated", "returned"]);
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn finished_preserves_the_completion_status() {
        const S_FALSE: HRESULT = 1;
        let identity = 0x79 as *const c_void;
        let mut block = AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        };
        let unwritten = usize::MAX;
        for (hr, expected_size) in [(S_FALSE, 0), (2, 0), (S_OK, 0), (E_ABORT, unwritten)] {
            assert_eq!(finished(&mut block, identity, hr), S_OK);
            assert_eq!(XAsyncGetStatus(&mut block, false), hr);
            let mut size = unwritten;
            assert_eq!(XAsyncGetResultSize(&mut block, &mut size), hr);
            assert_eq!(size, expected_size);
            let mut used = unwritten;
            assert_eq!(
                XAsyncGetResult(&mut block, identity, 0, std::ptr::null_mut(), &mut used),
                hr
            );
            assert_eq!(used, expected_size);
        }
    }

    #[test]
    fn unregister_monitor_waits_for_in_flight_callbacks() {
        struct State {
            entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
            proceed: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            destroyed: AtomicBool,
            saw_destroyed: AtomicBool,
            calls: AtomicU32,
        }
        extern "system" fn monitor(context: *mut c_void, _: *const Queue, _: u32) {
            let state = unsafe { &*context.cast::<State>() };
            state.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(tx) = lock(&state.entered).take() {
                let _ = tx.send(());
            }
            if let Some(rx) = lock(&state.proceed).take() {
                let _ = rx.recv();
            }
            if state.destroyed.load(Ordering::SeqCst) {
                state.saw_destroyed.store(true, Ordering::SeqCst);
            }
        }
        extern "system" fn noop(_: *mut c_void, _: bool) {}

        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let (tx_entered, rx_entered) = std::sync::mpsc::channel();
        let (tx_proceed, rx_proceed) = std::sync::mpsc::channel();
        let state = Box::new(State {
            entered: Mutex::new(Some(tx_entered)),
            proceed: Mutex::new(Some(rx_proceed)),
            destroyed: AtomicBool::new(false),
            saw_destroyed: AtomicBool::new(false),
            calls: AtomicU32::new(0),
        });
        let ctx = std::ptr::from_ref(state.as_ref()).cast_mut().cast();
        let mut token = 0u64;
        assert_eq!(
            XTaskQueueRegisterMonitor(q, ctx, Some(monitor), &mut token),
            S_OK
        );
        assert_ne!(token, 0);

        let q_addr = q as usize;
        let submitter = std::thread::spawn(move || {
            assert_eq!(
                XTaskQueueSubmitDelayedCallback(
                    q_addr as *const Queue,
                    WORK,
                    0,
                    std::ptr::null_mut(),
                    Some(noop)
                ),
                S_OK
            );
        });
        rx_entered
            .recv_timeout(Duration::from_secs(5))
            .expect("monitor must enter");

        let (tx_unreg, rx_unreg) = std::sync::mpsc::channel();
        let state_addr = ctx as usize;
        let unreg = std::thread::spawn(move || {
            XTaskQueueUnregisterMonitor(q_addr as *const Queue, token);
            unsafe { &*(state_addr as *const State) }
                .destroyed
                .store(true, Ordering::SeqCst);
            let _ = tx_unreg.send(());
        });

        let returned_early = rx_unreg.recv_timeout(Duration::from_millis(50)).is_ok();
        let _ = tx_proceed.send(());
        submitter.join().unwrap();
        if !returned_early {
            rx_unreg
                .recv_timeout(Duration::from_secs(5))
                .expect("unregister must return once the in-flight callback finishes");
        }
        unreg.join().unwrap();

        assert!(
            !returned_early && !state.saw_destroyed.load(Ordering::SeqCst),
            "XTaskQueueUnregisterMonitor returned before the in-flight monitor callback finished \
             (returned_early={returned_early}, saw_destroyed={})",
            state.saw_destroyed.load(Ordering::SeqCst)
        );
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, std::ptr::null_mut(), Some(noop)),
            S_OK
        );
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
        XTaskQueueCloseHandle(q);
    }

    #[test]
    fn unregister_monitor_skips_unstarted_siblings_and_handles_reentrant_self_unregister() {
        use std::sync::Barrier;

        extern "system" fn noop(_: *mut c_void, _: bool) {}

        struct SiblingState {
            m2_token: AtomicU64,
            m2_destroyed: AtomicBool,
            m2_calls: AtomicU32,
            m1_calls: AtomicU32,
            m1_token: AtomicU64,
        }
        extern "system" fn m1_cb(context: *mut c_void, queue: *const Queue, _: u32) {
            let state = unsafe { &*context.cast::<SiblingState>() };
            if state.m1_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                XTaskQueueUnregisterMonitor(queue, state.m2_token.load(Ordering::SeqCst));
                state.m2_destroyed.store(true, Ordering::SeqCst);
                type Unreg = extern "system" fn(This, *const Queue, u64);
                slot::<Unreg>(0xc0)(&OBJECT, queue, state.m1_token.load(Ordering::SeqCst));
                assert_eq!(
                    XTaskQueueSubmitDelayedCallback(
                        queue,
                        WORK,
                        0,
                        std::ptr::null_mut(),
                        Some(noop)
                    ),
                    S_OK
                );
            }
        }
        extern "system" fn m2_cb(context: *mut c_void, _: *const Queue, _: u32) {
            let state = unsafe { &*context.cast::<SiblingState>() };
            state.m2_calls.fetch_add(1, Ordering::SeqCst);
        }

        let mut q = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q), S_OK);
        let state = SiblingState {
            m2_token: AtomicU64::new(0),
            m2_destroyed: AtomicBool::new(false),
            m2_calls: AtomicU32::new(0),
            m1_calls: AtomicU32::new(0),
            m1_token: AtomicU64::new(0),
        };
        let ctx = std::ptr::from_ref(&state).cast_mut().cast();
        let (mut tok1, mut tok2) = (0u64, 0u64);
        assert_eq!(
            XTaskQueueRegisterMonitor(q, ctx, Some(m1_cb), &mut tok1),
            S_OK
        );
        assert_eq!(
            XTaskQueueRegisterMonitor(q, ctx, Some(m2_cb), &mut tok2),
            S_OK
        );
        state.m1_token.store(tok1, Ordering::SeqCst);
        state.m2_token.store(tok2, Ordering::SeqCst);

        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, std::ptr::null_mut(), Some(noop)),
            S_OK
        );
        assert_eq!(state.m1_calls.load(Ordering::SeqCst), 1);
        assert!(state.m2_destroyed.load(Ordering::SeqCst));
        assert_eq!(
            state.m2_calls.load(Ordering::SeqCst),
            0,
            "unregistered sibling monitor must not run from a stale snapshot"
        );
        assert_eq!(
            XTaskQueueSubmitDelayedCallback(q, WORK, 0, std::ptr::null_mut(), Some(noop)),
            S_OK
        );
        assert_eq!(state.m1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.m2_calls.load(Ordering::SeqCst), 0);
        XTaskQueueCloseHandle(q);

        struct DualState {
            token: AtomicU64,
            both_in: Barrier,
            allow_exit: Barrier,
            finished: AtomicU32,
            ext_saw_finished: AtomicU32,
        }
        extern "system" fn dual_cb(context: *mut c_void, queue: *const Queue, _: u32) {
            let s = unsafe { &*context.cast::<DualState>() };
            s.both_in.wait();
            XTaskQueueUnregisterMonitor(queue, s.token.load(Ordering::SeqCst));
            s.allow_exit.wait();
            s.finished.fetch_add(1, Ordering::SeqCst);
        }

        let mut q2 = std::ptr::null();
        assert_eq!(XTaskQueueCreate(0, 0, &mut q2), S_OK);
        let dual = DualState {
            token: AtomicU64::new(0),
            both_in: Barrier::new(3),
            allow_exit: Barrier::new(3),
            finished: AtomicU32::new(0),
            ext_saw_finished: AtomicU32::new(0),
        };
        let dual_ctx = std::ptr::from_ref(&dual).cast_mut().cast();
        let mut tok = 0u64;
        assert_eq!(
            XTaskQueueRegisterMonitor(q2, dual_ctx, Some(dual_cb), &mut tok),
            S_OK
        );
        dual.token.store(tok, Ordering::SeqCst);

        let q2_addr = q2 as usize;
        let dual_addr = dual_ctx as usize;
        let t1 = std::thread::spawn(move || {
            assert_eq!(
                XTaskQueueSubmitDelayedCallback(
                    q2_addr as *const Queue,
                    WORK,
                    0,
                    std::ptr::null_mut(),
                    Some(noop)
                ),
                S_OK
            );
        });
        let t2 = std::thread::spawn(move || {
            assert_eq!(
                XTaskQueueSubmitDelayedCallback(
                    q2_addr as *const Queue,
                    WORK,
                    0,
                    std::ptr::null_mut(),
                    Some(noop)
                ),
                S_OK
            );
        });

        dual.both_in.wait();
        let (tx_ext, rx_ext) = std::sync::mpsc::channel();
        let ext = std::thread::spawn(move || {
            XTaskQueueUnregisterMonitor(q2_addr as *const Queue, tok);
            let s = unsafe { &*(dual_addr as *const DualState) };
            s.ext_saw_finished
                .store(s.finished.load(Ordering::SeqCst), Ordering::SeqCst);
            let _ = tx_ext.send(());
        });
        let ext_early = rx_ext.recv_timeout(Duration::from_millis(50)).is_ok();
        dual.allow_exit.wait();
        t1.join().unwrap();
        t2.join().unwrap();
        if !ext_early {
            rx_ext
                .recv_timeout(Duration::from_secs(5))
                .expect("external unregister must unblock after both callbacks return");
        }
        ext.join().unwrap();

        assert!(
            !ext_early,
            "external unregister returned while callbacks were still active"
        );
        assert_eq!(
            dual.ext_saw_finished.load(Ordering::SeqCst),
            2,
            "external unregister must observe both concurrent callbacks finished"
        );
        XTaskQueueCloseHandle(q2);
    }
}

#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_gdk() {
        assert_layout!(AsyncBlock, 56, { queue: 0, context: 8, callback: 16, internal: 24 });
        assert_layout!(ProviderData, 32, { block: 0, buffer_size: 8, buffer: 16, context: 24 });
    }
}
