use super::super::*;
use super::*;

const LEVEL: Basis = [[1., 0., 0.], [0., 0., 1.], [0., 1., 0.]];
const FOV: f32 = std::f32::consts::FRAC_PI_3;
const ASPECT: f32 = 16. / 9.;
const POLL: f64 = 0.008;

type Stick = fn(f64) -> f32;

const PUSHED: f64 = 1.4;

fn push_and_let_go(t: f64) -> f32 {
    if (0.2..0.8).contains(&t) || (PUSHED..2.8).contains(&t) { 0.9 } else { 0.0 }
}

fn there_and_back(t: f64) -> f32 {
    match t {
        t if (0.2..0.8).contains(&t) || (PUSHED..2.1).contains(&t) => 0.9,
        t if (2.1..2.8).contains(&t) => -0.9,
        _ => 0.0,
    }
}

struct Play {
    stick: Stick,
    speed: f64,
    fps: f64,
    times: u32,
    ours: bool,
    jitter: f64,
}

#[derive(Clone, Copy)]
struct Shown {
    at: f64,
    real: bool,
    drawn: f64,
    heading: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Alone,
    Carried,
}

enum Event {
    Stick(f32),
    Look(u32, f32),
    Built,
    Begun,
    Drawn(usize),
    Show { frame: usize, fraction: f32 },
}

fn play(p: &Play, way: Way) -> Vec<Shown> {
    let start = Instant::now();
    let at = |t: f64| start + Duration::from_secs_f64(t);
    let mut events: Vec<(f64, Event)> = Vec::new();
    let mut t = 0.0;
    while t < 4.0 {
        events.push((t, Event::Stick((p.stick)(t))));
        t += POLL;
    }
    let base = 1.0 / p.fps;
    let mut random = 0x2545_F491u32;
    let mut tick = 0.0f64;
    let mut length = base;
    let mut heading = 0.0f64;
    let mut headings = Vec::new();
    let mut before: Option<f64> = None;
    let mut interval = base;
    for frame in 0..(3.8 / base) as usize {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        let last = length;
        length = base * (1.0 + p.jitter * (f64::from(random % 2001) / 1000.0 - 1.0));
        let pad = f64::from((p.stick)((tick / POLL).floor() * POLL));
        let look = -(pad * p.speed * last);
        heading += look;
        headings.push(if p.ours { heading } else { 0.3 });
        events.push((tick + 0.4 * length, Event::Look(frame as u32, look as f32)));
        let built = tick + length - 0.001;
        events.push((built, Event::Built));
        events.push((built + 0.0005, Event::Begun));
        events.push((built + 0.012, Event::Drawn(frame)));
        let made = built + 0.055;
        if let Some(before) = before {
            interval = (interval + (made - before)) / 2.0;
        }
        before = Some(made);
        if frame > 0 {
            for i in 1..=p.times {
                let when = made + interval * f64::from(i - 1) / f64::from(p.times);
                events.push((when, Event::Show { frame, fraction: i as f32 / p.times as f32 }));
            }
        }
        tick += length;
    }
    events.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut track = Track::new();
    let mut carry = Carry::new();
    let mut controller = input::Controller::new();
    let mut shots: Vec<Option<Shot>> = vec![None; headings.len()];
    let mut newest = 0;
    let mut shown = Vec::new();
    for (time, event) in events {
        let now = at(time);
        match event {
            Event::Stick(x) => controller.set_stick(now, Some([x, 0.0])),
            Event::Look(tick, delta) => {
                track.look(now, tick, [delta, 0.0]);
                controller.record_look(now, tick, [delta, 0.0]);
            }
            Event::Built => track.built(now),
            Event::Begun => track.begun(),
            Event::Drawn(frame) => {
                newest = frame;
                shots[frame] = Some(Shot {
                    at: now,
                    axes: turned(LEVEL, [headings[frame] as f32, 0.0]),
                    position: [0.0; 3],
                    fov: FOV,
                    aspect: ASPECT,
                    consumed: None,
                    pad: controller.pad(now),
                    look: controller.look_at(now),
                    tick: track.drawn(),
                    reset: false,
                });
            }
            Event::Show { frame, fraction } => {
                let pair = |i: usize| Frame {
                    previous: shots[i - 1].unwrap(),
                    current: shots[i].unwrap(),
                    epoch: 0,
                    pivot: None,
                };
                let own = pair(frame);
                let sample = match way {
                    Way::Alone => {
                        let input = Input {
                            mouse: None,
                            pad: controller.pad(now),
                            look: controller.look_at(now),
                            cutoff: now,
                        };
                        let tuning = Tuning { strength: 1.0, lead: None, orbit: false };
                        own.pose(fraction, pair(newest), input, now, false, tuning)
                    }
                    Way::Carried => {
                        let ticks = own.drawn(fraction).unwrap();
                        let shift = carry.step(&track, now, &ticks, most(FOV, ASPECT), 1.0);
                        let source = own.source(fraction);
                        let tuning = Tuning { strength: 1.0, lead: None, orbit: false };
                        own.turned(fraction, source, source, shift, ("carried look", 1.0), false, tuning)
                    }
                };
                let source = own.source(fraction);
                let (was, is) = (headings[frame - 1], headings[frame]);
                let place = was + f64::from(fraction) * (is - was);
                shown.push(Shown {
                    at: time,
                    real: fraction == 1.0,
                    drawn: place,
                    heading: place + sample.map_or(0.0, |s| f64::from(camera_turn(source, s.dst)[0])),
                });
            }
        }
    }
    shown
}

fn uneven(shown: &[Shown], of: fn(&Shown) -> f64) -> f64 {
    let steps: Vec<f64> = shown.windows(2).map(|w| of(&w[1]) - of(&w[0])).collect();
    steps.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / steps.len() as f64
}

fn steady(shown: &[Shown]) -> Vec<Shown> {
    shown.iter().copied().filter(|s| (1.75..2.75).contains(&s.at)).collect()
}

const RATES: [f64; 4] = [15.0, 18.0, 21.0, 25.0];

fn each(stick: Stick, mut f: impl FnMut(&Play)) {
    for fps in RATES {
        for times in [1, 2, 4] {
            for speed in [0.25, 0.8, 2.2] {
                for jitter in [0.0, 0.12] {
                    f(&Play { stick, speed, fps, times, ours: true, jitter });
                }
            }
        }
    }
}

#[test]
fn the_shown_camera_turns_evenly_on_real_and_generated_pictures() {
    each(push_and_let_go, |p| {
        let all = play(p, Way::Carried);
        let name = format!("{} fps {}x speed {} jitter {}", p.fps, p.times, p.speed, p.jitter);
        for w in all.windows(2) {
            assert!(w[1].heading <= w[0].heading + 1e-5, "{name}: back at {:.3} s", w[1].at);
        }
        let (last, end) = (all.last().unwrap(), all.last().unwrap().drawn);
        assert!((last.heading - end).abs() < 1e-5, "{name}: ends {} from its place", last.heading - end);
        let turning = steady(&all);
        let steps: Vec<f64> = turning.windows(2).map(|w| w[0].heading - w[1].heading).collect();
        let mean = steps.iter().sum::<f64>() / steps.len() as f64;
        for (step, w) in steps.iter().zip(turning.windows(2)) {
            assert!(
                (mean * 0.75..=mean * 1.25).contains(step),
                "{name}: a step of {step:.5} to a {} picture at {:.3} s, {mean:.5} on average",
                if w[1].real { "real" } else { "generated" },
                w[1].at,
            );
        }
        let (with, without) = (uneven(&turning, |s| s.heading), uneven(&turning, |s| s.drawn));
        assert!(with <= without * 1.15 + mean * 0.03, "{name}: {with:.6} against {without:.6} without");
    });
}

#[test]
fn the_shift_never_drops_between_two_pictures() {
    let most = f64::from(most(FOV, ASPECT));
    for stick in [push_and_let_go as Stick, there_and_back] {
        each(stick, |p| {
            let all = play(p, Way::Carried);
            for w in all.windows(2) {
                let shift = |s: &Shown| s.heading - s.drawn;
                assert!(shift(&w[1]).abs() <= most + 1e-4);
                let gap = w[1].at - w[0].at;
                let drawn_step = (w[1].drawn - w[0].drawn).abs();
                let turn = drawn_step.max(0.9 * p.speed * (1.0 + 3.0 * p.jitter) * gap);
                let slow = most * gap / SLOW;
                let change = (shift(&w[1]) - shift(&w[0])).abs();
                let step = (w[1].heading - w[0].heading).abs();
                let name = format!("{} fps {}x speed {} jitter {}", p.fps, p.times, p.speed, p.jitter);
                assert!(step <= turn + slow + 1e-4, "{name}: a step of {step:.5} at {:.3} s", w[1].at);
                assert!(change <= 2.0 * turn + slow + 1e-4, "{name}: the shift jumps by {change:.5} at {:.3} s", w[1].at);
            }
        });
    }
}

fn reached(shown: &[Shown], angle: f64, of: fn(&Shown) -> f64) -> f64 {
    let before = shown.iter().rfind(|s| s.at < PUSHED).unwrap().drawn;
    shown.iter().find(|s| s.at > PUSHED && of(s) <= before - angle).unwrap().at
}

#[test]
fn the_camera_answers_sooner() {
    let mut lines = String::new();
    each(push_and_let_go, |p| {
        let sooner = |way| {
            let all = play(p, way);
            [0.01, 0.05].map(|a| (reached(&all, a, |s| s.drawn) - reached(&all, a, |s| s.heading)) * 1e3)
        };
        let rough = |way| {
            let all = steady(&play(p, way));
            let left = all.iter().filter(|s| (s.heading - s.drawn).abs() < 1e-5).count();
            (uneven(&all, |s| s.heading) * 1e3, uneven(&all, |s| s.drawn) * 1e3, left)
        };
        let ([first, later], [alone, _]) = (sooner(Way::Carried), sooner(Way::Alone));
        let ((carried, without, none), (old, _, dropped)) = (rough(Way::Carried), rough(Way::Alone));
        lines += &format!(
            "{:2} fps {}x {:.2} rad/s, ticks off by {:2.0}%: sooner by {first:5.1} and {later:5.1} ms (alone \
             {alone:5.1}); step to step {carried:.3} mrad carried, {old:.3} alone, {without:.3} without; left alone \
             {none} carried, {dropped} alone\n",
            p.fps, p.times, p.speed, p.jitter * 100.0
        );
        assert_eq!(none, 0, "a picture of a steady turn is not moved");
        assert!(first >= 0.0 && later >= 0.0, "later than without: {first} {later}");
        if p.times == 4 {
            assert!(first > 5.0, "{} fps {}x: only {first} ms", p.fps, p.times);
        }
    });
    eprintln!("{lines}");
}

#[test]
fn another_camera_is_left_alone() {
    each(push_and_let_go, |p| {
        let all = play(&Play { ours: false, ..*p }, Way::Carried);
        for s in all {
            assert!((s.heading - s.drawn).abs() < 1e-5, "moved by {}", s.heading - s.drawn);
        }
    });
}

#[test]
fn a_cut_starts_afresh_and_a_long_gap_too() {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut track = Track::new();
    for i in 0..20u32 {
        track.look(t + ms(50) * i, i, [-0.02, 0.0]);
        track.built(t + ms(50) * i);
    }
    track.begun();
    let node = |i: u32| Node { at: t + ms(50) * i, total: [-0.02 * f64::from(i + 1), 0.0] };
    let ticks = |i: u32, epoch| Drawn { from: node(i - 1), to: node(i), fraction: 1.0, turned: [-0.02, 0.0], epoch };
    let mut carry = Carry::new();
    let mut shift = 0.0;
    for i in 1..12u32 {
        shift = carry.step(&track, t + ms(50) * i + ms(150), &ticks(i, 1), 0.03, 1.0)[0];
    }
    assert!(shift < -0.01, "{shift}");
    assert_eq!(carry.step(&track, t + ms(50) * 12 + ms(150), &ticks(12, 2), 0.03, 1.0)[0], 0.0);
    assert_eq!(carry.step(&track, t + ms(50) * 12 + ms(650), &ticks(12, 2), 0.03, 1.0)[0], 0.0);
}

#[test]
fn a_look_counts_once_and_goes_with_the_frame_that_shows_it() {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut track = Track::new();
    track.look(t, 1, [-0.01, 0.002]);
    track.look(t + ms(1), 1, [-0.01, 0.002]);
    track.built(t + ms(40));
    track.begun();
    track.look(t + ms(50), 2, [-0.03, 0.0]);
    assert!((track.drawn().unwrap().total[0] + 0.01).abs() < 1e-6);
    track.built(t + ms(90));
    track.built(t + ms(140));
    assert_eq!(track.nodes.len(), 3);
    let half = track.at(t + ms(25)).unwrap();
    assert!((half[0] + 0.025).abs() < 1e-6 && (half[1] - 0.002).abs() < 1e-6);
}
