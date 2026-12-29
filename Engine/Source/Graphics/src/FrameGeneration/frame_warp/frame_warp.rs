mod input;
mod smooth;

use input::{Look, Pad};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Nvidia,
    Native,
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static REAL: AtomicU64 = AtomicU64::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);
const MAX_AGE: Duration = Duration::from_millis(100);
const MAX_AGE_SMOOTH: Duration = Duration::from_millis(300);
const PAD_LEAD: f32 = 0.5;

fn max_age() -> Duration {
    if smooth::on() { MAX_AGE_SMOOTH } else { MAX_AGE }
}
static STRENGTH: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static LEAD: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());

pub fn ask_strength(value: f64) {
    let value = if value.is_finite() {
        value.clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    STRENGTH.store(value.to_bits(), Relaxed);
}

pub fn ask_lead(value: Option<f64>) {
    LEAD.store(
        value
            .map_or(f32::NAN, |v| v.clamp(0.0, 1.0) as f32)
            .to_bits(),
        Relaxed,
    );
}

pub(crate) fn strength() -> f32 {
    f32::from_bits(STRENGTH.load(Relaxed))
}

fn lead() -> Option<f32> {
    let value = f32::from_bits(LEAD.load(Relaxed));
    value.is_finite().then_some(value)
}

pub(crate) fn input_delay() -> Duration {
    static ASKED: OnceLock<Duration> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let key = "LEILA_FRAME_WARP_INPUT_DELAY_MS";
        let Some(value) = std::env::var_os(key) else {
            return Duration::ZERO;
        };
        match value.to_string_lossy().trim().parse::<f64>() {
            Ok(ms) if (0.0..=100.0).contains(&ms) => Duration::from_secs_f64(ms / 1000.0),
            _ => {
                tracing::warn!(?value, "{key}: expected a delay from 0 to 100 ms");
                Duration::ZERO
            }
        }
    })
}

fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::Nvidia,
        2 => Mode::Native,
        _ => Mode::Off,
    }
}

pub(crate) fn asked() -> bool {
    mode() != Mode::Off
}

pub fn ask(mode: Mode) {
    if MODE.swap(mode as u8, Relaxed) != mode as u8 {
        clear();
        REAL.store(0, Relaxed);
        GENERATED.store(0, Relaxed);
        tracing::info!(
            ?mode,
            generated = mode != Mode::Off && warp_generated(),
            "frame warp: mode selected"
        );
    }
}

pub fn enabled() -> bool {
    crate::queues::private_use(mode() != Mode::Off && !crate::slfg::live() && !crate::xefg::live())
}

fn generated_switch(value: Option<&std::ffi::OsStr>) -> bool {
    leila_core::switch::word_in("LEILA_FRAME_WARP_GENERATED", value, &["0", "1"]) != Some("0")
}

pub(crate) fn warp_generated() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED
        .get_or_init(|| generated_switch(std::env::var_os("LEILA_FRAME_WARP_GENERATED").as_deref()))
}

fn delayed_pad_switch(value: Option<&std::ffi::OsStr>) -> bool {
    leila_core::switch::word_in("LEILA_FRAME_WARP_DELAYED_PAD", value, &["0", "1"]) == Some("1")
}

pub(crate) fn delayed_pad() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| delayed_pad_switch(std::env::var_os("LEILA_FRAME_WARP_DELAYED_PAD").as_deref()))
}

fn orbit_switch(value: Option<&std::ffi::OsStr>) -> bool {
    leila_core::switch::word_in("LEILA_FRAME_WARP_ORBIT", value, &["0", "1"]) == Some("1")
}

fn orbit_enabled() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| orbit_switch(std::env::var_os("LEILA_FRAME_WARP_ORBIT").as_deref()))
}

pub(crate) fn wants_nvidia() -> bool {
    mode() == Mode::Nvidia
}

pub(crate) fn native() -> bool {
    mode() == Mode::Native
}

pub fn status() -> String {
    if mode() != Mode::Off && crate::slfg::live() {
        return "Unavailable on Streamline's swap chain. Select native frame generation and restart.".into();
    }
    if mode() != Mode::Off && crate::xefg::live() {
        let key = if crate::xefg::stuck() { "status.fg_restart" } else { "status.frame_warp_xess" };
        return leila_core::i18n::text(key).to_owned();
    }
    match mode() {
        Mode::Off => String::new(),
        Mode::Nvidia => crate::latewarp::status().into(),
        Mode::Native => format!(
            "Leila rotation shader. Draws: real {}, generated {}",
            REAL.load(Relaxed),
            GENERATED.load(Relaxed)
        ),
    }
}

pub(crate) fn drawn(generated: bool) {
    let count = if generated { &GENERATED } else { &REAL };
    if count.fetch_add(1, Relaxed) == 0 {
        tracing::info!(generated, "frame warp: first rotation draw recorded");
    }
}

#[derive(Clone, Copy)]
pub struct Mouse {
    pub consumed: [i32; 2],
    pub pending: [i32; 2],
    pub radians: [f32; 2],
}

static MOUSE: OnceLock<fn() -> Option<Mouse>> = OnceLock::new();
pub fn controller_look(tick: u32, delta: [f32; 2]) {
    input::controller_look(tick, delta);
    smooth::look(tick, delta);
}

pub(crate) fn frame_built() {
    if mode() != Mode::Off {
        smooth::built();
    }
}

pub(crate) fn frame_begun() {
    if mode() != Mode::Off {
        smooth::begun();
    }
}

pub(crate) fn still_interface() -> bool {
    smooth::on()
}

pub fn delaying_mouse() -> bool {
    mode() != Mode::Off && !input_delay().is_zero()
}

pub fn mouse_motion_sample(sample: Mouse) {
    input::remember_mouse(Instant::now(), sample);
}

pub fn clear_mouse_motion_samples() {
    input::clear_mouse();
}

pub fn set_mouse_source(source: fn() -> Option<Mouse>) {
    let _ = MOUSE.set(source);
}

fn mouse() -> Option<Mouse> {
    MOUSE.get().and_then(|read| read())
}

pub fn stick(axes: Option<[f32; 2]>) {
    input::stick(axes);
}

#[derive(Clone, Copy)]
struct Input {
    mouse: Option<Mouse>,
    pad: Pad,
    look: Option<Look>,
    cutoff: Instant,
}

#[derive(Clone, Copy)]
struct Tuning {
    strength: f32,
    lead: Option<f32>,
    orbit: bool,
}

impl Tuning {
    fn factor(self, controller: bool) -> f32 {
        self.lead.unwrap_or(if controller { PAD_LEAD } else { 1.0 })
    }
}

type Axis = [f32; 3];
type Basis = [Axis; 3];
pub(crate) type Matrix = [[f32; 4]; 3];
const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
];

fn dot(a: Axis, b: Axis) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(v: Axis) -> Axis {
    let length = dot(v, v).sqrt();
    v.map(|x| x / length)
}

fn cross(a: Axis, b: Axis) -> Axis {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn basis(right: Axis, forward: Axis) -> Basis {
    let f = unit(forward);
    let u = unit(cross(right, f));
    [cross(f, u), u, f]
}

fn between(a: Basis, b: Basis, t: f32) -> Basis {
    let mix = |i: usize| std::array::from_fn(|j| a[i][j] + t * (b[i][j] - a[i][j]));
    basis(mix(0), mix(2))
}

fn turned(axes: Basis, [heading, pitch]: [f32; 2]) -> Basis {
    if heading == 0.0 && pitch == 0.0 {
        return axes;
    }
    let (s, c) = heading.sin_cos();
    let [r, u, f] = axes.map(|[x, y, z]| [c * x - s * y, s * x + c * y, z]);
    let (s, c) = pitch.sin_cos();
    basis(r, std::array::from_fn(|i| c * f[i] + s * u[i]))
}

fn rotate_world(src: Basis, dst: Basis, v: Axis) -> Axis {
    let coords = [dot(v, src[0]), dot(v, src[1]), dot(v, src[2])];
    std::array::from_fn(|k| coords[0] * dst[0][k] + coords[1] * dst[1][k] + coords[2] * dst[2][k])
}

fn orbit_distance(previous: &Shot, current: &Shot) -> Option<f32> {
    let forward = previous.axes[2];
    let rotated = rotate_world(previous.axes, current.axes, forward);
    let q: Axis = std::array::from_fn(|i| forward[i] - rotated[i]);
    let qq = dot(q, q);
    if !qq.is_finite() || qq <= 1e-6 {
        return None;
    }
    let moved: Axis = std::array::from_fn(|i| current.position[i] - previous.position[i]);
    let d = dot(moved, q) / qq;
    (d.is_finite() && (-0.5..=12.0).contains(&d)).then(|| d.max(0.0))
}

fn turn_limit(fov: f32, aspect: f32) -> f32 {
    let y = (0.5 * fov).tan();
    0.052f32.min(y * 0.10).min(0.10 / (y * aspect))
}

fn rotation(src: Basis, dst: Basis, fov: f32, aspect: f32, position: Axis) -> Option<Sample> {
    let y = (0.5 * fov).tan();
    let lens = [y * aspect, y, 1.0];
    let distance = (0..3)
        .map(|i| {
            let d = std::array::from_fn(|j| dst[i][j] - src[i][j]);
            dot(d, d)
        })
        .fold(0.0f32, f32::max)
        .sqrt();
    if !(1e-5..0.45).contains(&distance) {
        return None;
    }
    let limit = turn_limit(fov, aspect);
    let dst = if distance > limit {
        between(src, dst, limit / distance)
    } else {
        dst
    };
    let mut m = [[0.0; 4]; 3];
    for i in 0..3 {
        for j in 0..3 {
            m[i][j] = dot(src[i], dst[j]) * lens[j] / lens[i];
        }
    }
    m.iter().flatten().all(|x| x.is_finite()).then_some(Sample {
        matrix: m,
        src,
        dst,
        position,
        eye: [0.0; 3],
        fraction: 1.0,
        input_source: "",
        strength: 1.0,
        lead: 1.0,
    })
}

#[derive(Clone, Copy)]
pub(crate) struct Sample {
    pub(crate) matrix: Matrix,
    src: Basis,
    dst: Basis,
    position: Axis,
    eye: Axis,
    pub(crate) fraction: f32,
    pub(crate) input_source: &'static str,
    pub(crate) strength: f32,
    pub(crate) lead: f32,
}

impl Sample {
    pub(crate) fn cameras(&self) -> [[[f32; 4]; 4]; 2] {
        let view = |[right, up, forward]: Basis, eye: Axis| {
            let translation = if eye == [0.0; 3] {
                [0.0, 0.0, 0.0]
            } else {
                [-dot(eye, right), -dot(eye, up), -dot(eye, forward)]
            };
            [
                [right[0], up[0], forward[0], 0.0],
                [right[1], up[1], forward[1], 0.0],
                [right[2], up[2], forward[2], 0.0],
                [translation[0], translation[1], translation[2], 1.0],
            ]
        };
        [view(self.src, [0.0; 3]), view(self.dst, self.eye)]
    }

    pub(crate) fn title_eye(&self) -> [f32; 3] {
        self.position
    }

    pub(crate) fn warp_eye(&self) -> [f32; 3] {
        self.eye
    }

    pub(crate) fn yaw_pitch_roll_degrees(&self) -> [[f32; 3]; 2] {
        [self.src, self.dst].map(|[right, _, forward]| {
            let yaw = forward[1].atan2(forward[0]);
            let (sin, cos) = yaw.sin_cos();
            let level_right = [sin, -cos, 0.0];
            let level_up = cross(level_right, forward);
            let pitch = forward[2].clamp(-1.0, 1.0).asin();
            let roll = dot(right, level_up).atan2(dot(right, level_right));
            [yaw, pitch, roll].map(f32::to_degrees)
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Shot {
    at: Instant,
    axes: Basis,
    position: Axis,
    fov: f32,
    aspect: f32,
    consumed: Option<[i32; 2]>,
    pad: Pad,
    look: Option<Look>,
    tick: Option<smooth::Node>,
    reset: bool,
}

pub(crate) fn capture(
    [r, u, f, position]: [Axis; 4],
    fov: f32,
    aspect: f32,
    reset: bool,
) -> Option<Shot> {
    if !((0.1..2.9).contains(&fov) && (0.25..5.0).contains(&aspect) && dot(cross(r, f), u) >= 0.95)
    {
        return None;
    }
    let at = Instant::now();
    let (pad, look) = input::pad_and_look(at, at, false);
    let mouse = mouse();
    if let Some(sample) = mouse.filter(|_| delaying_mouse()) {
        input::remember_mouse(at, sample);
    }
    Some(Shot {
        at,
        axes: basis(r, f),
        position,
        fov,
        aspect,
        consumed: mouse.map(|m| m.consumed),
        pad,
        look,
        tick: smooth::drawn(),
        reset,
    })
}

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    previous: Shot,
    current: Shot,
    epoch: u64,
    pivot: Option<f32>,
}

#[derive(Clone)]
pub(crate) struct PresentFrame {
    pub(crate) camera: Frame,
    pub(crate) depth: Option<crate::latewarp::Depth>,
    pub(crate) hudless: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
}

impl PresentFrame {
    pub(crate) fn prepare(
        &self,
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        fraction: f32,
    ) -> Option<(Sample, crate::planes::Warp, bool)> {
        if strength() == 0.0 || (fraction < 1.0 && !warp_generated()) {
            return None;
        }
        let nvidia = match mode() {
            Mode::Off => return None,
            Mode::Nvidia => {
                if !crate::latewarp::ready() {
                    return None;
                }
                if self.depth.is_none() {
                    crate::latewarp::NO_DEPTH.mark();
                    return None;
                }
                true
            }
            Mode::Native => false,
        };
        let Some(pose) = self.camera.sample(fraction, nvidia) else {
            if nvidia {
                crate::latewarp::NO_POSE.mark();
            }
            return None;
        };
        let draw = crate::planes::warp(device, format, if nvidia { IDENTITY } else { pose.matrix });
        if nvidia && draw.is_none() {
            crate::latewarp::NO_DRAW.mark();
        }
        Some((pose, draw?, nvidia))
    }
}

#[derive(Default)]
struct History {
    last: Option<Shot>,
    latest: Option<Frame>,
    pending: Option<Shot>,
    depth: Option<crate::latewarp::Depth>,
    epoch: u64,
    pivot: Option<f32>,
}

static HISTORY: Mutex<History> = Mutex::new(History {
    last: None,
    latest: None,
    pending: None,
    depth: None,
    epoch: 0,
    pivot: None,
});

impl History {
    fn submit(&mut self, shot: Option<Shot>) {
        self.pending = shot;
        self.depth = None;
        let pair = self.last.zip(shot).filter(|(previous, current)| {
            current.at.checked_duration_since(previous.at).is_some_and(|dt| {
                !current.reset
                    && dt < max_age()
                    && !dt.is_zero()
                    && (previous.fov - current.fov).abs() < 0.002
                    && (previous.aspect - current.aspect).abs() < 0.002
                    && (0..3).all(|i| dot(previous.axes[i], current.axes[i]) > 0.94)
            })
        });
        self.latest = pair.map(|(previous, current)| {
            if let Some(distance) = orbit_distance(&previous, &current) {
                self.pivot = Some(match self.pivot {
                    Some(old) => old + 0.25 * (distance - old),
                    None => distance,
                });
            }
            Frame {
                previous,
                current,
                epoch: self.epoch,
                pivot: self.pivot,
            }
        });
        if self.latest.is_none() {
            self.epoch = self.epoch.wrapping_add(1);
            self.last = None;
            self.pivot = None;
        }
    }

    fn take(&mut self) -> Option<Frame> {
        self.last = self.pending.take();
        if self.last.is_none() {
            self.submit(None);
        }
        self.latest
    }
}

pub(crate) fn clear() {
    HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .submit(None);
    input::clear();
}

pub(crate) fn submitted(shot: Option<Shot>, depth: Option<crate::latewarp::Depth>) {
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    history.submit(shot);
    history.depth = depth;
}

pub(crate) fn take() -> Option<PresentFrame> {
    if !enabled() {
        return None;
    }
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let depth = history.depth.take();
    let camera = history.take();
    if strength() == 0.0 {
        return None;
    }
    if wants_nvidia() {
        if !crate::latewarp::ready() {
            return None;
        }
        if depth.is_none() {
            crate::latewarp::NO_DEPTH.mark();
            return None;
        }
        if camera.is_none() {
            crate::latewarp::NO_POSE.mark();
        }
    }
    camera.map(|camera| PresentFrame {
        camera,
        depth,
        hudless: None,
    })
}

fn camera_turn(from: Basis, to: Basis) -> [f32; 2] {
    let (f, g) = (from[2], to[2]);
    [
        (f[0] * g[1] - f[1] * g[0]).atan2(f[0] * g[0] + f[1] * g[1]),
        g[2].clamp(-1.0, 1.0).asin() - f[2].clamp(-1.0, 1.0).asin(),
    ]
}

impl Frame {
    fn pad_correction(&self, latest: Frame, input: Input, lead: f32) -> ([f32; 2], &'static str) {
        let shown = self.current;
        if input.pad.axes == [0.0; 2] || lead == 0.0 {
            return ([0.0; 2], "none");
        }
        let observed = [latest.current, latest.previous].into_iter().find(|shot| {
            shot.at > shown.at && shot.at <= input.cutoff && shot.pad.run == shown.pad.run
        });
        let (change, source) = if let Some(shot) = observed {
            (camera_turn(shown.axes, shot.axes), "title camera")
        } else if let Some(change) = input
            .look
            .zip(shown.look)
            .and_then(|(latest, rendered)| latest.since(rendered, shown.at))
        {
            (change, "title look")
        } else {
            return ([0.0; 2], "none");
        };
        let observed_turn = camera_turn(latest.previous.axes, latest.current.axes);
        let correction = std::array::from_fn(|i| {
            let engage = input.pad.engagement(shown.pad, i);
            if change[i] * observed_turn[i] <= 0.0
                || (i == 0 && change[i] * input.pad.axes[i] >= 0.0)
            {
                return 0.0;
            }
            change[i].signum()
                * change[i].abs().min(observed_turn[i].abs()).min(0.02)
                * lead
                * engage
        });
        (correction, source)
    }

    fn pose(
        &self,
        fraction: f32,
        latest: Frame,
        input: Input,
        now: Instant,
        nvidia: bool,
        tuning: Tuning,
    ) -> Option<Sample> {
        let base = self.current;
        let target = latest.current;
        if tuning.strength == 0.0
            || self.epoch != latest.epoch
            || target.at < base.at
            || input.cutoff < base.at
            || now.saturating_duration_since(base.at) > max_age()
        {
            return None;
        }
        let source = if fraction == 1.0 {
            base.axes
        } else {
            between(self.previous.axes, base.axes, fraction)
        };
        let mut anchor = source;
        let mut gain = tuning.factor(true);
        let (mut correction, mut input_source) = self.pad_correction(latest, input, gain);
        let picture_relative = nvidia || input.cutoff < now;
        let baseline = if picture_relative { base } else { target };
        if let (Some(m), Some(consumed)) = (input.mouse, baseline.consumed) {
            let delta = std::array::from_fn::<_, 2, _>(|i| {
                m.consumed[i]
                    .wrapping_sub(consumed[i])
                    .wrapping_add(m.pending[i])
            });
            let catch_up =
                !picture_relative && self.previous.consumed.is_some_and(|p| p != consumed);
            if delta != [0; 2] || catch_up {
                gain = tuning.factor(false);
                if gain == 0.0 {
                    return None;
                }
                correction = std::array::from_fn(|i| delta[i] as f32 * m.radians[i] * gain);
                anchor = if picture_relative {
                    source
                } else {
                    baseline.axes
                };
                input_source = "direct mouse";
            }
        }
        self.turned(fraction, source, anchor, correction, (input_source, gain), nvidia, tuning)
    }

    fn turned(
        &self,
        fraction: f32,
        source: Basis,
        anchor: Basis,
        correction: [f32; 2],
        (input_source, gain): (&'static str, f32),
        nvidia: bool,
        tuning: Tuning,
    ) -> Option<Sample> {
        let base = self.current;
        if (correction == [0.0; 2] && anchor == source)
            || !correction.iter().all(|v| v.is_finite() && v.abs() < 0.45)
        {
            return None;
        }
        let position = std::array::from_fn(|i| {
            let old = self.previous.position[i];
            old + (base.position[i] - old) * fraction
        });
        if position.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let target = turned(anchor, correction);
        let target = if tuning.strength == 1.0 {
            target
        } else {
            between(source, target, tuning.strength)
        };
        let mut sample = rotation(source, target, base.fov, base.aspect, position)?;
        if nvidia && tuning.orbit {
            if let Some(distance) = self.pivot.filter(|d| *d >= 0.25) {
                let pivot: Axis = std::array::from_fn(|i| source[2][i] * distance);
                let turned_pivot = rotate_world(source, target, pivot);
                let eye: Axis = std::array::from_fn(|i| pivot[i] - turned_pivot[i]);
                if eye.iter().all(|v| v.is_finite()) {
                    sample.eye = eye;
                }
            }
        }
        sample.fraction = fraction;
        sample.input_source = input_source;
        sample.strength = tuning.strength;
        sample.lead = gain;
        Some(sample)
    }

    #[cfg(test)]
    fn matrix(
        &self,
        fraction: f32,
        latest: Frame,
        mouse: Option<Mouse>,
        now: Instant,
    ) -> Option<Matrix> {
        let input = Input {
            mouse,
            pad: Pad::default(),
            look: None,
            cutoff: now,
        };
        self.pose(
            fraction,
            latest,
            input,
            now,
            false,
            Tuning {
                strength: 1.0,
                lead: None,
                orbit: false,
            },
        )
        .map(|p| p.matrix)
    }

    pub(crate) fn sample(&self, fraction: f32, nvidia: bool) -> Option<Sample> {
        if !enabled() || crate::modmenu::SETTINGS_OPEN.load(Relaxed) {
            return None;
        }
        let source = self.source(fraction);
        let shown = self.sample_now(fraction, nvidia, source);
        let heading = |axes: Basis| axes[2][1].atan2(axes[2][0]);
        smooth::meter(heading(source), heading(shown.map_or(source, |s| s.dst)));
        shown
    }

    fn source(&self, fraction: f32) -> Basis {
        if fraction == 1.0 {
            self.current.axes
        } else {
            between(self.previous.axes, self.current.axes, fraction)
        }
    }

    fn mouse_moves(&self, latest: Frame, input: Input, picture_relative: bool) -> bool {
        let base = if picture_relative { self.current } else { latest.current };
        input.mouse.zip(base.consumed).is_some_and(|(m, consumed)| {
            m.pending != [0; 2]
                || m.consumed != consumed
                || (!picture_relative && self.previous.consumed.is_some_and(|p| p != consumed))
        })
    }

    fn sample_now(&self, fraction: f32, nvidia: bool, source: Basis) -> Option<Sample> {
        let carried = smooth::on();
        let latest = if carried {
            HISTORY.lock().unwrap_or_else(|e| e.into_inner()).latest
        } else {
            HISTORY.try_lock().ok()?.latest
        };
        let now = Instant::now();
        let delay = input_delay();
        let cutoff = now.checked_sub(delay)?;
        let (pad, look) = input::pad_and_look(now, cutoff, delayed_pad());
        let mouse = mouse().and_then(|mouse| {
            if delay.is_zero() {
                Some(mouse)
            } else {
                input::delayed_mouse(cutoff, mouse)
            }
        });
        let input = Input { mouse, pad, look, cutoff };
        let tuning = Tuning { strength: strength(), lead: lead(), orbit: orbit_enabled() };
        if carried
            && let Some(drawn) = self.drawn(fraction)
            && !latest.is_some_and(|latest| self.mouse_moves(latest, input, nvidia || cutoff < now))
        {
            let lead = tuning.lead.unwrap_or(1.0);
            let most = smooth::most(self.current.fov, self.current.aspect);
            let shift = smooth::step(cutoff, &drawn, most, lead);
            return self.turned(fraction, source, source, shift, ("carried look", lead), nvidia, tuning);
        }
        smooth::rest();
        self.pose(fraction, latest?, input, now, nvidia, tuning)
    }

    fn drawn(&self, fraction: f32) -> Option<smooth::Drawn> {
        Some(smooth::Drawn {
            from: self.previous.tick?,
            to: self.current.tick?,
            fraction,
            turned: camera_turn(self.previous.axes, self.current.axes),
            epoch: self.epoch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVEL: Basis = [[1., 0., 0.], [0., 0., 1.], [0., 1., 0.]];
    const ASPECT: f32 = 3440. / 1440.;
    const FOV: f32 = std::f32::consts::FRAC_PI_3;
    const STEP: Duration = Duration::from_millis(25);

    #[test]
    fn generated_warp_defaults_on_and_has_a_real_only_override() {
        use std::ffi::OsStr;
        assert!(generated_switch(None));
        assert!(generated_switch(Some(OsStr::new("1"))));
        assert!(!generated_switch(Some(OsStr::new("0 "))));
    }

    #[test]
    fn delayed_pad_is_off_unless_one() {
        use std::ffi::OsStr;
        assert!(!delayed_pad_switch(None));
        assert!(!delayed_pad_switch(Some(OsStr::new("0"))));
        assert!(delayed_pad_switch(Some(OsStr::new("1 "))));
    }

    #[test]
    fn orbit_switch_is_off_unless_one() {
        use std::ffi::OsStr;
        assert!(!orbit_switch(None));
        assert!(!orbit_switch(Some(OsStr::new("0"))));
        assert!(orbit_switch(Some(OsStr::new("1 "))));
    }

    #[test]
    fn orbit_pivot_comes_from_the_title_camera_motion() {
        let t = Instant::now();
        let distance = 4.0f32;
        let axes = turned(LEVEL, [-0.04, 0.0]);
        let pivot: Axis = std::array::from_fn(|i| LEVEL[2][i] * distance);
        let rotated = rotate_world(LEVEL, axes, pivot);
        let eye: Axis = std::array::from_fn(|i| pivot[i] - rotated[i]);
        let a = shot(t, 0.0);
        let b = Shot {
            axes,
            position: eye,
            ..shot(t + STEP, 0.0)
        };
        let got = orbit_distance(&a, &b).expect("a measured orbit");
        assert!((got - distance).abs() < 0.01, "{got}");
        let first = Shot {
            axes,
            ..shot(t + STEP, 0.0)
        };
        let zero = orbit_distance(&a, &first).expect("zero orbit");
        assert!(zero < 1e-3, "{zero}");
        let still = Shot {
            axes: turned(LEVEL, [-1e-5, 0.0]),
            ..shot(t + STEP, 0.0)
        };
        assert!(orbit_distance(&a, &still).is_none());
    }

    #[test]
    fn orbit_translation_keeps_the_pivot_in_place_for_latewarp() {
        let t = Instant::now();
        let a = Shot {
            position: [100.0, 50.0, 10.0],
            ..shot(t, 0.0)
        };
        let b = Shot {
            position: [100.0, 50.0, 10.0],
            ..shot(t + STEP, 0.0)
        };
        let frame = Frame {
            previous: a,
            current: b,
            epoch: 1,
            pivot: Some(4.0),
        };
        let input = Input {
            mouse: Some(direct(10)),
            pad: Pad::default(),
            look: None,
            cutoff: b.at,
        };
        let orbit = Tuning {
            strength: 1.0,
            lead: None,
            orbit: true,
        };
        let sample = frame.pose(1.0, frame, input, b.at, true, orbit).unwrap();
        assert_ne!(sample.eye, [0.0; 3]);
        let [source, target] = sample.cameras();
        assert_eq!(source[3], [0.0, 0.0, 0.0, 1.0]);
        let pivot: Axis = std::array::from_fn(|i| LEVEL[2][i] * 4.0);
        let view = |m: [[f32; 4]; 4], p: Axis| -> Axis {
            std::array::from_fn(|j| p[0] * m[0][j] + p[1] * m[1][j] + p[2] * m[2][j] + m[3][j])
        };
        let from_source = view(source, pivot);
        let from_target = view(target, pivot);
        for got in [from_source, from_target] {
            near(got[0], 0.0);
            near(got[1], 0.0);
            near(got[2], 4.0);
        }
        let flat = frame
            .pose(1.0, frame, input, b.at, true, Tuning { orbit: false, ..orbit })
            .unwrap();
        assert_eq!(flat.cameras()[1][3], [0.0, 0.0, 0.0, 1.0]);
        let native = frame.pose(1.0, frame, input, b.at, false, orbit).unwrap();
        assert_eq!(native.eye, [0.0; 3]);
    }

    fn project(m: Matrix, [u, v]: [f32; 2]) -> [f32; 2] {
        let [x, y, z] = m.map(|[a, b, c, _]| a * (2. * u - 1.) + b * (1. - 2. * v) + c);
        assert!(z > 0.0);
        [0.5 + 0.5 * x / z, 0.5 - 0.5 * y / z]
    }

    fn near(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-5, "{a} vs {b}");
    }

    fn shot(at: Instant, heading: f32) -> Shot {
        Shot {
            at,
            axes: turned(LEVEL, [heading, 0.0]),
            position: [0.0; 3],
            fov: FOV,
            aspect: ASPECT,
            consumed: Some([0; 2]),
            pad: Pad::default(),
            look: None,
            tick: None,
            reset: false,
        }
    }

    fn direct(dx: i32) -> Mouse {
        Mouse {
            consumed: [0; 2],
            pending: [dx, 0],
            radians: [-0.001, -0.001],
        }
    }

    #[test]
    fn inverse_map_uses_half_vertical_fov_and_correct_screen_signs() {
        let y = (FOV * 0.5).tan();
        let angle = 0.02f32;
        let yaw = rotation(LEVEL, turned(LEVEL, [-angle, 0.]), FOV, ASPECT, [0.0; 3])
            .unwrap()
            .matrix;
        let pitch = rotation(LEVEL, turned(LEVEL, [0., angle]), FOV, ASPECT, [0.0; 3])
            .unwrap()
            .matrix;
        let [x, v] = project(yaw, [0.5; 2]);
        near(x, 0.5 + 0.5 * angle.tan() / (y * ASPECT));
        near(v, 0.5);
        let [x, v] = project(pitch, [0.5; 2]);
        near(x, 0.5);
        near(v, 0.5 - 0.5 * angle.tan() / y);
        assert!(project(yaw, [1., 0.5])[0] > 1.0);
        assert!(rotation(LEVEL, LEVEL, FOV, ASPECT, [0.0; 3]).is_none());
    }

    #[test]
    fn combined_turn_round_trips_off_axis_rays_and_ignores_translation() {
        let [r, u, f] = turned(LEVEL, [0.25, 0.35]);
        let at = |p| capture([r, u, f, p], FOV, ASPECT, false).unwrap().axes;
        let a = at([0.; 3]);
        assert_eq!(a, at([55., -1000., 10.]));
        let b = turned(a, [-0.02, 0.015]);
        let forward = rotation(a, b, FOV, ASPECT, [0.0; 3]).unwrap().matrix;
        let back = rotation(b, a, FOV, ASPECT, [0.0; 3]).unwrap().matrix;
        for uv in [[0., 0.], [0.3, 0.75], [1., 1.]] {
            let got = project(back, project(forward, uv));
            near(got[0], uv[0]);
            near(got[1], uv[1]);
        }
        assert!(capture([r, u, r, [0.; 3]], FOV, ASPECT, false).is_none());
        assert!(capture([r, [f32::NAN; 3], f, [0.; 3]], FOV, ASPECT, false).is_none());
        assert!(capture([r, u, f, [0.; 3]], f32::NAN, ASPECT, false).is_none());
    }

    #[test]
    fn generated_source_is_interpolated_but_target_updates_each_time() {
        let t = Instant::now();
        let a = shot(t, 0.);
        let b = Shot {
            consumed: Some([20, 0]),
            ..shot(t + STEP, -0.02)
        };
        let frame = Frame {
            previous: a,
            current: b,
            epoch: 1,
            pivot: None,
        };
        let sample = |fraction, pending| {
            frame.matrix(
                fraction,
                frame,
                Some(Mouse {
                    consumed: [20, 0],
                    ..direct(pending)
                }),
                b.at,
            )
        };
        let center = |m| project(m, [0.5; 2])[0];
        let first = center(sample(0.25, 0).unwrap());
        let third = center(sample(0.75, 0).unwrap());
        assert!(first > third && third > 0.5);
        assert!(sample(1., 0).is_none());
        let real = center(sample(1., 6).unwrap());
        assert!(real > 0.5 && center(sample(1., 9).unwrap()) > real);
        let pulled = Mouse {
            consumed: [26, 0],
            ..direct(0)
        };
        let before = frame.matrix(1., frame, Some(pulled), b.at).unwrap();
        near(center(before), real);
        let latest = Frame {
            previous: b,
            current: Shot {
                consumed: Some([26, 0]),
                ..shot(t + STEP * 2, -0.026)
            },
            epoch: 1,
            pivot: None,
        };
        near(
            center(
                frame
                    .matrix(1., latest, Some(pulled), latest.current.at)
                    .unwrap(),
            ),
            real,
        );
        assert!(
            latest
                .matrix(1., latest, Some(pulled), latest.current.at)
                .is_none()
        );
    }

    fn controller_frame() -> Frame {
        let t = Instant::now();
        let pad = Pad {
            axes: [0.8, 0.0],
            run: 1,
        };
        let a = Shot {
            pad,
            ..shot(t, 0.0)
        };
        let b = Shot {
            pad,
            look: Some(Look::new(t + STEP, pad.run, [-0.02, 0.0])),
            ..shot(t + STEP, -0.02)
        };
        Frame {
            previous: a,
            current: b,
            epoch: 0,
            pivot: None,
        }
    }

    fn next_look(frame: Frame, now: Instant) -> Input {
        Input {
            pad: frame.current.pad,
            look: Some(Look::new(now, frame.current.pad.run, [-0.08, 0.0])),
            mouse: None,
            cutoff: now,
        }
    }

    const DEFAULT_TUNING: Tuning = Tuning {
        strength: 1.0,
        lead: None,
        orbit: false,
    };

    #[test]
    fn neutral_stick_and_reversal_discard_pending_controller_angles() {
        let frame = controller_frame();
        let now = frame.current.at + STEP;
        let input = next_look(frame, now);
        for pad in [
            Pad {
                axes: [0.0; 2],
                ..input.pad
            },
            Pad {
                axes: [-0.8, 0.0],
                ..input.pad
            },
            Pad {
                run: input.pad.run + 1,
                ..input.pad
            },
        ] {
            let input = Input { pad, ..input };
            assert_eq!(frame.pad_correction(frame, input, 0.5).0, [0.0; 2]);
            assert!(
                frame
                    .pose(1.0, frame, input, now, true, DEFAULT_TUNING)
                    .is_none()
            );
        }
    }

    #[test]
    fn late_look_is_capped_by_the_observed_turn_times_lead() {
        let frame = controller_frame();
        let now = frame.current.at + STEP;
        let input = next_look(frame, now);
        for lead in [0.1, 0.25, 0.5, 1.0] {
            let (delta, source) = frame.pad_correction(frame, input, lead);
            assert_eq!(source, "title look");
            assert!(delta[0].abs() <= 0.02 * lead);
            near(delta[0], -0.02 * lead);
        }
        let fading = Input {
            pad: Pad {
                axes: [0.25, 0.0],
                ..input.pad
            },
            ..input
        };
        assert!(frame.pad_correction(frame, fading, 0.5).0[0].abs() < 0.001);
        for fraction in [0.25, 0.5, 0.75, 1.0] {
            let sample = frame
                .pose(fraction, frame, input, now, true, DEFAULT_TUNING)
                .unwrap();
            let [[from, _, _], [to, _, _]] = sample.yaw_pitch_roll_degrees();
            near((to - from).to_radians(), -0.01);
            let [source, target] = sample.cameras();
            assert_eq!(source[3], [0.0, 0.0, 0.0, 1.0]);
            assert_eq!(target[3], source[3]);
            let rendered = between(frame.previous.axes, frame.current.axes, fraction);
            for (row, forward) in source.iter().zip(rendered[2]) {
                near(row[2], forward);
            }
        }
    }

    #[test]
    fn rendered_camera_progress_is_used_once_when_available() {
        let frame = controller_frame();
        let now = frame.current.at + STEP;
        let input = next_look(frame, now);
        let c = Shot {
            pad: input.pad,
            ..shot(now, -0.026)
        };
        let newer = Frame {
            previous: frame.current,
            current: c,
            ..frame
        };
        let (delta, source) = frame.pad_correction(newer, input, 0.5);
        assert_eq!(source, "title camera");
        near(delta[0], -0.003);
    }

    #[test]
    fn real_frame_with_no_new_angles_stays_at_identity() {
        let frame = controller_frame();
        for elapsed in [Duration::ZERO, Duration::from_millis(6), STEP] {
            let now = frame.current.at + elapsed;
            let input = Input {
                pad: frame.current.pad,
                look: frame.current.look,
                mouse: None,
                cutoff: now,
            };
            for fraction in [0.25, 0.5, 0.75, 1.0] {
                assert!(
                    frame
                        .pose(fraction, frame, input, now, true, DEFAULT_TUNING)
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn zero_strength_is_identity_and_delay_cannot_replay_pre_render_input() {
        let frame = controller_frame();
        let now = frame.current.at + STEP;
        let input = next_look(frame, now);
        let zero = Tuning {
            strength: 0.0,
            ..DEFAULT_TUNING
        };
        let delayed = Input {
            look: frame.current.look,
            cutoff: frame.current.at,
            ..input
        };
        for fraction in [0.25, 1.0] {
            assert!(
                frame
                    .pose(fraction, frame, input, now, true, zero)
                    .is_none()
            );
            assert!(
                frame
                    .pose(fraction, frame, delayed, now, true, DEFAULT_TUNING)
                    .is_none()
            );
            let mouse = Input {
                mouse: Some(direct(8)),
                ..input
            };
            assert!(
                frame
                    .pose(fraction, frame, mouse, now, false, zero)
                    .is_none()
            );
        }
    }

    #[test]
    fn only_a_present_advances_the_source_and_resets_are_sticky() {
        let t = Instant::now();
        let mut h = History::default();
        h.submit(Some(shot(t, 0.)));
        assert!(h.take().is_none());
        h.submit(Some(shot(t + STEP, 0.01)));
        h.submit(Some(shot(t + STEP * 2, 0.02)));
        let f = h.take().unwrap();
        assert_eq!(f.previous.at, t);
        assert_eq!(f.current.at, t + STEP * 2);
        h.submit(Some(Shot {
            reset: true,
            ..shot(t + STEP * 3, 0.)
        }));
        h.submit(Some(shot(t + STEP * 4, 0.)));
        assert!(h.take().is_none());
        assert!(h.latest.is_none());
        h.submit(Some(shot(t + STEP * 5, 0.)));
        assert_eq!(h.take().unwrap().previous.at, t + STEP * 4);
    }

    #[test]
    fn resets_cuts_missing_dispatches_and_stale_input_fail_closed() {
        let t = Instant::now();
        let mut h = History::default();
        h.submit(Some(shot(t, 0.)));
        assert!(h.take().is_none());
        h.submit(Some(shot(t + STEP, 0.)));
        let frame = h.take().unwrap();
        assert!(
            frame
                .matrix(1., frame, Some(direct(8)), t + STEP * 6)
                .is_none()
        );
        assert!(
            frame
                .matrix(1., frame, Some(direct(1000)), t + STEP)
                .is_none()
        );
        assert!(
            frame
                .matrix(
                    1.,
                    frame,
                    Some(Mouse {
                        radians: [f32::NAN; 2],
                        ..direct(8)
                    }),
                    t + STEP
                )
                .is_none()
        );
        h.submit(Some(Shot {
            reset: true,
            ..shot(t + STEP * 2, 0.)
        }));
        assert!(h.take().is_none());
        h.submit(Some(shot(t + STEP * 3, 0.)));
        let new = h.take().unwrap();
        assert!(
            frame
                .matrix(1., new, Some(direct(4)), new.current.at)
                .is_none()
        );
        h.submit(Some(shot(t + STEP * 4, 1.)));
        assert!(h.take().is_none());
        h.submit(Some(Shot {
            fov: 0.5,
            ..shot(t + STEP * 5, 1.)
        }));
        assert!(h.take().is_none());
        assert!(h.take().is_none());
        h.submit(Some(shot(t + STEP * 6, 0.)));
        assert!(h.take().is_none());
    }
}
