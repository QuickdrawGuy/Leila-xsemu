#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

const TIMEOUT: HRESULT = S_FALSE;
const ORIGIN: u32 = 0;
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

fn spin_margin() -> Duration {
    static MARGIN: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *MARGIN.get_or_init(|| {
        let us = std::env::var("LEILA_FRAME_SPIN_US")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .min(1_000);
        Duration::from_micros(us)
    })
}

fn sleep_spin_split(wait: Duration, margin: Duration) -> (Duration, Duration) {
    if wait.is_zero() {
        return (Duration::ZERO, Duration::ZERO);
    }
    if margin.is_zero() {
        return (wait, Duration::ZERO);
    }
    if wait > margin {
        (wait - margin, margin)
    } else {
        (Duration::ZERO, wait)
    }
}

fn sleep_wait(wait: Duration) {
    let margin = spin_margin();
    if margin.is_zero() {
        std::thread::sleep(wait);
        return;
    }
    if wait.is_zero() {
        return;
    }
    let Some(deadline) = Instant::now().checked_add(wait) else {
        return;
    };
    let (coarse, _) = sleep_spin_split(wait, margin);
    if !coarse.is_zero() {
        std::thread::sleep(coarse);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

struct Clock {
    start: Instant,
    interval: Duration,
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
static LAST_BEGIN: Mutex<Option<Instant>> = Mutex::new(None);

fn even_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_EVEN_PACING");
        if on {
            tracing::info!(
                "frame pacing: even (a frame begins at least one interval after the last, never sooner to catch up)"
            );
        }
        on
    })
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn interval_us() -> u64 {
    clock().as_ref().map_or(0, |c| c.interval.as_micros() as u64)
}

static TITLE_US: AtomicU32 = AtomicU32::new(0);
static ASKED_FPS: AtomicU32 = AtomicU32::new(0);

fn cap_pacing() -> bool {
    HOLD_CAP.load(Ordering::Relaxed) || cap_pacing_asked()
}

static HOLD_CAP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn hold_cap(chosen: bool) {
    if HOLD_CAP.swap(chosen, Ordering::Relaxed) != chosen && clock().is_some() {
        restart_clock("frame-rate cap held or let go");
    }
}

fn cap_pacing_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FRAME_CAP_PACE");
        if on {
            tracing::info!("frame pacing: the frame clock follows the frame-rate cap as the exact interval");
        }
        on
    })
}

fn paced_with(asked: Duration, cap: u32, on: bool) -> Duration {
    match (on, cap) {
        (true, fps) if fps != 0 => Duration::from_nanos(1_000_000_000 / u64::from(fps)),
        _ => asked,
    }
}

pub fn set_cap(fps: u32) {
    ask_frame_rate(fps);
}

pub fn ask_frame_rate(fps: u32) {
    if ASKED_FPS.swap(fps, Ordering::Relaxed) != fps {
        let initialized = clock().is_some();
        if initialized {
            restart_clock("frame-rate cap changed");
        }
    }
}

fn wanted_interval_for(title_us: u32, asked_fps: u32) -> Duration {
    let title = match title_us {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    match asked_fps {
        fps if fps > 60 => title.min(Duration::from_micros(1_000_000 / u64::from(fps))),
        _ => title,
    }
}

fn wanted_interval() -> Duration {
    let asked = wanted_interval_for(TITLE_US.load(Ordering::Relaxed), ASKED_FPS.load(Ordering::Relaxed));
    paced_with(asked, ASKED_FPS.load(Ordering::Relaxed), cap_pacing())
}

fn restart_clock(why: &str) {
    let interval = wanted_interval();
    let fps = 1.0 / interval.as_secs_f64();
    let title = TITLE_US.load(Ordering::Relaxed);
    tracing::info!(?interval, fps = format_args!("{fps:.1}"), title_us = title, "frame interval: {why}");
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
}

pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    TITLE_US.store(length, Ordering::Relaxed);
    restart_clock("asked by the title");
    S_OK
}

pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn pass_for_test(frames: u64) {
    FRAME.fetch_add(frames, Ordering::Relaxed);
    crate::host::tick();
}

static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

fn next_tick(kind: u32) -> (u64, Duration, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: wanted_interval(),
        first: 0,
    });
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval;
    let interval_ns = interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval_ns + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval_ns;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
        interval,
    )
}
fn even_wait(begun: Option<Instant>, now: Instant, interval: Duration) -> Duration {
    begun.map_or(Duration::ZERO, |b| (b + interval).saturating_duration_since(now))
}

fn even_begin(begun: Option<Instant>, now: Instant, interval: Duration) -> Instant {
    let target = begun.map_or(now, |b| b + interval);
    if now.saturating_duration_since(target) < Duration::from_millis(2) { target } else { now }
}

static MENU_RATE: AtomicU32 = AtomicU32::new(u32::MAX);
static IN_MENU: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();
static MENU_SHOWN: Mutex<Option<Instant>> = Mutex::new(None);

pub fn tell_menu(there: fn() -> bool) {
    let _ = IN_MENU.set(there);
}

pub fn set_menu_rate(rate: u32) {
    MENU_RATE.store(rate.min(1000), Ordering::Relaxed);
}

fn menu_rate_from(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse::<u32>().ok()).filter(|fps| (10..=1000).contains(fps)).unwrap_or(0)
}

pub fn menu_rate() -> u32 {
    match MENU_RATE.load(Ordering::Relaxed) {
        u32::MAX => {
            let rate = menu_rate_from(std::env::var("LEILA_MENU_RATE").ok().as_deref());
            if rate != 0 {
                tracing::info!(rate, "frame pacing: a limit in the start menu and while loading (LEILA_MENU_RATE)");
            }
            let _ = MENU_RATE.compare_exchange(u32::MAX, rate, Ordering::Relaxed, Ordering::Relaxed);
            MENU_RATE.load(Ordering::Relaxed)
        }
        rate => rate,
    }
}

fn menu_wait(rate: u32, shown: Option<Instant>, now: Instant, wait: Duration, limit: Duration) -> Duration {
    if rate == 0 || wait > limit {
        return wait;
    }
    wait.max(even_wait(shown, now, Duration::from_nanos(1_000_000_000 / u64::from(rate))).min(limit))
}

pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    leila_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait, interval) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    let _timed = crate::framewaits::call(if limit < interval {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    let even = origin && even_pacing() && limit >= interval;
    if even {
        let begun = *LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
        wait = even_wait(begun, Instant::now(), interval);
    } else if limit >= wait && tick > last(kind).load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let menu = !origin && limit >= interval && menu_rate() != 0 && IN_MENU.get().is_some_and(|there| there());
    if menu {
        let shown = *MENU_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        wait = menu_wait(menu_rate(), shown, Instant::now(), wait, limit);
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    let hr = if wait > limit {
        sleep_wait(limit);
        TIMEOUT
    } else {
        sleep_wait(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if menu {
            let interval = Duration::from_nanos(1_000_000_000 / u64::from(menu_rate().max(1)));
            let mut shown = MENU_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
            *shown = Some(even_begin(*shown, Instant::now(), interval));
        }
        if even {
            let now = Instant::now();
            let mut begun = LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
            *begun = Some(even_begin(*begun, now, interval));
        }
        S_OK
    };
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        leila_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::cardmem::pressure_tick(frame);
        crate::pager::relief_tick();
        crate::storagelean::tick();
        crate::texjobs::frame();
        crate::stall::start();
        crate::hitch::stands(crate::hitch::Role::Submit);
        crate::reflex::submit_begin();
        if !token.is_null() {
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        unsafe { count.write(0) };
    }
    S_OK
}

static SETTING_RATE: AtomicU32 = AtomicU32::new(u32::MAX);

pub fn set_setting_rate(rate: u32) {
    SETTING_RATE.store(rate.min(1000), Ordering::Relaxed);
}

pub fn target_fps() -> u32 {
    let stored = SETTING_RATE.load(Ordering::Relaxed);
    if stored != u32::MAX {
        return stored;
    }
    static ENV: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| target_fps_from(std::env::var("LEILA_FRAME_RATE").ok().as_deref(), None))
}

fn target_fps_from(requested: Option<&str>, setting: Option<u32>) -> u32 {
    setting
        .or_else(|| requested.and_then(|value| value.trim().parse::<u32>().ok()))
        .map_or(0, |rate| rate.min(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_fps_takes_the_settings_effective_cap_or_the_env_request() {
        assert_eq!(target_fps_from(Some("30"), Some(60)), 60);
        assert_eq!(target_fps_from(None, Some(0)), 0);
        assert_eq!(target_fps_from(Some("30"), None), 30);
        assert_eq!(target_fps_from(Some(" 144 "), None), 144);
        assert_eq!(target_fps_from(Some("0"), None), 0);
        assert_eq!(target_fps_from(Some("5000"), None), 1000);
        assert_eq!(target_fps_from(Some("nonsense"), None), 0);
        assert_eq!(target_fps_from(None, None), 0);

        set_setting_rate(30);
        assert_eq!(target_fps(), 30);
        set_setting_rate(5000);
        assert_eq!(target_fps(), 1000);
    }

    #[test]
    fn the_menu_limit_spaces_pictures_and_never_waits_past_the_time_out() {
        assert_eq!([None, Some("0"), Some("off"), Some("5"), Some(" 60 "), Some("120")].map(menu_rate_from), [0, 0, 0, 0, 60, 120]);
        let ms = Duration::from_millis;
        let now = Instant::now() + ms(1_000);
        let shown = Some(now - ms(4));
        let short = menu_wait(60, shown, now, ms(1), ms(100));
        assert!(short > ms(12) && short < ms(13), "{short:?}");
        assert_eq!(menu_wait(60, shown, now, ms(29), ms(100)), ms(29));
        assert_eq!(menu_wait(0, shown, now, ms(1), ms(100)), ms(1));
        assert_eq!(menu_wait(60, None, now, ms(0), ms(100)), ms(0));
        assert_eq!(menu_wait(60, Some(now - ms(40)), now, ms(0), ms(100)), ms(0));
        assert_eq!(menu_wait(60, shown, now, ms(1), ms(5)), ms(5));
        assert_eq!(menu_wait(60, shown, now, ms(9), ms(5)), ms(9));
    }

    #[test]
    fn the_cap_paces_in_place_of_a_stale_interval() {
        let sixtieth = SIXTIETH;
        assert_eq!(paced_with(sixtieth, 30, true), Duration::from_nanos(33_333_333));
        assert_eq!(paced_with(sixtieth, 40, true), Duration::from_millis(25));
        assert_eq!(paced_with(sixtieth, 120, true), Duration::from_nanos(8_333_333));
        assert_eq!(paced_with(sixtieth, 0, true), sixtieth);
        assert_eq!(paced_with(sixtieth, 40, false), sixtieth);
        assert_eq!(paced_with(sixtieth, 120, false), sixtieth);
    }

    #[test]
    fn even_pacing_never_begins_the_next_frame_sooner_than_an_interval_after_the_last() {
        let interval = Duration::from_micros(33_333);
        let start = Instant::now();
        assert_eq!(even_wait(None, start, interval), Duration::ZERO);
        let began = start;
        assert_eq!(
            even_wait(Some(began), start + Duration::from_millis(10), interval),
            interval - Duration::from_millis(10)
        );
        assert_eq!(even_wait(Some(began), began + Duration::from_millis(45), interval), Duration::ZERO);
        let next = began + interval;
        assert_eq!(
            even_wait(Some(next), next + Duration::from_millis(1), interval),
            interval - Duration::from_millis(1)
        );
        assert_eq!(even_begin(Some(began), began + interval + Duration::from_micros(500), interval), began + interval);
        assert_eq!(even_begin(Some(began), began + interval - Duration::from_micros(200), interval), began + interval);
        let late = began + interval + Duration::from_millis(12);
        assert_eq!(even_begin(Some(began), late, interval), late);
        assert_eq!(even_begin(None, start, interval), start);
    }

    #[test]
    fn a_cap_above_60_shortens_the_title_interval_and_lower_caps_do_not() {
        assert_eq!(wanted_interval_for(16_667, 0), Duration::from_micros(16_667));
        assert_eq!(wanted_interval_for(16_667, 60), Duration::from_micros(16_667));
        assert_eq!(wanted_interval_for(33_333, 60), Duration::from_micros(33_333));
        assert_eq!(wanted_interval_for(0, 30), SIXTIETH);
        assert_eq!(wanted_interval_for(16_667, 120), Duration::from_micros(8333));
        assert_eq!(wanted_interval_for(33_333, 120), Duration::from_micros(8333));
        assert_eq!(wanted_interval_for(8_333, 120), Duration::from_micros(8_333));
        assert_eq!(wanted_interval_for(16_667, 300), Duration::from_micros(3333));
    }

    #[test]
    fn spin_tail_takes_at_most_the_margin() {
        let margin = Duration::from_micros(250);
        assert_eq!(sleep_spin_split(Duration::ZERO, margin), (Duration::ZERO, Duration::ZERO));
        assert_eq!(sleep_spin_split(Duration::from_micros(100), margin), (Duration::ZERO, Duration::from_micros(100)));
        assert_eq!(
            sleep_spin_split(Duration::from_millis(1), margin),
            (Duration::from_micros(750), Duration::from_micros(250))
        );
        assert_eq!(sleep_spin_split(Duration::from_micros(250), margin), (Duration::ZERO, Duration::from_micros(250)));
        assert_eq!(
            sleep_spin_split(Duration::from_millis(1), Duration::ZERO),
            (Duration::from_millis(1), Duration::ZERO)
        );
    }
}
