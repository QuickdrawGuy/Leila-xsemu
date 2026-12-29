use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Mouse;

const FRESH: Duration = Duration::from_millis(40);
const DEADZONE: f32 = 0.20;
const MAX_EVENTS: usize = 1024;

struct Timeline<T>(VecDeque<(Instant, T)>);

impl<T: Copy> Timeline<T> {
    const fn new() -> Self {
        Self(VecDeque::new())
    }

    fn push(&mut self, now: Instant, value: T) {
        if self.0.back().is_some_and(|(at, _)| *at > now) {
            return;
        }
        if self.0.len() == MAX_EVENTS {
            self.0.pop_front();
        }
        self.0.push_back((now, value));
    }

    fn at(&self, time: Instant) -> Option<(Instant, T)> {
        self.0.iter().rev().copied().find(|(at, _)| *at <= time)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Pad {
    pub(super) axes: [f32; 2],
    pub(super) run: u64,
}

impl Pad {
    pub(super) fn engagement(self, shown: Self, axis: usize) -> f32 {
        let (live, base) = (self.axes[axis], shown.axes[axis]);
        if self.run != shown.run || live * base <= 0.0 {
            0.0
        } else {
            ((live.abs() - DEADZONE) / (base.abs() - DEADZONE)).min(1.0)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Look {
    at: Instant,
    run: u64,
    total: [f64; 2],
}

impl Look {
    pub(super) fn new(at: Instant, run: u64, total: [f64; 2]) -> Self {
        Self { at, run, total }
    }
    pub(super) fn since(self, baseline: Self, rendered_at: Instant) -> Option<[f32; 2]> {
        (self.run == baseline.run && self.at > rendered_at && self.at > baseline.at)
            .then(|| std::array::from_fn(|i| (self.total[i] - baseline.total[i]) as f32))
    }
}

pub(super) struct Controller {
    stick: Option<(Instant, [f32; 2])>,
    samples: Timeline<Pad>,
    run: u64,
    last_tick: Option<u32>,
    total: [f64; 2],
    looks: Timeline<Look>,
}

impl Controller {
    pub(super) const fn new() -> Self {
        Self {
            stick: None,
            samples: Timeline::new(),
            run: 0,
            last_tick: None,
            total: [0.0; 2],
            looks: Timeline::new(),
        }
    }

    pub(super) fn pad(&self, now: Instant) -> Pad {
        let axes = self
            .stick
            .filter(|(at, _)| now.saturating_duration_since(*at) < FRESH)
            .map_or([0.0; 2], |(_, axes)| axes);
        Pad {
            axes,
            run: self.run,
        }
    }

    pub(super) fn look_at(&self, cutoff: Instant) -> Option<Look> {
        self.looks.at(cutoff).map(|(_, look)| look)
    }

    fn pad_at(&self, at: Instant) -> Pad {
        self.samples
            .at(at)
            .filter(|(when, _)| at.saturating_duration_since(*when) < FRESH)
            .map_or(Pad::default(), |(_, pad)| pad)
    }

    pub(super) fn set_stick(&mut self, now: Instant, axes: Option<[f32; 2]>) {
        let axes = axes.unwrap_or_default().map(|v| {
            if v.abs() > DEADZONE && v.abs() <= 1.0 {
                v
            } else {
                0.0
            }
        });
        let previous = self.pad(now).axes;
        if previous
            .into_iter()
            .zip(axes)
            .any(|(a, b)| a != b && a * b <= 0.0)
        {
            self.run = self.run.wrapping_add(1);
            self.total = [0.0; 2];
            self.last_tick = None;
            self.looks.0.clear();
        }
        self.stick = Some((now, axes));
        self.samples.push(
            now,
            Pad {
                axes,
                run: self.run,
            },
        );
    }

    pub(super) fn record_look(&mut self, now: Instant, tick: u32, delta: [f32; 2]) {
        let axes = self.pad(now).axes;
        if axes == [0.0; 2] || self.last_tick == Some(tick) {
            return;
        }
        if !delta.iter().all(|v| v.is_finite() && v.abs() < 0.45) {
            return;
        }
        self.last_tick = Some(tick);
        for i in 0..2 {
            if axes[i] != 0.0 {
                self.total[i] += f64::from(delta[i]);
            }
        }
        self.looks.push(now, Look::new(now, self.run, self.total));
    }
}

static CONTROLLER: Mutex<Controller> = Mutex::new(Controller::new());
static MOUSE: Mutex<Timeline<Mouse>> = Mutex::new(Timeline::new());

pub(super) fn stick(axes: Option<[f32; 2]>) {
    CONTROLLER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_stick(Instant::now(), axes);
}

pub(super) fn controller_look(tick: u32, delta: [f32; 2]) {
    if let Ok(mut controller) = CONTROLLER.try_lock() {
        controller.record_look(Instant::now(), tick, delta);
    }
}

pub(super) fn pad_and_look(now: Instant, cutoff: Instant, delayed_pad: bool) -> (Pad, Option<Look>) {
    let Ok(controller) = CONTROLLER.try_lock() else {
        return (Pad::default(), None);
    };
    let pad = if delayed_pad && cutoff < now {
        controller.pad_at(cutoff)
    } else {
        controller.pad(now)
    };
    (pad, controller.look_at(cutoff))
}

pub(super) fn remember_mouse(now: Instant, sample: Mouse) {
    if let Ok(mut history) = MOUSE.try_lock() {
        history.push(now, sample);
    }
}

pub(super) fn delayed_mouse(cutoff: Instant, mut live: Mouse) -> Option<Mouse> {
    let past = MOUSE.try_lock().ok()?.at(cutoff)?.1;
    live.pending = std::array::from_fn(|i| {
        past.consumed[i]
            .wrapping_add(past.pending[i])
            .wrapping_sub(live.consumed[i])
    });
    Some(live)
}

pub(super) fn clear_mouse() {
    MOUSE.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
}

pub(super) fn clear() {
    let mut state = CONTROLLER.lock().unwrap_or_else(|e| e.into_inner());
    let run = state.run.wrapping_add(1);
    *state = Controller {
        run,
        ..Controller::new()
    };
    clear_mouse();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_pad_reads_the_stick_as_it_was_at_the_cutoff() {
        let mut controller = Controller::new();
        let t = Instant::now();
        controller.set_stick(t, Some([0.8, 0.0]));
        let held = controller.pad(t);
        let cutoff = t + Duration::from_millis(8);
        let released = cutoff + Duration::from_millis(8);
        controller.set_stick(released, None);
        let now = released + Duration::from_millis(8);
        assert_eq!(controller.pad(now).axes, [0.0; 2]);
        assert_ne!(controller.pad(now).run, held.run);
        let past = controller.pad_at(cutoff);
        assert_eq!(past.axes, held.axes);
        assert_eq!(past.run, held.run);
        assert_eq!(controller.pad_at(t + Duration::from_millis(200)).axes, [0.0; 2]);
        let mut fresh = Controller::new();
        fresh.set_stick(t, None);
        let start = t + Duration::from_millis(16);
        fresh.set_stick(start, Some([0.0, 0.9]));
        assert_eq!(fresh.pad_at(cutoff).axes, [0.0; 2]);
        assert_eq!(fresh.pad(start + Duration::from_millis(8)).axes, [0.0, 0.9]);
    }

    #[test]
    fn look_history_uses_each_title_tick_once_and_respects_the_cutoff() {
        let mut controller = Controller::new();
        let now = Instant::now();
        controller.set_stick(now, Some([0.8, 0.0]));
        controller.record_look(now, 1, [-0.01, 0.0]);
        let base = controller.looks.at(now).unwrap().1;
        let next = now + Duration::from_millis(4);
        controller.record_look(next, 2, [-0.02, 0.0]);
        controller.record_look(next, 2, [-0.02, 0.0]);
        assert!(
            controller
                .looks
                .at(now)
                .unwrap()
                .1
                .since(base, now)
                .is_none()
        );
        assert_eq!(
            controller.looks.at(next).unwrap().1.since(base, now),
            Some([-0.02, 0.0])
        );
        controller.set_stick(next, None);
        controller.set_stick(next, Some([0.8, 0.0]));
        controller.record_look(next, 3, [-0.03, 0.0]);
        assert!(
            controller
                .looks
                .at(next)
                .unwrap()
                .1
                .since(base, now)
                .is_none()
        );
    }
}
