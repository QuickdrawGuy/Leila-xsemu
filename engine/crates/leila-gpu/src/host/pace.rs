use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub(super) fn on() -> bool {
    crate::toggled!("LEILA_PRESENT_PACE")
}

const NO_FRAME_NS: f64 = 250e6;
const SMOOTH: f64 = 8.0;
const SHARE: f64 = 0.97;
const HOLD_MOST: f64 = 0.6;
const LEAST_NS: f64 = 1e6;

fn hold(mean: &mut f64, gap: Option<f64>, ago: Option<f64>) -> f64 {
    match gap {
        Some(gap) if gap > 0.0 && gap < NO_FRAME_NS => *mean = if *mean == 0.0 { gap } else { *mean + (gap - *mean) / SMOOTH },
        _ => {
            *mean = 0.0;
            return 0.0;
        }
    }
    let Some(ago) = ago else {
        return 0.0;
    };
    let hold = (*mean * SHARE - ago).min(*mean * HOLD_MOST);
    if hold < LEAST_NS { 0.0 } else { hold }
}

#[derive(Default)]
pub(super) struct Pace {
    ready: Option<Instant>,
    shown: Option<Instant>,
    mean: f64,
    pub(super) held: Option<(u64, Instant)>,
    stats: [u64; 4],
    said: Option<Instant>,
}

impl Pace {
    pub(super) fn ready(&mut self, now: Instant) -> Option<Instant> {
        let since = |at: Option<Instant>| at.map(|at| now.saturating_duration_since(at).as_nanos() as f64);
        let hold = hold(&mut self.mean, since(self.ready.replace(now)), since(self.shown));
        self.stats[0] += 1;
        (hold > 0.0).then(|| now + Duration::from_nanos(hold as u64))
    }

    pub(super) fn hold(&mut self, frame: u64, due: Instant, now: Instant) {
        self.held = Some((frame, due));
        self.stats[1] += 1;
        self.stats[2] += due.saturating_duration_since(now).as_nanos() as u64;
    }

    pub(super) fn take(&mut self, early: bool) -> Option<u64> {
        let (frame, _) = self.held.take()?;
        self.stats[3] += u64::from(early);
        Some(frame)
    }

    pub(super) fn shown(&mut self, now: Instant) {
        self.shown = Some(now);
        let said = *self.said.get_or_insert(now);
        if now.saturating_duration_since(said) < Duration::from_secs(5) || self.stats[0] == 0 {
            return;
        }
        let [all, held, ns, early] = std::mem::take(&mut self.stats);
        self.said = Some(now);
        if held == 0 && !on() {
            return;
        }
        tracing::info!(
            "presents shown at an even pace (LEILA_PRESENT_PACE=0: as they come) in the last 5 s: {held} of {all} held back, {:.1} ms each in the mean, \
             {early} of them shown when the next one came; the presents were ready {:.1} ms apart in the mean",
            if held == 0 { 0.0 } else { ns as f64 / held as f64 / 1e6 },
            self.mean / 1e6,
        );
    }
}

static DUE: (Mutex<Option<Instant>>, Condvar) = (Mutex::new(None), Condvar::new());

pub(super) fn wake_at(due: Instant) -> bool {
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let started = *STARTED.get_or_init(|| std::thread::Builder::new().name("leila-pace".into()).spawn(serve).is_ok());
    if started {
        *DUE.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(due);
        DUE.1.notify_one();
    }
    started
}

fn serve() {
    let (lock, moved) = &DUE;
    loop {
        let due = {
            let mut due = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match due.take() {
                    Some(due) => break due,
                    None => due = moved.wait(due).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let wait = due.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        if let Some(later) = super::host().and_then(Host::show_held) {
            let mut due = lock.lock().unwrap_or_else(|e| e.into_inner());
            if due.is_none() {
                *due = Some(later);
            }
        }
    }
}

use super::Host;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_held_without_a_mean_or_after_a_pause() {
        let ms = 1e6;
        let mut mean = 0.0;
        assert_eq!(hold(&mut mean, None, None), 0.0);
        assert_eq!(hold(&mut mean, Some(30.0 * ms), None), 0.0);
        assert_eq!(mean, 30.0 * ms);
        assert_eq!(hold(&mut mean, Some(400.0 * ms), Some(400.0 * ms)), 0.0);
        assert_eq!(mean, 0.0);
    }

    #[test]
    fn an_early_present_is_held_and_a_late_one_is_not() {
        let ms = 1e6;
        let mut mean = 40.0 * ms;
        let held = hold(&mut mean, Some(40.0 * ms), Some(20.0 * ms));
        assert!((held - 18.8 * ms).abs() < 0.01 * ms, "{held}");
        assert_eq!(hold(&mut mean, Some(40.0 * ms), Some(41.0 * ms)), 0.0);
        assert_eq!(hold(&mut mean, Some(40.0 * ms), Some(38.5 * ms)), 0.0);
        assert_eq!(hold(&mut mean, Some(40.0 * ms), Some(2.0 * ms)), 24.0 * ms);
    }

    #[test]
    fn frames_ready_in_turn_early_and_late_are_shown_evenly() {
        let ms = 1e6;
        let (mut mean, mut now, mut ready, mut shown) = (0.0, 0.0, None::<f64>, None::<f64>);
        let mut gaps = Vec::new();
        for n in 0..200 {
            now += if n % 2 == 0 { 25.0 * ms } else { 50.0 * ms };
            let held = hold(&mut mean, ready.map(|at| now - at), shown.map(|at| now - at));
            ready = Some(now);
            assert!(held <= 0.6 * mean + 1.0, "{held} {mean}");
            let at = now + held;
            if let Some(before) = shown
                && n >= 40
            {
                gaps.push(at - before);
            }
            shown = Some(at);
        }
        let (least, most) = gaps.iter().fold((f64::MAX, 0.0f64), |(lo, hi), &g| (lo.min(g), hi.max(g)));
        assert!(least > 35.0 * ms && most < 40.0 * ms, "{least} {most}");
    }
}
