use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const NODES: usize = 48;
const GAP: f64 = 0.25;
const SHARE: f32 = 0.7;
const PART: f64 = 0.8;
const SLOW: f64 = 0.07;

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FRAME_WARP_SMOOTH");
        if on {
            tracing::info!("frame warp: the shift is carried from picture to picture (LEILA_FRAME_WARP_SMOOTH=1)");
        }
        on
    })
}

pub(super) fn on() -> bool {
    configured() != crate::flip::on_more(crate::flip::WARP_SMOOTH)
}

fn possible() -> bool {
    configured() || crate::flip::switches_more(crate::flip::WARP_SMOOTH)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Node {
    pub(super) at: Instant,
    pub(super) total: [f64; 2],
}

pub(super) struct Track {
    total: [f64; 2],
    tick: Option<u32>,
    nodes: VecDeque<Node>,
    looked: bool,
    built: Option<Node>,
    drawn: Option<Node>,
    interval: f64,
    spread: f64,
}

impl Track {
    pub(super) const fn new() -> Self {
        Self {
            total: [0.0; 2],
            tick: None,
            nodes: VecDeque::new(),
            looked: false,
            built: None,
            drawn: None,
            interval: 0.0,
            spread: 0.0,
        }
    }

    fn push(&mut self, at: Instant) {
        if let Some(last) = self.nodes.back() {
            let Some(step) = at.checked_duration_since(last.at).filter(|s| !s.is_zero()) else { return };
            let step = step.as_secs_f64();
            if step < GAP {
                if self.interval == 0.0 {
                    self.interval = step;
                } else {
                    self.spread += 0.1 * ((step - self.interval).abs() - self.spread);
                    self.interval += 0.1 * (step - self.interval);
                }
            }
        }
        if self.nodes.len() == NODES {
            self.nodes.pop_front();
        }
        self.nodes.push_back(Node { at, total: self.total });
    }

    pub(super) fn look(&mut self, now: Instant, tick: u32, delta: [f32; 2]) {
        if self.tick == Some(tick) {
            return;
        }
        self.tick = Some(tick);
        if delta.iter().all(|v| v.is_finite() && v.abs() < 0.45) {
            for (total, delta) in self.total.iter_mut().zip(delta) {
                *total += f64::from(delta);
            }
        }
        self.push(now);
        self.looked = true;
    }

    pub(super) fn built(&mut self, now: Instant) {
        if !std::mem::take(&mut self.looked) {
            self.push(now);
        }
        self.built = self.nodes.back().copied();
    }

    pub(super) fn begun(&mut self) {
        self.drawn = self.built;
    }

    pub(super) fn drawn(&self) -> Option<Node> {
        self.drawn
    }

    fn at(&self, at: Instant) -> Option<[f64; 2]> {
        let after = self.nodes.partition_point(|n| n.at <= at);
        let Some(next) = self.nodes.get(after) else { return self.nodes.back().map(|n| n.total) };
        let Some(before) = after.checked_sub(1).and_then(|i| self.nodes.get(i)) else { return Some(next.total) };
        let t = at.duration_since(before.at).as_secs_f64() / next.at.duration_since(before.at).as_secs_f64();
        Some(std::array::from_fn(|i| before.total[i] + t * (next.total[i] - before.total[i])))
    }

    fn behind(&self) -> f64 {
        self.interval + 2.5 * self.spread + 0.002
    }
}

#[derive(Clone, Copy)]
pub(super) struct Drawn {
    pub(super) from: Node,
    pub(super) to: Node,
    pub(super) fraction: f32,
    pub(super) turned: [f32; 2],
    pub(super) epoch: u64,
}

pub(super) struct Carry {
    epoch: u64,
    last: Option<Instant>,
    shift: [f32; 2],
    pairs: Option<Instant>,
    with: [f64; 2],
    looks: [f64; 2],
    follows: [f64; 2],
    behind: f64,
    ahead: f64,
}

impl Carry {
    pub(super) const fn new() -> Self {
        Self {
            epoch: 0,
            last: None,
            shift: [0.0; 2],
            pairs: None,
            with: [0.0; 2],
            looks: [0.0; 2],
            follows: [0.0; 2],
            behind: 0.0,
            ahead: 0.0,
        }
    }

    fn compare(&mut self, drawn: &Drawn) {
        if self.pairs.replace(drawn.to.at) == Some(drawn.to.at) {
            return;
        }
        for i in 0..2 {
            let look = drawn.to.total[i] - drawn.from.total[i];
            if look.abs() > 1e-4 {
                self.with[i] += 0.2 * (f64::from(drawn.turned[i]) * look - self.with[i]);
                self.looks[i] += 0.2 * (look * look - self.looks[i]);
            }
        }
    }

    pub(super) fn step(&mut self, track: &Track, now: Instant, drawn: &Drawn, most: f32, lead: f32) -> [f32; 2] {
        let past = self.last.replace(now).map(|last| now.saturating_duration_since(last).as_secs_f64());
        let past = match past {
            Some(past) if past < GAP && self.epoch == drawn.epoch => past,
            _ => {
                self.shift = [0.0; 2];
                self.behind = track.behind();
                0.0
            }
        };
        self.epoch = drawn.epoch;
        self.compare(drawn);
        self.behind += (track.behind() - self.behind).clamp(-0.1 * past, 0.1 * past);
        let t = f64::from(drawn.fraction);
        let own = drawn.from.at + drawn.to.at.saturating_duration_since(drawn.from.at).mul_f64(t.clamp(0.0, 1.0));
        let line = now.checked_sub(Duration::from_secs_f64(self.behind)).map_or(own, |line| line.max(own));
        let ahead = line.saturating_duration_since(own).as_secs_f64();
        self.ahead += if self.ahead == 0.0 { ahead } else { 0.05 * (ahead - self.ahead) };
        let Some(total) = track.at(line) else { return self.shift };
        let near = (1.0 - (-past / SLOW).exp()) as f32;
        for i in 0..2 {
            let follows = (self.with[i] / (self.looks[i] + 1e-8)).clamp(0.0, 1.0);
            self.follows[i] += (follows - self.follows[i]).clamp(-3.0 * past, 3.0 * past);
            let content = drawn.from.total[i] + t * (drawn.to.total[i] - drawn.from.total[i]);
            let way = ((total[i] - content) * self.follows[i]) as f32 * lead;
            let shift = self.shift[i] + ((way * PART as f32).clamp(-most, most) - self.shift[i]) * near;
            self.shift[i] = if shift * way <= 0.0 { 0.0 } else { shift.signum() * shift.abs().min(way.abs()) };
        }
        self.shift
    }

    pub(super) fn rest(&mut self) {
        self.last = None;
    }
}

pub(super) fn most(fov: f32, aspect: f32) -> f32 {
    SHARE * super::turn_limit(fov, aspect)
}

static TRACK: Mutex<Track> = Mutex::new(Track::new());
static CARRY: Mutex<Carry> = Mutex::new(Carry::new());

fn track() -> std::sync::MutexGuard<'static, Track> {
    TRACK.lock().unwrap_or_else(|e| e.into_inner())
}

fn carry() -> std::sync::MutexGuard<'static, Carry> {
    CARRY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn look(tick: u32, delta: [f32; 2]) {
    if possible() {
        track().look(Instant::now(), tick, delta);
    }
}

pub(super) fn built() {
    if possible() {
        track().built(Instant::now());
    }
}

pub(super) fn begun() {
    if possible() {
        track().begun();
    }
}

pub(super) fn drawn() -> Option<Node> {
    if possible() { track().drawn() } else { None }
}

pub(super) fn step(now: Instant, drawn: &Drawn, most: f32, lead: f32) -> [f32; 2] {
    let mut carry = carry();
    carry.step(&track(), now, drawn, most, lead)
}

pub(super) fn rest() {
    carry().rest();
}

struct Meter {
    since: Option<Instant>,
    last: Option<(f32, f32)>,
    steps: Option<(f32, f32)>,
    turning: u32,
    turn: f64,
    change: [f64; 2],
    back: [u32; 2],
    shift: f64,
}

impl Meter {
    const fn new() -> Self {
        Self { since: None, last: None, steps: None, turning: 0, turn: 0.0, change: [0.0; 2], back: [0; 2], shift: 0.0 }
    }

    fn picture(&mut self, content: f32, shown: f32) {
        let turn = |a: f32, b: f32| {
            let d = b - a;
            d - std::f32::consts::TAU * (d / std::f32::consts::TAU).round()
        };
        let Some(last) = self.last.replace((content, shown)) else { return };
        let step = (turn(last.0, content), turn(last.1, shown));
        let Some(before) = self.steps.replace(step) else { return };
        if step.0.abs() > 0.3 || before.0.abs() > 0.3 || (step.0.abs() < 2e-5 && step.1.abs() < 2e-5) {
            return;
        }
        self.turning += 1;
        self.turn += f64::from(step.0.abs());
        self.shift += f64::from(turn(content, shown).abs());
        for (i, (now, was)) in [(step.0, before.0), (step.1, before.1)].into_iter().enumerate() {
            self.change[i] += f64::from((now - was).abs());
            self.back[i] += u32::from(now * was < 0.0 && now.abs().min(was.abs()) > 2e-4);
        }
    }
}

static COUNTED: AtomicU8 = AtomicU8::new(2);

pub(super) fn meter(content: f32, shown: f32) {
    static METER: Mutex<Meter> = Mutex::new(Meter::new());
    let now = Instant::now();
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let smooth = u8::from(on());
    let was = COUNTED.swap(smooth, Relaxed);
    let since = *meter.since.get_or_insert(now);
    if (was != smooth && was != 2) || now.duration_since(since) >= Duration::from_secs(5) {
        if meter.turning >= 20 {
            let of = f64::from(meter.turning);
            let (ahead, follows) = {
                let carry = carry();
                (carry.ahead * 1e3, carry.follows[0])
            };
            tracing::info!(
                "frame warp ({}): {} pictures of a turning camera, {:.2} mrad a picture; from one step to the next \
                 {:.3} mrad as shown and {:.3} without the warp; {} steps back as shown and {} without; shifted {:.2} \
                 mrad, the line {ahead:.0} ms ahead, the camera follows the look {follows:.2}",
                if was == 1 { "carried" } else { "each picture alone" },
                meter.turning,
                meter.turn / of * 1e3,
                meter.change[1] / of * 1e3,
                meter.change[0] / of * 1e3,
                meter.back[1],
                meter.back[0],
                meter.shift / of * 1e3,
            );
        }
        *meter = Meter::new();
        meter.since = Some(now);
    }
    meter.picture(content, shown);
}

#[cfg(test)]
mod tests;
