#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

const TIMEOUT: HRESULT = S_FALSE;
const ORIGIN: u32 = 0;
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

static TITLE_RATE_PATCH_FAILED: AtomicBool = AtomicBool::new(false);

pub fn decline_coupled_interval() {
    TITLE_RATE_PATCH_FAILED.store(true, Ordering::Relaxed);
}

fn asked() -> Option<Duration> {
    if TITLE_RATE_PATCH_FAILED.load(Ordering::Relaxed) {
        return None;
    }
    static ASKED: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let spec = std::env::var("LEILA_FRAME_INTERVAL_MS").ok()?;
        let ms = parse_ms(&spec);
        match ms {
            Some(d) => tracing::info!(interval = ?d, "frame interval of ours in place of the title's (LEILA_FRAME_INTERVAL_MS)"),
            None => tracing::warn!(spec, "LEILA_FRAME_INTERVAL_MS: expected milliseconds from 0 to 1000; the title's interval kept"),
        }
        ms
    })
}

fn parse_ms(spec: &str) -> Option<Duration> {
    let ms = spec.trim().parse::<f64>().ok().filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))?;
    Some(Duration::from_nanos((ms * 1e6).round() as u64))
}

struct Clock {
    start: Instant,
    interval: Duration,
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn interval_override() -> Option<Duration> {
    static OVERRIDE: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let us = std::env::var("LEILA_FRAME_INTERVAL_US").ok()?.trim().parse::<u64>().ok()?;
        let interval = (1_000..=1_000_000).contains(&us).then(|| Duration::from_micros(us));
        match interval {
            Some(interval) => tracing::info!(?interval, "LEILA_FRAME_INTERVAL_US: frame interval overridden"),
            None => tracing::warn!(us, "LEILA_FRAME_INTERVAL_US outside 1000..=1000000: ignored"),
        }
        interval
    })
}

fn interval_from_draws() -> Option<u64> {
    static LEAST: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *LEAST.get_or_init(|| {
        let spec = std::env::var("LEILA_FRAME_INTERVAL_DRAWS").ok()?;
        let least = spec.trim().parse::<u64>().ok();
        match least {
            Some(least) => tracing::info!(least, "the asked frame interval only for frames of that many draws or more (LEILA_FRAME_INTERVAL_DRAWS)"),
            None => tracing::warn!(spec, "LEILA_FRAME_INTERVAL_DRAWS: expected a number of draws; ignored"),
        }
        least
    })
}

const THIRTIETH: Duration = Duration::from_micros(33_333);

const FEW_IN_A_ROW: u64 = 30;

fn by_draws(few: u64, fast: Duration) -> Duration {
    if few >= FEW_IN_A_ROW { THIRTIETH.max(fast) } else { fast }
}

pub(crate) fn frame_drew(draws: u64) {
    let (Some(least), Some(fast)) = (interval_from_draws(), asked().or_else(interval_override)) else {
        return;
    };
    static FEW: AtomicU64 = AtomicU64::new(u64::MAX / 2);
    let few = if draws < least {
        FEW.fetch_add(1, Ordering::Relaxed) + 1
    } else {
        FEW.store(0, Ordering::Relaxed);
        0
    };
    let wanted = by_draws(few, fast);
    let mut clock = clock();
    let Some(c) = clock.as_mut() else { return };
    if c.interval == wanted {
        return;
    }
    let first = LAST.iter().map(|t| t.load(Ordering::Relaxed)).max().unwrap_or(0);
    *c = Clock { start: Instant::now(), interval: wanted, first };
    tracing::info!(interval = ?wanted, draws, "frame interval by the frame's draws (LEILA_FRAME_INTERVAL_DRAWS)");
}

pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    period: u32,
    flags: u32,
) -> HRESULT {
    let asked_by_title = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let interval = asked().or_else(interval_override).unwrap_or(asked_by_title);
    tracing::info!(?interval, title = ?asked_by_title, period, flags, "frame interval");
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

pub(crate) fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn test_advance() {
    FRAME.fetch_add(1, Ordering::Relaxed);
}

static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: asked().or_else(interval_override).unwrap_or(SIXTIETH),
        first: 0,
    });
    if c.interval.is_zero() {
        let tick = last(kind).load(Ordering::Relaxed) + 1;
        return (tick, Duration::ZERO);
    }
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    static SLEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*SLEEP.get_or_init(|| std::env::var_os("LEILA_LATE_WAITS").is_some_and(|v| v == "1"))
        && limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let _called = crate::timeline::span("the title's frame wait");
    let hr = if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    pace::waited(kind, timeout_ms, flags, hr, wait.min(limit));
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        pace::begun();
        #[cfg(windows)]
        crate::chain::origin(crate::queue::presented());
        if !token.is_null() {
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::debug!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait"
    );
    hr
}

mod pace {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const BANDS: [f64; 6] = [12.0, 20.0, 28.0, 38.0, 55.0, 70.0];

    struct Stats {
        since: Instant,
        last: Option<Instant>,
        last_ms: f64,
        bands: [u32; 7],
        sum_ms: f64,
        max_ms: f64,
        n: u32,
        alternations: u32,
    }

    static STATS: Mutex<Option<Stats>> = Mutex::new(None);

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("LEILA_TIMER_LOG").is_ok_and(|v| v.trim() == "1"))
    }

    struct Waits {
        since: Instant,
        by: Vec<((u32, u32, u32, &'static str), u32, Duration)>,
    }

    static WAITS: Mutex<Option<Waits>> = Mutex::new(None);

    pub(super) fn waited(kind: u32, timeout_ms: u32, flags: u32, hr: super::HRESULT, slept: Duration) {
        if !on() {
            return;
        }
        let ended = match (hr == super::TIMEOUT, slept.is_zero()) {
            (true, _) => "timed out",
            (false, true) => "at once",
            (false, false) => "slept to the tick",
        };
        let key = (kind, timeout_ms, flags, ended);
        let now = Instant::now();
        let mut waits = WAITS.lock().unwrap_or_else(|e| e.into_inner());
        let w = waits.get_or_insert_with(|| Waits { since: now, by: Vec::new() });
        match w.by.iter_mut().find(|(k, ..)| *k == key) {
            Some((_, n, sum)) => {
                *n += 1;
                *sum += slept;
            }
            None => w.by.push((key, 1, slept)),
        }
        if now - w.since >= Duration::from_secs(5) {
            let list = w
                .by
                .iter()
                .map(|((kind, timeout_ms, flags, ended), n, sum)| {
                    format!("kind {kind} time-out {timeout_ms} ms flags {flags:#x} {ended}: {n}, {:.1} ms slept", sum.as_secs_f64() * 1e3)
                })
                .collect::<Vec<_>>()
                .join("; ");
            tracing::info!("frame waits in the last 5 s: {list}");
            w.since = now;
            w.by.clear();
        }
    }

    pub(super) fn begun() {
        if !on() {
            return;
        }
        let now = Instant::now();
        let mut stats = STATS.lock().unwrap_or_else(|e| e.into_inner());
        let s = stats.get_or_insert_with(|| Stats {
            since: now,
            last: None,
            last_ms: 0.0,
            bands: [0; 7],
            sum_ms: 0.0,
            max_ms: 0.0,
            n: 0,
            alternations: 0,
        });
        if let Some(last) = s.last.replace(now) {
            let ms = (now - last).as_secs_f64() * 1e3;
            let band = BANDS.iter().position(|&edge| ms < edge).unwrap_or(BANDS.len());
            s.bands[band] += 1;
            s.sum_ms += ms;
            s.max_ms = s.max_ms.max(ms);
            if s.n > 0 && (ms < 20.0 && s.last_ms > 28.0 || ms > 28.0 && s.last_ms < 20.0) {
                s.alternations += 1;
            }
            s.last_ms = ms;
            s.n += 1;
        }
        if now - s.since >= Duration::from_secs(5) && s.n > 0 {
            tracing::info!(
                frames = s.n,
                mean_ms = format_args!("{:.2}", s.sum_ms / f64::from(s.n)),
                max_ms = format_args!("{:.1}", s.max_ms),
                bands = ?s.bands,
                alternations = s.alternations,
                "frame pacing: times between frame beginnings (bands <12, <20, <28, <38, <55, <70, more ms)"
            );
            s.since = now;
            s.bands = [0; 7];
            s.sum_ms = 0.0;
            s.max_ms = 0.0;
            s.n = 0;
            s.alternations = 0;
        }
    }
}

mod pause_idle {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    static PROBE: OnceLock<fn() -> bool> = OnceLock::new();
    static ACTIVE: AtomicBool = AtomicBool::new(false);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Config {
        pub(super) after: Duration,
        pub(super) interval: Duration,
        pub(super) fps: u32,
    }

    pub(super) fn parse_config(secs: Option<&str>, fps: Option<&str>) -> Option<Config> {
        let secs = secs?.trim().parse::<u64>().ok()?;
        if secs == 0 {
            return None;
        }
        let fps = fps
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(5)
            .clamp(1, 30);
        Some(Config {
            after: Duration::from_secs(secs),
            interval: Duration::from_micros(1_000_000 / u64::from(fps)),
            fps,
        })
    }

    fn config() -> Option<Config> {
        static CFG: OnceLock<Option<Config>> = OnceLock::new();
        *CFG.get_or_init(|| {
            let secs = std::env::var("LEILA_PAUSE_IDLE_SECS").ok();
            let fps = std::env::var("LEILA_PAUSE_IDLE_FPS").ok();
            let cfg = parse_config(secs.as_deref(), fps.as_deref());
            if let Some(cfg) = cfg {
                tracing::info!(
                    after_secs = cfg.after.as_secs(),
                    target_fps = cfg.fps,
                    "pause-menu idle power-saver enabled (LEILA_PAUSE_IDLE_SECS=0 disables)"
                );
            }
            cfg
        })
    }

    #[derive(Default)]
    pub(super) struct State {
        paused_since: Option<Instant>,
        last_input: Option<Instant>,
        last_present: Option<Instant>,
        active: bool,
        entered_at: Option<Instant>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Step {
        Normal,
        Resumed(&'static str, Duration),
        Throttle { entered: bool, deadline: Instant },
    }

    impl State {
        pub(super) fn note_input(&mut self, now: Instant) -> Option<Duration> {
            self.last_input = Some(now);
            self.last_present = None;
            if self.active {
                self.active = false;
                Some(
                    self.entered_at
                        .take()
                        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t)),
                )
            } else {
                None
            }
        }

        pub(super) fn evaluate(&mut self, paused: bool, now: Instant, cfg: Config) -> Step {
            if !paused {
                self.paused_since = None;
                self.last_present = None;
                if self.active {
                    self.active = false;
                    let slept = self
                        .entered_at
                        .take()
                        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                    return Step::Resumed("unpaused", slept);
                }
                return Step::Normal;
            }
            let since = *self.paused_since.get_or_insert(now);
            let idle_from = self.last_input.map_or(since, |inp| inp.max(since));
            if now.saturating_duration_since(idle_from) < cfg.after {
                self.last_present = None;
                if self.active {
                    self.active = false;
                    let slept = self
                        .entered_at
                        .take()
                        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
                    return Step::Resumed("input", slept);
                }
                return Step::Normal;
            }
            let entered = !self.active;
            if entered {
                self.active = true;
                self.entered_at = Some(now);
            }
            let base = self.last_present.unwrap_or(now);
            Step::Throttle {
                entered,
                deadline: base + cfg.interval,
            }
        }
    }

    struct Gate {
        state: Mutex<State>,
        wake: Condvar,
    }

    fn gate() -> &'static Gate {
        static GATE: OnceLock<Gate> = OnceLock::new();
        GATE.get_or_init(|| Gate {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        })
    }

    pub(super) fn set_probe(probe: fn() -> bool) {
        let _ = PROBE.set(probe);
    }

    pub(super) fn active() -> bool {
        ACTIVE.load(Ordering::Acquire)
    }

    pub(super) fn note_input() {
        if config().is_none() {
            return;
        }
        let g = gate();
        let mut s = g.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slept) = s.note_input(Instant::now()) {
            ACTIVE.store(false, Ordering::Release);
            drop(s);
            g.wake.notify_all();
            tracing::info!(
                slept_s = slept.as_secs(),
                reason = "input",
                "pause-menu idle power-saver resumed"
            );
        }
    }

    pub(super) fn pace() {
        let Some(cfg) = config() else { return };
        let Some(&probe) = PROBE.get() else { return };
        let paused = probe();
        let g = gate();
        let mut s = g.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match s.evaluate(paused, now, cfg) {
            Step::Normal => {
                ACTIVE.store(false, Ordering::Release);
            }
            Step::Resumed(reason, slept) => {
                ACTIVE.store(false, Ordering::Release);
                drop(s);
                tracing::info!(
                    slept_s = slept.as_secs(),
                    reason,
                    "pause-menu idle power-saver resumed"
                );
            }
            Step::Throttle { entered, deadline } => {
                ACTIVE.store(true, Ordering::Release);
                if entered {
                    tracing::info!(
                        after_secs = cfg.after.as_secs(),
                        target_fps = cfg.fps,
                        "pause-menu idle power-saver engaged (LEILA_PAUSE_IDLE_SECS=0 disables)"
                    );
                }
                while s.active {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let slice = (deadline - now).min(Duration::from_millis(50));
                    let (guard, _) = g.wake.wait_timeout(s, slice).unwrap_or_else(|e| e.into_inner());
                    s = guard;
                    if !s.active {
                        return;
                    }
                    if !probe() {
                        s.active = false;
                        s.paused_since = None;
                        s.last_present = None;
                        ACTIVE.store(false, Ordering::Release);
                        let slept = s.entered_at.take().map_or(Duration::ZERO, |t| t.elapsed());
                        drop(s);
                        tracing::info!(
                            slept_s = slept.as_secs(),
                            reason = "unpaused",
                            "pause-menu idle power-saver resumed"
                        );
                        return;
                    }
                }
                if s.active {
                    s.last_present = Some(Instant::now());
                }
            }
        }
    }
}

pub fn set_pause_probe(probe: fn() -> bool) {
    pause_idle::set_probe(probe);
}

pub fn note_input_activity() {
    pause_idle::note_input();
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pause_idle_active() -> bool {
    pause_idle::active()
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pace_pause_idle() {
    pause_idle::pace();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_milliseconds() {
        assert_eq!(parse_ms("16.667"), Some(Duration::from_micros(16_667)));
        assert_eq!(parse_ms(" 8.333 "), Some(Duration::from_micros(8_333)));
        assert_eq!(parse_ms("0"), Some(Duration::ZERO));
        assert_eq!(parse_ms("-1"), None);
        assert_eq!(parse_ms("1001"), None);
        assert_eq!(parse_ms("NaN"), None);
        assert_eq!(parse_ms("fast"), None);
    }

    #[test]
    fn few_draws_in_a_row_give_the_titles_interval_back() {
        let sixty = Duration::from_micros(16_667);
        assert_eq!(by_draws(0, sixty), sixty);
        assert_eq!(by_draws(FEW_IN_A_ROW - 1, sixty), sixty);
        assert_eq!(by_draws(FEW_IN_A_ROW, sixty), THIRTIETH);
        assert_eq!(by_draws(u64::MAX / 2, sixty), THIRTIETH);
        assert_eq!(by_draws(FEW_IN_A_ROW, Duration::ZERO), THIRTIETH);
        let twentieth = Duration::from_millis(50);
        assert_eq!(by_draws(FEW_IN_A_ROW, twentieth), twentieth);
    }

    #[test]
    fn waits_end_on_ticks_and_count_frames() {
        let null = std::ptr::null();
        assert_eq!(set_interval(null, null, 2_000, 1, 0), S_OK);
        let mut first = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut first), S_OK);
        let before = Instant::now();
        let mut second = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut second), S_OK);
        assert!(second > first);
        assert!(before.elapsed() <= Duration::from_millis(500));
        assert_eq!(wait(null, 0, 0, std::ptr::null(), 0, &mut second), TIMEOUT);
        let mut early = 0;
        let flags = TOKEN_ON_TIMEOUT;
        assert_eq!(
            wait(null, 0, 0, std::ptr::null(), flags, &mut early),
            TIMEOUT
        );
        let mut next = 0;
        assert_eq!(wait(null, 0, 1_000, std::ptr::null(), 0, &mut next), S_OK);
        assert!(early == second + 1 && next == early + 1);
        assert!(LAST[0].load(Ordering::Relaxed) >= 2);

        const FLIP: u32 = 2;
        assert_eq!(set_interval(null, null, 60_000, 3, 0), S_OK);
        let mut token = 0;
        let mut four = || -> Vec<u64> {
            (0..4)
                .map(|_| {
                    let _ = wait(null, 0, 0, std::ptr::null(), TOKEN_ON_TIMEOUT, &mut token);
                    assert_eq!(
                        wait(null, FLIP, u32::MAX, std::ptr::null(), 0, &mut token),
                        S_OK
                    );
                    LAST[2].load(Ordering::Relaxed)
                })
                .collect()
        };
        let mut flips = four();
        for _ in 0..10 {
            if flips.windows(2).all(|w| w[1] == w[0] + 1) {
                break;
            }
            flips = four();
        }
        assert!(flips.windows(2).all(|w| w[1] == w[0] + 1), "{flips:?}");
        let (tick, _) = next_tick(FLIP);
        assert!(tick > flips[3]);
    }

    #[test]
    fn pause_idle_parses_config_and_throttles_only_after_idle_seconds() {
        assert_eq!(pause_idle::parse_config(None, None), None);
        assert_eq!(pause_idle::parse_config(Some("0"), Some("5")), None);
        assert_eq!(pause_idle::parse_config(Some("bad"), Some("5")), None);
        let cfg = pause_idle::parse_config(Some("15"), None).unwrap();
        assert_eq!(cfg.after, Duration::from_secs(15));
        assert_eq!(cfg.fps, 5);
        assert_eq!(cfg.interval, Duration::from_millis(200));
        assert_eq!(pause_idle::parse_config(Some("10"), Some("0")).unwrap().fps, 1);
        assert_eq!(pause_idle::parse_config(Some("10"), Some("120")).unwrap().fps, 30);

        let mut s = pause_idle::State::default();
        let t0 = Instant::now();
        assert_eq!(s.evaluate(false, t0, cfg), pause_idle::Step::Normal);
        let t_pause = t0 + Duration::from_secs(1);
        assert_eq!(s.evaluate(true, t_pause, cfg), pause_idle::Step::Normal);
        assert_eq!(
            s.evaluate(true, t_pause + Duration::from_secs(14), cfg),
            pause_idle::Step::Normal
        );
        assert_eq!(s.note_input(t_pause + Duration::from_secs(10)), None);
        assert_eq!(
            s.evaluate(true, t_pause + Duration::from_secs(24), cfg),
            pause_idle::Step::Normal
        );
        let t_engage = t_pause + Duration::from_secs(25);
        assert_eq!(
            s.evaluate(true, t_engage, cfg),
            pause_idle::Step::Throttle {
                entered: true,
                deadline: t_engage + cfg.interval,
            }
        );
        assert!(matches!(
            s.evaluate(true, t_engage + Duration::from_millis(200), cfg),
            pause_idle::Step::Throttle { entered: false, .. }
        ));
        let slept = s.note_input(t_engage + Duration::from_secs(30));
        assert_eq!(slept, Some(Duration::from_secs(30)));
        assert_eq!(
            s.evaluate(true, t_engage + Duration::from_secs(31), cfg),
            pause_idle::Step::Normal
        );
        let t_re = t_engage + Duration::from_secs(50);
        assert!(matches!(
            s.evaluate(true, t_re, cfg),
            pause_idle::Step::Throttle { entered: true, .. }
        ));
        assert_eq!(
            s.evaluate(false, t_re + Duration::from_secs(12), cfg),
            pause_idle::Step::Resumed("unpaused", Duration::from_secs(12))
        );
    }
}
