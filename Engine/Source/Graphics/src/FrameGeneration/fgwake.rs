use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, SetWaitableTimer, TIMER_ALL_ACCESS,
    WaitForSingleObject,
};

pub(crate) const FINE: Duration = Duration::from_millis(2);

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FG_WAKE");
        if on {
            tracing::info!("frame generation: pictures are shown by the card's fence and a fine timer (LEILA_FG_WAKE=1)");
        }
        on
    })
}

pub(crate) fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::FG_WAKE)
}

pub(crate) struct Waker {
    event: Option<HANDLE>,
    timer: Option<HANDLE>,
    asked: u64,
}

impl Waker {
    pub(crate) fn new() -> Waker {
        unsafe {
            Waker {
                event: CreateEventW(None, false, false, None).ok(),
                timer: CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok(),
                asked: 0,
            }
        }
    }

    pub(crate) fn fine(&self) -> bool {
        self.timer.is_some()
    }

    pub(crate) fn until(&self, at: Instant) -> bool {
        let Some(timer) = self.timer else { return false };
        let left = at.saturating_duration_since(Instant::now()).min(FINE);
        let due = -((left.as_nanos() / 100) as i64);
        if due == 0 {
            return true;
        }
        unsafe {
            if SetWaitableTimer(timer, &due, 0, None, None, false).is_err() {
                return false;
            }
            WaitForSingleObject(timer, 20);
        }
        true
    }

    pub(crate) fn made(&mut self, fence: &ID3D12Fence, value: u64) -> bool {
        let Some(event) = self.event else { return false };
        unsafe {
            if self.asked != value {
                if fence.SetEventOnCompletion(value, event).is_err() {
                    return false;
                }
                self.asked = value;
            }
            WaitForSingleObject(event, 2);
        }
        true
    }

    pub(crate) fn forget(&mut self) {
        self.asked = 0;
    }
}

impl Drop for Waker {
    fn drop(&mut self) {
        for handle in [self.event, self.timer].into_iter().flatten() {
            let _ = unsafe { CloseHandle(handle) };
        }
    }
}

#[derive(Clone, Copy)]
struct Way {
    frame: u64,
    tick: Option<Instant>,
    present: Instant,
    made: Option<Instant>,
}

#[derive(Default, Clone, Copy)]
struct Mean {
    sum: f64,
    n: u32,
}

impl Mean {
    fn add(&mut self, from: Instant, to: Instant) {
        self.sum += to.saturating_duration_since(from).as_secs_f64() * 1e3;
        self.n += 1;
    }

    fn of(self) -> f64 {
        self.sum / f64::from(self.n.max(1))
    }
}

#[derive(Default)]
struct Counts {
    since: Option<Instant>,
    ways: [Option<Way>; 4],
    before_present: Mean,
    to_made: Mean,
    to_first: Mean,
    to_own: Mean,
    whole: Mean,
    late: Mean,
    latest: f64,
    last: Option<Instant>,
    steps: Mean,
    uneven: Mean,
}

static COUNTS: Mutex<Option<Counts>> = Mutex::new(None);
static WAITED: AtomicU8 = AtomicU8::new(2);

fn with(f: impl FnOnce(&mut Counts)) {
    f(COUNTS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default());
}

pub(crate) fn asked(frame: u64, tick: Option<Instant>, now: Instant) {
    with(|c| c.ways[(frame % 4) as usize] = Some(Way { frame, tick, present: now, made: None }));
}

pub(crate) fn made(frame: u64, now: Instant) {
    with(|c| {
        if let Some(way) = c.ways[(frame % 4) as usize].as_mut().filter(|w| w.frame == frame) {
            way.made.get_or_insert(now);
        }
    });
}

pub(crate) fn shown(frame: u64, (place, of): (u32, u32), due: Instant, step: Duration, now: Instant) {
    with(|c| {
        let way = c.ways[(frame % 4) as usize].filter(|w| w.frame == frame);
        if let Some(Way { tick, present, made: Some(made), .. }) = way {
            if place == 0 {
                c.to_made.add(present, made);
                c.to_first.add(made, now);
                if let Some(tick) = tick {
                    c.before_present.add(tick, present);
                }
            }
            if place == of {
                c.to_own.add(made, now);
                if let Some(tick) = tick {
                    c.whole.add(tick, now);
                }
            }
        }
        if place != 0 {
            c.late.add(due, now);
            c.latest = c.latest.max(now.saturating_duration_since(due).as_secs_f64() * 1e3);
        }
        if let Some(last) = c.last.replace(now) {
            let gap = now.saturating_duration_since(last);
            if gap < Duration::from_millis(250) {
                c.steps.add(last, now);
                c.uneven.sum += gap.abs_diff(step).as_secs_f64() * 1e3;
                c.uneven.n += 1;
            }
        }
        let since = *c.since.get_or_insert(now);
        let way = u8::from(on());
        let was = WAITED.swap(way, Relaxed);
        if (was != way && was != 2) || now.duration_since(since) >= Duration::from_secs(5) {
            if c.steps.n >= 20 {
                let (tick, whole) = if c.whole.n == 0 {
                    (String::new(), String::new())
                } else {
                    (
                        format!("from the tick that reads the pad to the title's present {:.1} ms, ", c.before_present.of()),
                        format!(", {:.1} ms after its tick began", c.whole.of()),
                    )
                };
                tracing::info!(
                    "frame generation, on time ({}), {}x: {tick}from the present to made on the card {:.1} ms, to the \
                     first picture {:.2}; the title's own picture {:.1} ms after made{whole}; {} pictures {:.2} ms apart, {:.2} ms off an even step, {:.2} \
                     ms after their time, at most {:.1}",
                    if was == 1 { "fence and timer" } else { "looked at" },
                    of + 1,
                    c.to_made.of(),
                    c.to_first.of(),
                    c.to_own.of(),
                    c.steps.n,
                    c.steps.of(),
                    c.uneven.of(),
                    c.late.of(),
                    c.latest,
                );
            }
            *c = Counts { since: Some(now), ways: c.ways, last: c.last, ..Counts::default() };
        }
    });
}

pub(crate) fn calm_start() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_FG_CALM_START");
        tracing::info!(on, "frame generation: starts only with whole frames after a loading screen (LEILA_FG_CALM_START)");
        on
    })
}

const LOAD: Duration = Duration::from_millis(700);
const STOOD: Duration = Duration::from_millis(1500);
const WHOLE: u32 = 4;
const WAIT_MOST: Duration = Duration::from_secs(3);

pub(crate) type Look = ([f32; 3], [f32; 3]);

fn jumped((at, forward): Look, (to, turned): Look) -> bool {
    let far: f32 = (0..3).map(|i| (to[i] - at[i]).powi(2)).sum();
    let along: f32 = (0..3).map(|i| forward[i] * turned[i]).sum();
    !(far < 15.0 * 15.0 && along > 0.5)
}

#[derive(Default)]
pub(crate) struct Calm {
    settled: bool,
    last: Option<Instant>,
    without: Option<Instant>,
    began: Option<Instant>,
    whole: u32,
    look: Option<Look>,
}

impl Calm {
    pub(crate) fn settled(&self) -> bool {
        self.settled
    }

    pub(crate) fn frame(&mut self, look: Option<Look>, now: Instant) -> bool {
        let stood = self.last.replace(now).is_some_and(|last| now.saturating_duration_since(last) >= STOOD);
        let Some(look) = look else {
            let without = *self.without.get_or_insert(now);
            if stood || now.saturating_duration_since(without) >= LOAD {
                *self = Calm { last: self.last, without: self.without, ..Calm::default() };
            }
            self.whole = 0;
            self.look = None;
            return self.settled;
        };
        self.without = None;
        if stood {
            *self = Calm { last: self.last, ..Calm::default() };
        }
        if self.settled {
            return true;
        }
        let began = *self.began.get_or_insert(now);
        let steady = self.look.replace(look).is_none_or(|last| !jumped(last, look));
        self.whole = if steady { self.whole + 1 } else { 0 };
        self.settled = self.whole > WHOLE || now.saturating_duration_since(began) >= WAIT_MOST;
        self.settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOK: Look = ([0.0; 3], [0.0, 1.0, 0.0]);

    fn at(x: f32) -> Option<Look> {
        Some(([x, 0.0, 0.0], LOOK.1))
    }

    #[test]
    fn pictures_start_after_whole_frames_without_a_jump() {
        let (t, step) = (Instant::now(), Duration::from_millis(50));
        let mut calm = Calm::default();
        let mut now = t;
        let mut give = |calm: &mut Calm, look: Option<Look>| {
            now += step;
            calm.frame(look, now)
        };
        assert_eq!([0.0, 1.0, 2.0, 3.0, 4.0, 5.0].map(|x| give(&mut calm, at(x))), [false, false, false, false, true, true]);
        give(&mut calm, None);
        give(&mut calm, None);
        assert!(give(&mut calm, at(900.0)));
        for _ in 0..20 {
            give(&mut calm, None);
        }
        for look in [at(0.0), at(1.0), at(2.0), at(500.0), at(501.0), at(502.0), None, at(503.0), at(504.0), at(505.0), at(506.0)] {
            assert!(!give(&mut calm, look));
        }
        assert!(give(&mut calm, at(507.0)));
    }

    #[test]
    fn the_wait_for_a_calm_scene_has_an_end() {
        let t = Instant::now();
        let mut calm = Calm::default();
        let frames = (0..200u32).position(|i| calm.frame(at(i as f32 * 100.0), t + Duration::from_millis(50) * i));
        assert_eq!(frames, Some(60));
        assert!(!calm.frame(at(0.0), t + Duration::from_secs(60)));
    }

    #[test]
    fn a_turn_and_a_way_too_far_are_jumps() {
        assert!(!jumped(LOOK, ([5.0, 5.0, 1.0], [0.6, 0.8, 0.0])));
        assert!(jumped(LOOK, ([20.0, 0.0, 0.0], LOOK.1)));
        assert!(jumped(LOOK, (LOOK.0, [1.0, 0.0, 0.0])));
        assert!(jumped(LOOK, ([f32::NAN; 3], LOOK.1)));
    }

    #[test]
    fn the_fine_wait_ends_at_its_time_and_not_before() {
        let waker = Waker::new();
        if !waker.fine() {
            eprintln!("no fine timer here");
            return;
        }
        let mut worst = Duration::ZERO;
        let mut sum = Duration::ZERO;
        for _ in 0..200 {
            let at = Instant::now() + Duration::from_micros(700);
            assert!(waker.until(at));
            let now = Instant::now();
            assert!(now + Duration::from_micros(30) >= at, "woke early");
            let late = now.saturating_duration_since(at);
            worst = worst.max(late);
            sum += late;
        }
        eprintln!("late by {:?} on average, at most {worst:?}", sum / 200);
        assert!(waker.until(Instant::now()));
    }

    #[test]
    fn a_way_is_counted_from_its_tick_to_its_own_picture() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let frame = 1 << 40;
        asked(frame, Some(t), t + ms(70));
        made(frame, t + ms(100));
        made(frame, t + ms(105));
        with(|c| {
            let way = c.ways[(frame % 4) as usize].unwrap();
            assert_eq!((way.frame, way.made), (frame, Some(t + ms(100))));
            c.whole = Mean::default();
        });
        shown(frame, (3, 3), t + ms(137), ms(12), t + ms(138));
        with(|c| assert!(c.whole.n == 1 && (c.whole.of() - 138.0).abs() < 1e-6));
    }
}
