#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::{Condvar, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    value: AtomicU64,
    flags: u32,
    waiters: Mutex<Vec<(u64, usize)>>,
    changed: Condvar,
    asked: AtomicU64,
    #[cfg(test)]
    blocked: std::sync::atomic::AtomicUsize,
}

fn fence<'a>(this: This) -> &'a Fence {
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        changed: Condvar::new(),
        asked: AtomicU64::new(0),
        #[cfg(test)]
        blocked: std::sync::atomic::AtomicUsize::new(0),
    });
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

type WakeAddress = unsafe extern "system" fn(*const c_void);
type WaitAddress = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;

struct AddressWait {
    wake: Option<WakeAddress>,
    wait: Option<WaitAddress>,
}

fn address_wait() -> &'static AddressWait {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    static API: OnceLock<AddressWait> = OnceLock::new();
    API.get_or_init(|| {
        let name = windows::core::w!("api-ms-win-core-synch-l1-2-0.dll");
        unsafe {
            let mut module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(name.as_ptr());
            }
            if module.is_null() {
                return AddressWait { wake: None, wait: None };
            }
            type Procedure = unsafe extern "system" fn() -> isize;
            AddressWait {
                wake: GetProcAddress(module, c"WakeByAddressAll".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WakeAddress>(proc)),
                wait: GetProcAddress(module, c"WaitOnAddress".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WaitAddress>(proc)),
            }
        }
    })
}

pub(crate) fn wake_address(addr: *const c_void) {
    if let Some(wake) = address_wait().wake {
        unsafe { wake(addr) };
    }
}

pub unsafe fn wait_on_address(addr: *const c_void, cmp: *const c_void, size: usize, timeout_ms: u32) -> bool {
    if let Some(wait) = address_wait().wait {
        unsafe { wait(addr, cmp, size, timeout_ms) != 0 }
    } else {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(timeout_ms)));
        false
    }
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}

pub(crate) struct FenceRef(usize);

impl FenceRef {
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}
pub(crate) fn asked(this: This, value: u64) {
    fence(this).asked.fetch_max(value, Ordering::AcqRel);
}

#[cfg(test)]
pub(crate) fn covers(this: This, value: u64) -> bool {
    fence(this).signal_coming(value)
}

fn asked_settle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FENCE_ASKED_SETTLE");
        if on {
            tracing::info!(
                "fences: a CPU wait a queue signal covers waits for that signal, not every flight (LEILA_FENCE_ASKED_SETTLE)"
            );
        }
        on
    })
}

const NULL_EVENT_SPIN: std::time::Duration = std::time::Duration::from_micros(20);

const NULL_EVENT_SLICE: std::time::Duration = std::time::Duration::from_millis(2);

fn spin_until(mut ready: impl FnMut() -> bool, budget: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        if ready() {
            return true;
        }
        if start.elapsed() >= budget {
            return false;
        }
        for _ in 0..32 {
            std::hint::spin_loop();
        }
    }
}

extern "system" fn completed(this: This) -> u64 {
    let _zone = leila_tracy::zone_fine!("fence: completed value");
    fence(this).value.load(Ordering::Acquire)
}
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
impl Fence {
    fn wait_null_event_with(&self, value: u64, settle: impl FnOnce()) -> HRESULT {
        if self.value.load(Ordering::Acquire) >= value {
            return S_OK;
        }
        settle();
        let waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        self.blocked.fetch_add(1, Ordering::Relaxed);
        let _waiters = self
            .changed
            .wait_while(waiters, |_| self.value.load(Ordering::Acquire) < value)
            .unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        self.blocked.fetch_sub(1, Ordering::Relaxed);
        S_OK
    }

    fn signal_coming(&self, value: u64) -> bool {
        self.asked.load(Ordering::Acquire) >= value
    }

    fn wait_null_event_asked(&self, value: u64, drain: impl FnOnce(), settle: impl FnOnce()) -> HRESULT {
        if self.value.load(Ordering::Acquire) >= value {
            return S_OK;
        }
        drain();
        if spin_until(|| self.value.load(Ordering::Acquire) >= value, NULL_EVENT_SPIN) {
            return S_OK;
        }
        let mut settle = Some(settle);
        let mut settle_unless_coming = || {
            if !self.signal_coming(value)
                && let Some(settle) = settle.take()
            {
                settle();
            }
        };
        settle_unless_coming();
        let mut waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        self.blocked.fetch_add(1, Ordering::Relaxed);
        loop {
            let (guard, slept) = self
                .changed
                .wait_timeout_while(waiters, NULL_EVENT_SLICE, |_| self.value.load(Ordering::Acquire) < value)
                .unwrap_or_else(|e| e.into_inner());
            waiters = guard;
            if !slept.timed_out() {
                break;
            }
            if !self.signal_coming(value) {
                #[cfg(test)]
                self.blocked.fetch_sub(1, Ordering::Relaxed);
                drop(waiters);
                settle_unless_coming();
                waiters = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
                #[cfg(test)]
                self.blocked.fetch_add(1, Ordering::Relaxed);
            }
        }
        #[cfg(test)]
        self.blocked.fetch_sub(1, Ordering::Relaxed);
        drop(waiters);
        S_OK
    }
}

extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = leila_tracy::zone!("fence: SetEventOnCompletion");
    let fence = fence(this);
    if event.is_null() {
        if asked_settle() {
            let late = crate::host::late();
            return fence.wait_null_event_asked(
                value,
                || {
                    if late {
                        crate::submitahead::drain(crate::submitahead::Drain::Fence);
                    }
                },
                || {
                    if late {
                        crate::host::settle_for_fence();
                    }
                },
            );
        }
        return fence.wait_null_event_with(value, || {
            if crate::host::late() {
                crate::submitahead::drain(crate::submitahead::Drain::Fence);
                crate::host::settle_for_fence();
            }
        });
    }
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        set_event(event as usize);
        return S_OK;
    }
    waiters.push((value, event as usize));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
pub(crate) fn set(this: This, value: u64) {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if value < fence.value.load(Ordering::Acquire) {
        fence.asked.fetch_min(value, Ordering::AcqRel);
    }
    fence.value.store(value, Ordering::Release);
    wake_address((&raw const fence.value).cast());
    crate::framewaits::reached(this as usize, value);
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= value;
        if reached {
            set_event(event);
            #[cfg(feature = "diagnostics")]
            crate::copystat::fence_set(event);
        }
        !reached
    });
    drop(waiters);
    fence.changed.notify_all();
}
pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    crate::queue::release_held(false, crate::queue::Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const ();
    f[8] = completed as *const ();
    f[9] = set_event_on_completion as *const ();
    f[10] = signal as *const ();
    f[11] = creation_flags as *const ();
    f[12] = gpu_address as *const ();
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    struct TestFence(This);
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut out: This = std::ptr::null();
            let hr = create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out);
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            Self(out)
        }

        fn ptr(&self) -> This {
            self.0
        }

        fn wait_until_blocked(&self, count: usize) {
            let fence = fence(self.0);
            let start = std::time::Instant::now();
            loop {
                let waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
                let blocked = fence.blocked.load(Ordering::Relaxed);
                drop(waiters);
                if blocked == count {
                    return;
                }
                assert!(
                    start.elapsed() < HANG_GUARD,
                    "{blocked} waiters blocked after {HANG_GUARD:?}, wanted {count}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    const HANG_GUARD: Duration = Duration::from_secs(120);

    struct Waiter {
        target: u64,
        returned: mpsc::Receiver<HRESULT>,
    }

    impl Waiter {
        fn spawn(f: &Arc<TestFence>, target: u64) -> Self {
            let f = Arc::clone(f);
            let (send, returned) = mpsc::channel();
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                let _ = send.send(hr);
            });
            Self { target, returned }
        }

        fn assert_blocked(&self) {
            assert!(
                matches!(self.returned.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "the waiter for {} returned before the fence reached it",
                self.target
            );
        }

        fn assert_returns_ok(&self) {
            match self.returned.recv_timeout(HANG_GUARD) {
                Ok(hr) => assert_eq!(hr, S_OK),
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "the waiter for {} still blocked {HANG_GUARD:?} after the fence reached it",
                    self.target
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("the waiter for {} panicked", self.target)
                }
            }
        }

        fn short_while() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let f = TestFence::new(5);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 3, std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let waiter = Waiter::spawn(&f, 5);
        f.wait_until_blocked(1);

        set(f.ptr(), 3);
        Waiter::short_while();
        waiter.assert_blocked();

        set(f.ptr(), 5);
        waiter.assert_returns_ok();
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let w3 = Waiter::spawn(&f, 3);
        let w5a = Waiter::spawn(&f, 5);
        let w5b = Waiter::spawn(&f, 5);
        f.wait_until_blocked(3);

        set(f.ptr(), 3);
        w3.assert_returns_ok();
        Waiter::short_while();
        w5a.assert_blocked();
        w5b.assert_blocked();

        set(f.ptr(), 5);
        w5a.assert_returns_ok();
        w5b.assert_returns_ok();
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_with(7, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let hr = fence(f.ptr()).wait_null_event_with(target, || {
                std::thread::yield_now();
            });
            assert_eq!(hr, S_OK);
            signaller.join().unwrap();
        }
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(1);
        let ev_already = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let ev_later = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 1, ev_already), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(f.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        set(f.ptr(), 4);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 1000) }, WAIT_OBJECT_0);

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }

    #[test]
    fn null_event_covered_by_a_queue_signal_waits_for_it_without_settling() {
        let f = Arc::new(TestFence::new(0));
        asked(f.ptr(), 5);
        let drained = AtomicUsize::new(0);
        let f_s = Arc::clone(&f);
        let signaller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            set(f_s.ptr(), 3);
            std::thread::sleep(Duration::from_millis(5));
            set(f_s.ptr(), 5);
        });
        let hr = fence(f.ptr()).wait_null_event_asked(
            5,
            || {
                drained.fetch_add(1, Ordering::Relaxed);
            },
            || panic!("settled every flight for a value a queue signal covers"),
        );
        assert_eq!(hr, S_OK);
        assert_eq!(drained.load(Ordering::Relaxed), 1);
        assert_eq!(value(f.ptr()), 5);
        signaller.join().unwrap();
    }

    #[test]
    fn null_event_settles_when_no_queue_signal_covers_the_value() {
        let f = TestFence::new(0);
        asked(f.ptr(), 4);
        let settled = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_asked(
            6,
            || {},
            || {
                settled.fetch_add(1, Ordering::Relaxed);
                set(ptr, 6);
            },
        );
        assert_eq!(hr, S_OK);
        assert_eq!(settled.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_rewind_drops_the_covering_signal_and_the_wait_settles_again() {
        let f = Arc::new(TestFence::new(5));
        asked(f.ptr(), 9);
        assert!(fence(f.ptr()).signal_coming(8));
        let settled = Arc::new(AtomicUsize::new(0));
        let (f_w, settled_w) = (Arc::clone(&f), Arc::clone(&settled));
        let waiter = std::thread::spawn(move || {
            let ptr = f_w.ptr();
            fence(ptr).wait_null_event_asked(
                8,
                || {},
                || {
                    settled_w.fetch_add(1, Ordering::Relaxed);
                    set(ptr, 8);
                },
            )
        });
        f.wait_until_blocked(1);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(settled.load(Ordering::Relaxed), 0);
        set(f.ptr(), 2);
        assert!(!fence(f.ptr()).signal_coming(8));
        assert_eq!(waiter.join().unwrap(), S_OK);
        assert_eq!(settled.load(Ordering::Relaxed), 1);
        assert_eq!(value(f.ptr()), 8);
    }

    #[test]
    fn spin_until_ends_at_the_value_or_the_budget() {
        let f = Arc::new(TestFence::new(0));
        let reached = |v: u64| value(f.ptr()) >= v;
        let f_s = Arc::clone(&f);
        let flipper = std::thread::spawn(move || set(f_s.ptr(), 1));
        assert!(spin_until(|| reached(1) || { std::thread::yield_now(); false }, Duration::from_secs(5)));
        flipper.join().unwrap();
        let began = std::time::Instant::now();
        assert!(!spin_until(|| reached(2), NULL_EVENT_SPIN));
        let took = began.elapsed();
        assert!(took >= NULL_EVENT_SPIN && took < Duration::from_millis(250), "{took:?}");
    }

    #[test]
    fn null_event_met_by_the_drain_neither_settles_nor_sleeps() {
        let f = TestFence::new(0);
        asked(f.ptr(), 3);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_asked(3, || set(ptr, 3), || panic!("settled a value already met"));
        assert_eq!(hr, S_OK);
        assert_eq!(fence(ptr).blocked.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn switch_off_null_event_settles_even_when_a_queue_signal_covers_it() {
        if std::env::var_os("LEILA_FENCE_ASKED_SETTLE").is_none() {
            assert!(!asked_settle());
        }
        let f = TestFence::new(0);
        asked(f.ptr(), 9);
        let settled = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = fence(ptr).wait_null_event_with(7, || {
            settled.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settled.load(Ordering::Relaxed), 1);
    }
}
