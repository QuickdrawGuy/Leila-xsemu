#![allow(non_snake_case)]

use std::hint::spin_loop;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    WaitForSingleObject as host_wait_for_single_object,
    WaitForSingleObjectEx as host_wait_for_single_object_ex,
};

use crate::{HleModule, hle_export, runtime};

#[unsafe(naked)]
extern "system" fn Sleep(_ms: u32) {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym sleep_from)
}

extern "system" fn sleep_from(ms: u32, caller: usize) {
    let place = runtime::main_image()
        .and_then(|base| caller.checked_sub(base))
        .unwrap_or(0);
    if paces_sound(ms) {
        pacer();
    }
    let exact = (1..=EXACT_SLEEP_MAX_MS).contains(&ms) && sleep_exact();
    let look = look(place, ms);
    let sleep = || {
        leila_gpu::framewaits::title_sleep(place, ms, || {
            if !look.is_some_and(|l| hand_over(l, ms)) && !(exact && exact_sleep(ms)) {
                unsafe { windows_sys::Win32::System::Threading::Sleep(ms) }
            }
        });
    };
    if leila_gpu::framewaits::waits_on() {
        leila_gpu::framewaits::title_wait(0, place, sleep);
    } else {
        sleep();
    }
}

fn place_of(caller: usize) -> usize {
    runtime::main_image().and_then(|base| caller.checked_sub(base)).unwrap_or(0)
}

#[unsafe(naked)]
extern "system" fn recorded_WaitForSingleObject(_handle: HANDLE, _ms: u32) -> u32 {
    core::arch::naked_asm!("mov r8, [rsp]", "jmp {from}", from = sym wait_from)
}

extern "system" fn wait_from(handle: HANDLE, ms: u32, caller: usize) -> u32 {
    leila_gpu::framewaits::title_wait(1, place_of(caller), || unsafe {
        host_wait_for_single_object(handle, ms)
    })
}

#[unsafe(naked)]
extern "system" fn recorded_WaitForSingleObjectEx(_handle: HANDLE, _ms: u32, _alertable: i32) -> u32 {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {from}", from = sym wait_ex_from)
}

extern "system" fn wait_ex_from(handle: HANDLE, ms: u32, alertable: i32, caller: usize) -> u32 {
    leila_gpu::framewaits::title_wait(2, place_of(caller), || unsafe {
        host_wait_for_single_object_ex(handle, ms, alertable)
    })
}

extern "system" fn recorded_WaitForMultipleObjects(
    count: u32,
    handles: *const HANDLE,
    all: i32,
    ms: u32,
) -> u32 {
    leila_gpu::framewaits::title_wait(3, 0, || unsafe {
        windows_sys::Win32::System::Threading::WaitForMultipleObjects(count, handles, all, ms)
    })
}

const EXACT_SLEEP_MAX_MS: u32 = 20;

fn sleep_exact() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_SLEEP_EXACT").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("LEILA_SLEEP_EXACT=1: short title sleeps use a high-resolution timer");
        }
        on
    })
}

struct ExactTimer(HANDLE);

impl Drop for ExactTimer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

thread_local! {
    static EXACT_TIMER: ExactTimer = ExactTimer(unsafe {
        windows_sys::Win32::System::Threading::CreateWaitableTimerExW(
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::System::Threading::CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            0x1F_0003,
        )
    });
}

fn exact_sleep(ms: u32) -> bool {
    timer_or(ms * 1_000, None)
}

fn timer_or(us: u32, event: Option<HANDLE>) -> bool {
    EXACT_TIMER
        .try_with(|timer| {
            if timer.0.is_null() {
                return false;
            }
            let due = -(i64::from(us) * 10);
            unsafe {
                windows_sys::Win32::System::Threading::SetWaitableTimer(
                    timer.0,
                    &due,
                    0,
                    None,
                    std::ptr::null(),
                    0,
                ) != 0
                    && match event {
                        None => host_wait_for_single_object(timer.0, u32::MAX) == 0,
                        Some(event) => {
                            let both = [event, timer.0];
                            windows_sys::Win32::System::Threading::WaitForMultipleObjects(2, both.as_ptr(), 0, u32::MAX) <= 1
                        }
                    }
            }
        })
        .unwrap_or(false)
}

const SLEEP_STUB: usize = 0x92_eca0;
const LOOKS: [(usize, u32); 2] = [(0x23c_f729, 1), (0x12_073e, 2)];
const STREAM_LOOKS: [usize; 6] = [0x1e1_011f, 0x1e1_018f, 0x1e1_01d7, 0x1e1_0287, 0x1c8_2ba3, 0x1c8_2c00];
const SHORT_LOOK_US: u32 = 800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Partner(usize),
    Stream,
}

fn looks_right(byte: impl Fn(usize) -> u8) -> bool {
    let dword = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| byte(at + i)));
    let calls = |ret: usize| byte(ret - 5) == 0xe8 && ret.wrapping_add_signed(dword(ret - 4) as i32 as isize) == SLEEP_STUB;
    [0x48, 0xff, 0x25].iter().enumerate().all(|(i, &b)| byte(SLEEP_STUB + i) == b)
        && LOOKS.iter().all(|&(at, ms)| calls(at) && byte(at - 10) == 0xb9 && dword(at - 9) == ms)
        && STREAM_LOOKS.iter().all(|&at| calls(at))
}

fn hand_over_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if leila_core::switch::off("LEILA_LOAD_HANDOVER") {
            tracing::info!("loading hand-over: off (LEILA_LOAD_HANDOVER)");
            return false;
        }
        let right = crate::vehicle::status_play_state().is_some()
            && runtime::main_image().is_some_and(|base| {
                looks_right(|at| unsafe { ((base + at) as *const u8).read_volatile() })
            });
        tracing::info!(on = right, "loading hand-over: the main and the drawing thread wake each other (LEILA_LOAD_HANDOVER)");
        right
    })
}

fn look(place: usize, ms: u32) -> Option<Look> {
    let look = look_at(place, ms)?;
    (leila_gpu::reflex::stands_still() && hand_over_on()).then_some(look)
}

fn look_at(place: usize, ms: u32) -> Option<Look> {
    if let Some(i) = LOOKS.iter().position(|&(at, _)| at == place) {
        return (ms == LOOKS[i].1).then_some(Look::Partner(i));
    }
    (ms == 1 && STREAM_LOOKS.contains(&place)).then_some(Look::Stream)
}

struct HandOver {
    wake: [HANDLE; 2],
    left: [std::sync::atomic::AtomicU64; 2],
    clock: Instant,
}
unsafe impl Send for HandOver {}
unsafe impl Sync for HandOver {}

const DID_SOMETHING_US: u64 = 100;

impl HandOver {
    fn new() -> Option<Self> {
        let wake = [(); 2].map(|()| unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null())
        });
        (!wake.contains(&std::ptr::null_mut())).then(|| Self { wake, left: Default::default(), clock: Instant::now() })
    }

    fn now(&self) -> u64 {
        self.clock.elapsed().as_micros() as u64 + 1
    }

    fn sleep(&self, me: usize, ms: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.now().saturating_sub(self.left[me].load(Relaxed)) >= DID_SOMETHING_US {
            unsafe { windows_sys::Win32::System::Threading::SetEvent(self.wake[1 - me]) };
        }
        let slept = timer_or(ms * 1_000 - (1_000 - SHORT_LOOK_US), Some(self.wake[me])) || {
            unsafe { host_wait_for_single_object(self.wake[me], ms) <= WAIT_TIMEOUT }
        };
        self.left[me].store(self.now(), Relaxed);
        slept
    }
}

fn hand_over(look: Look, ms: u32) -> bool {
    static PAIR: OnceLock<Option<HandOver>> = OnceLock::new();
    match look {
        Look::Partner(me) => PAIR.get_or_init(HandOver::new).as_ref().is_some_and(|p| p.sleep(me, ms)),
        Look::Stream => timer_or(SHORT_LOOK_US, None),
    }
}

fn in_menu() -> bool {
    crate::vehicle::status_play_state() == Some(crate::vehicle::PlayState::Menu)
}

const MAX_WAIT_SPIN_US: u32 = 200;

const WAIT_POLL_INTERVAL: Duration = Duration::from_micros(1);

fn parse_wait_spin_us(raw: Option<&str>) -> u32 {
    raw.and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0)
        .min(MAX_WAIT_SPIN_US)
}

fn wait_spin_us() -> u32 {
    static SPIN_US: OnceLock<u32> = OnceLock::new();
    *SPIN_US.get_or_init(|| {
        let raw = std::env::var("LEILA_WAIT_SPIN_US").ok();
        let requested = raw
            .as_deref()
            .and_then(|value| value.trim().parse::<u32>().ok());
        let spin_us = parse_wait_spin_us(raw.as_deref());

        if let Some(requested) = requested {
            if requested > MAX_WAIT_SPIN_US {
                tracing::warn!(
                    requested_us = requested,
                    max_us = MAX_WAIT_SPIN_US,
                    "LEILA_WAIT_SPIN_US was clamped"
                );
            }
        } else if raw.is_some() {
            tracing::warn!("invalid LEILA_WAIT_SPIN_US; wait polling remains disabled");
        }

        if spin_us != 0 {
            tracing::info!(
                spin_us,
                "opt-in title wait polling enabled (non-alertable single-object waits)"
            );
        }
        spin_us
    })
}

#[inline]
fn wait_with_spin(timeout_ms: u32, spin_us: u32, mut wait: impl FnMut(u32) -> u32) -> u32 {
    if timeout_ms == 0 || spin_us == 0 {
        return wait(timeout_ms);
    }

    let deadline = Instant::now() + Duration::from_micros(u64::from(spin_us));
    let mut first_poll = true;
    loop {
        if !first_poll && Instant::now() >= deadline {
            break;
        }
        first_poll = false;

        let result = wait(0);
        if result != WAIT_TIMEOUT {
            return result;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }

        let next_poll = now + WAIT_POLL_INTERVAL;
        while {
            let now = Instant::now();
            now < next_poll && now < deadline
        } {
            spin_loop();
        }
    }

    wait(timeout_ms)
}

#[inline]
fn wait_ex_with_spin(
    timeout_ms: u32,
    spin_us: u32,
    alertable: i32,
    mut wait: impl FnMut(u32, i32) -> u32,
) -> u32 {
    if alertable != 0 {
        return wait(timeout_ms, alertable);
    }

    wait_with_spin(timeout_ms, spin_us, |timeout| wait(timeout, alertable))
}

extern "system" fn WaitForSingleObject(handle: HANDLE, timeout_ms: u32) -> u32 {
    wait_with_spin(timeout_ms, wait_spin_us(), |timeout| unsafe {
        host_wait_for_single_object(handle, timeout)
    })
}

extern "system" fn WaitForSingleObjectEx(handle: HANDLE, timeout_ms: u32, alertable: i32) -> u32 {
    wait_ex_with_spin(
        timeout_ms,
        wait_spin_us(),
        alertable,
        |timeout, alertable| unsafe { host_wait_for_single_object_ex(handle, timeout, alertable) },
    )
}

thread_local! {
    static SHORT: std::cell::Cell<(u32, u64, Option<std::time::Instant>)> =
        const { std::cell::Cell::new((0, 0, None)) };
}

static PACERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const PACER_START: u32 = 100;
const PACER_CHECK: u32 = 600;
const PACER_BUSY_BELOW: u64 = 30;
const PACER_PLACES: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PacerStep {
    Count,
    Start,
    Check,
    Done,
}

fn pacer_step(n: u32) -> PacerStep {
    match n {
        PACER_START => PacerStep::Start,
        PACER_CHECK => PacerStep::Check,
        n if n > PACER_CHECK => PacerStep::Done,
        _ => PacerStep::Count,
    }
}

fn busy_percent(cpu: u64, wall: u64) -> u64 {
    cpu.saturating_mul(100) / wall.max(1)
}

fn take_place(
    places: &'static std::sync::atomic::AtomicU32,
    put: impl FnOnce() -> Option<super::audio::SoundClass>,
) -> Option<super::audio::SoundClass> {
    use std::sync::atomic::Ordering::Relaxed;
    places
        .fetch_update(Relaxed, Relaxed, |n| (n < PACER_PLACES).then_some(n + 1))
        .ok()?;
    let Some(class) = put() else {
        places.fetch_sub(1, Relaxed);
        return None;
    };
    Some(class.holding(places))
}

fn paces_sound(ms: u32) -> bool {
    (1..=2).contains(&ms)
}

fn pacer() {
    let (n, cpu, at) = SHORT.get();
    let n = n.saturating_add(1);
    match pacer_step(n) {
        PacerStep::Done => return,
        PacerStep::Start => {
            SHORT.set((n, thread_cpu(), Some(std::time::Instant::now())));
            return;
        }
        PacerStep::Count => {
            SHORT.set((n, cpu, at));
            return;
        }
        PacerStep::Check => SHORT.set((n, cpu, at)),
    }
    if !super::audio::sound_threads() {
        return;
    }
    let Some(at) = at else { return };
    let wall = (at.elapsed().as_nanos() / 100) as u64;
    let busy = busy_percent(thread_cpu().saturating_sub(cpu), wall);
    let class = busy < PACER_BUSY_BELOW
        && super::audio::join_sound_class_once(|| take_place(&PACERS, super::audio::sound_class));
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    tracing::info!(
        thread,
        busy_percent = busy,
        class,
        "a thread of the title sleeps 1 and 2 ms over and over (sound class if `class`)"
    );
}

#[cfg(windows)]
fn thread_cpu() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut made, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
    unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut made,
            &mut ended,
            &mut kernel,
            &mut user,
        )
    };
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    ticks(kernel) + ticks(user)
}

#[cfg(not(windows))]
fn thread_cpu() -> u64 {
    0
}

pub(crate) fn module() -> HleModule {
    leila_gpu::frame::tell_menu(in_menu);
    let mut exports = vec![hle_export!(Sleep)];
    if wait_spin_us() != 0 {
        exports.push(hle_export!(WaitForSingleObject));
        exports.push(hle_export!(WaitForSingleObjectEx));
    } else if leila_gpu::framewaits::waits_on() {
        let mut one = hle_export!(WaitForSingleObject);
        one.address = recorded_WaitForSingleObject as *const () as usize;
        let mut ex = hle_export!(WaitForSingleObjectEx);
        ex.address = recorded_WaitForSingleObjectEx as *const () as usize;
        let mut many = hle_export!(WaitForSingleObject);
        many.name = "WaitForMultipleObjects";
        many.address = recorded_WaitForMultipleObjects as *const () as usize;
        exports.extend([one, ex, many]);
    }

    HleModule {
        name: "waits",
        dlls: &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-synch-*"],
        exports,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent,
    };

    #[test]
    fn the_hand_over_acts_only_at_its_places_with_their_calls_in_order() {
        assert_eq!(look_at(0x23c_f729, 1), Some(Look::Partner(0)));
        assert_eq!(look_at(0x12_073e, 2), Some(Look::Partner(1)));
        assert_eq!(look_at(0x12_073e, 1), None);
        assert_eq!((look_at(0x1c8_2c00, 1), look_at(0x1c8_2c00, 3), look_at(0x5000, 1)), (Some(Look::Stream), None, None));

        let mut code = std::collections::HashMap::new();
        let mut put = |at: usize, bytes: &[u8]| bytes.iter().enumerate().for_each(|(i, &b)| drop(code.insert(at + i, b)));
        put(SLEEP_STUB, &[0x48, 0xff, 0x25]);
        for (at, ms) in LOOKS.into_iter().chain(STREAM_LOOKS.map(|at| (at, 1))) {
            put(at - 10, &[0xb9]);
            put(at - 9, &ms.to_le_bytes());
            put(at - 5, &[0xe8]);
            put(at - 4, &((SLEEP_STUB as i64 - at as i64) as i32).to_le_bytes());
        }
        let read = |code: &std::collections::HashMap<usize, u8>, at| code.get(&at).copied().unwrap_or(0);
        assert!(looks_right(|at| read(&code, at)));
        *code.get_mut(&(0x1c8_2c00 - 4)).unwrap() ^= 1;
        assert!(!looks_right(|at| read(&code, at)));
    }

    #[test]
    fn a_partner_is_woken_by_work_only_and_a_lost_wake_ends_in_time() {
        let pair = HandOver::new().unwrap();
        std::thread::sleep(Duration::from_millis(1));
        let began = Instant::now();
        assert!(pair.sleep(0, 2));
        assert!(began.elapsed() < Duration::from_millis(250));
        let told = |of: usize| unsafe { host_wait_for_single_object(pair.wake[of], 0) } == WAIT_OBJECT_0;
        assert!(told(1));
        pair.left[0].store(pair.now() + 1_000_000, std::sync::atomic::Ordering::Relaxed);
        assert!(pair.sleep(0, 1));
        assert!(!told(1), "a look without work wakes nobody");
        pair.left[1].store(0, std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1));
        assert!(pair.sleep(1, 2));
        assert!(told(0));
    }

    #[test]
    fn spin_setting_is_off_by_default_and_bounded() {
        assert_eq!(parse_wait_spin_us(None), 0);
        assert_eq!(parse_wait_spin_us(Some("0")), 0);
        assert_eq!(parse_wait_spin_us(Some(" 50 ")), 50);
        assert_eq!(parse_wait_spin_us(Some("200")), 200);
        assert_eq!(parse_wait_spin_us(Some("201")), MAX_WAIT_SPIN_US);
        assert_eq!(parse_wait_spin_us(Some("not-a-number")), 0);
    }

    #[test]
    fn signaled_poll_result_is_returned_without_a_second_wait() {
        let mut calls = Vec::new();
        let result = wait_with_spin(100, 50, |timeout| {
            calls.push(timeout);
            WAIT_OBJECT_0
        });

        assert_eq!(result, WAIT_OBJECT_0);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn zero_timeout_is_not_extended_by_the_spin_window() {
        let mut calls = Vec::new();
        let result = wait_with_spin(0, 50, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [0]);
    }

    #[test]
    fn disabled_spin_uses_the_original_timeout_once() {
        let mut calls = Vec::new();
        let result = wait_with_spin(17, 0, |timeout| {
            calls.push(timeout);
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [17]);
    }

    #[test]
    fn final_wait_keeps_the_callers_original_timeout() {
        for original_timeout in [17, u32::MAX] {
            let mut calls = Vec::new();
            let result = wait_with_spin(original_timeout, 1, |timeout| {
                calls.push(timeout);
                if timeout == 0 {
                    WAIT_TIMEOUT
                } else {
                    WAIT_OBJECT_0
                }
            });

            assert_eq!(result, WAIT_OBJECT_0);
            assert_eq!(calls.first(), Some(&0));
            assert_eq!(calls.last(), Some(&original_timeout));
        }
    }

    #[test]
    fn non_timeout_statuses_are_returned_without_retrying() {
        for status in [0x80, u32::MAX] {
            let mut calls = 0;
            let result = wait_with_spin(17, 50, |_| {
                calls += 1;
                status
            });

            assert_eq!(result, status);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn alertable_waits_bypass_polling() {
        let mut calls = Vec::new();
        let result = wait_ex_with_spin(17, 50, 1, |timeout, alertable| {
            calls.push((timeout, alertable));
            WAIT_TIMEOUT
        });

        assert_eq!(result, WAIT_TIMEOUT);
        assert_eq!(calls, [(17, 1)]);
    }

    #[test]
    fn auto_reset_event_poll_consumes_the_signal_exactly_once() {
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        assert_ne!(unsafe { SetEvent(event) }, 0);

        let result = wait_ex_with_spin(u32::MAX, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);

        assert_eq!(
            unsafe { host_wait_for_single_object(event, 0) },
            WAIT_TIMEOUT
        );
        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn abandoned_mutex_result_is_returned_and_ownership_is_granted_once() {
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, std::ptr::null()) };
        assert!(!mutex.is_null());

        let mutex_handle = mutex as usize;
        let owner = std::thread::spawn(move || {
            assert_eq!(
                unsafe { host_wait_for_single_object(mutex_handle as HANDLE, u32::MAX) },
                WAIT_OBJECT_0
            );
        });
        owner.join().expect("mutex owner thread");

        let mut calls = Vec::new();
        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| {
            calls.push(timeout);
            unsafe { host_wait_for_single_object_ex(mutex, timeout, alertable) }
        });

        assert_eq!(result, 0x80);
        assert_eq!(calls, [0]);
        assert_ne!(unsafe { ReleaseMutex(mutex) }, 0);
        assert_ne!(unsafe { CloseHandle(mutex) }, 0);
    }

    #[test]
    fn signal_after_the_spin_window_is_seen_by_the_final_wait() {
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());

        let signal_handle = event as usize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            assert_ne!(unsafe { SetEvent(signal_handle as HANDLE) }, 0);
        });

        let result = wait_ex_with_spin(1_000, 50, 0, |timeout, alertable| unsafe {
            host_wait_for_single_object_ex(event, timeout, alertable)
        });
        assert_eq!(result, WAIT_OBJECT_0);
        signaler.join().expect("event signaler thread");

        assert_ne!(unsafe { CloseHandle(event) }, 0);
    }

    #[test]
    fn only_1_and_2_ms_sleeps_count_as_pacing() {
        use super::paces_sound;
        assert!(!paces_sound(0));
        assert!(paces_sound(1));
        assert!(paces_sound(2));
        assert!(!paces_sound(3));
        assert!(!paces_sound(u32::MAX));
    }

    #[test]
    fn pacer_counts_starts_at_100_decides_at_600_then_stops() {
        use super::{PacerStep, pacer_step};
        assert_eq!(pacer_step(1), PacerStep::Count);
        assert_eq!(pacer_step(99), PacerStep::Count);
        assert_eq!(pacer_step(100), PacerStep::Start);
        assert_eq!(pacer_step(101), PacerStep::Count);
        assert_eq!(pacer_step(599), PacerStep::Count);
        assert_eq!(pacer_step(600), PacerStep::Check);
        assert_eq!(pacer_step(601), PacerStep::Done);
        assert_eq!(pacer_step(u32::MAX), PacerStep::Done);
    }

    #[test]
    fn pacer_busy_share_is_in_percent_and_never_divides_by_zero() {
        use super::{PACER_BUSY_BELOW, busy_percent};
        assert_eq!(busy_percent(29, 100), 29);
        assert!(busy_percent(29, 100) < PACER_BUSY_BELOW);
        assert!(busy_percent(30, 100) >= PACER_BUSY_BELOW);
        assert_eq!(busy_percent(5, 0), 500);
        assert_eq!(busy_percent(u64::MAX, 1), u64::MAX);
    }

    #[test]
    fn pacer_places_stop_at_three_and_a_refused_thread_gives_its_place_back() {
        use super::super::audio::SoundClass;
        use super::{PACER_PLACES, take_place};
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        static PLACES: AtomicU32 = AtomicU32::new(0);
        assert!(take_place(&PLACES, || None).is_none());
        assert!(take_place(&PLACES, || None).is_none());
        assert_eq!(PLACES.load(Relaxed), 0);
        let held: Vec<_> = (0..PACER_PLACES)
            .map(|_| take_place(&PLACES, || Some(SoundClass::fake(|_| {}))).unwrap())
            .collect();
        assert_eq!(PLACES.load(Relaxed), PACER_PLACES);
        assert!(take_place(&PLACES, || panic!("full")).is_none());
        assert_eq!(PLACES.load(Relaxed), PACER_PLACES);
        drop(held);
        assert_eq!(PLACES.load(Relaxed), 0);
    }

    #[test]
    fn a_thread_already_in_the_sound_class_joins_once_and_takes_no_pacer_place() {
        use super::super::audio::{SoundClass, join_sound_class_once};
        use super::take_place;
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        static PLACES: AtomicU32 = AtomicU32::new(0);
        static JOINED: AtomicU32 = AtomicU32::new(0);
        fn put() -> Option<SoundClass> {
            JOINED.fetch_add(1, SeqCst);
            Some(SoundClass::fake(|_| {}))
        }
        std::thread::spawn(|| {
            assert!(join_sound_class_once(put));
            assert!(join_sound_class_once(|| take_place(&PLACES, put)));
            assert_eq!(JOINED.load(SeqCst), 1);
            assert_eq!(PLACES.load(SeqCst), 0);
        })
        .join()
        .unwrap();
        std::thread::spawn(|| {
            assert!(join_sound_class_once(|| take_place(&PLACES, put)));
            assert!(join_sound_class_once(put));
            assert_eq!(JOINED.load(SeqCst), 2);
            assert_eq!(PLACES.load(SeqCst), 1);
        })
        .join()
        .unwrap();
        assert_eq!(PLACES.load(SeqCst), 0);
    }

    #[test]
    fn pacer_places_and_sound_class_are_given_back_when_the_thread_exits() {
        use super::super::audio::{SoundClass, keep_sound_class};
        use super::{PACER_PLACES, take_place};
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        static PLACES: AtomicU32 = AtomicU32::new(0);
        static LEFT: AtomicU32 = AtomicU32::new(0);
        fn take() -> bool {
            take_place(&PLACES, || {
                Some(SoundClass::fake(|_| {
                    LEFT.fetch_add(1, SeqCst);
                }))
            })
            .map(keep_sound_class)
            .is_some()
        }
        for _ in 0..PACER_PLACES * 4 {
            std::thread::spawn(|| {
                assert!(take());
            })
            .join()
            .unwrap();
        }
        assert_eq!(PLACES.load(SeqCst), 0);
        assert_eq!(LEFT.load(SeqCst), PACER_PLACES * 4);
    }
}
