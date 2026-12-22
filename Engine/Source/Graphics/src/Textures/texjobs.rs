use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug)]
pub struct Title {
    pub limits: usize,
    pub step: usize,
    pub speed_threshold: usize,
}

static AT: OnceLock<Title> = OnceLock::new();

const MOST: u32 = 400;
const STEP: u32 = 25;
const NEVER: f32 = 1.0e9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Off,
    Auto,
    Percent(u32),
}

fn asked_for(text: Option<&str>) -> Asked {
    match text.map(str::trim) {
        None | Some("") | Some("0" | "off" | "OFF" | "false" | "100") => Asked::Off,
        Some("auto" | "AUTO" | "on" | "ON" | "1" | "true") => Asked::Auto,
        Some(number) => number.parse::<u32>().map_or(Asked::Off, |p| {
            if p <= 100 {
                Asked::Off
            } else {
                Asked::Percent(p.clamp(100, MOST))
            }
        }),
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| asked_for(std::env::var("LEILA_TEX_JOB_LIMITS").ok().as_deref()))
}

fn demote_off() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| {
        matches!(
            std::env::var("LEILA_TEX_SPEED_DEMOTE")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "off" | "OFF" | "false")
        )
    })
}

fn percent_for(interval_us: u64, step_ms: u32) -> u32 {
    if interval_us == 0 || step_ms == 0 {
        return 100;
    }
    let percent = u64::from(step_ms) * 100_000 / interval_us;
    (percent as u32 / STEP * STEP).clamp(100, MOST)
}

fn settled(held: u32, wanted: u32) -> u32 {
    if held.abs_diff(wanted) >= STEP {
        wanted
    } else {
        held
    }
}

const UNBOUNDED: u32 = 1 << 16;

fn scaled(own: u32, percent: u32) -> u32 {
    if own >= UNBOUNDED {
        return own;
    }
    (u64::from(own) * u64::from(percent) / 100).min(u64::from(u32::MAX - 1)) as u32
}

fn own_of(now: u32, wrote: u32, own: u32) -> u32 {
    if now == wrote { own } else { now }
}

static SMOOTHED: AtomicU32 = AtomicU32::new(0);
static PERCENT: AtomicU32 = AtomicU32::new(100);
static OWN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static WROTE: [AtomicU32; 3] = [const { AtomicU32::new(u32::MAX) }; 3];

pub fn install(at: Title) {
    if AT.set(at).is_ok() {
        tracing::info!(
            limits = ?asked(),
            speed_demote = if demote_off() { "off" } else { "the title's" },
            "texture streaming: the mip job limits follow the frame rate (LEILA_TEX_JOB_LIMITS=auto or 1-400; \
             default off leaves the title's; LEILA_TEX_SPEED_DEMOTE=off keeps full bands at speed)"
        );
    }
}

unsafe fn hold(i: usize, address: usize, wanted: impl FnOnce(u32) -> u32) {
    let value = unsafe { std::sync::atomic::AtomicU32::from_ptr(address as *mut u32) };
    let now = value.load(Relaxed);
    let wrote = WROTE[i].load(Relaxed);
    let own = own_of(now, wrote, OWN[i].load(Relaxed));
    OWN[i].store(own, Relaxed);
    let want = wanted(own);
    if want == now || value.compare_exchange(now, want, Relaxed, Relaxed).is_ok() {
        WROTE[i].store(want, Relaxed);
    }
}

pub(crate) fn frame() {
    let Some(at) = AT.get() else { return };
    let step = unsafe { std::ptr::read_volatile(at.step as *const u32) };
    if step != 0 {
        let before = SMOOTHED.load(Relaxed);
        let now = step.min(1000) * 16;
        SMOOTHED.store(
            if before == 0 {
                now
            } else {
                before - before / 16 + now / 16
            },
            Relaxed,
        );
    }
    let percent = match asked() {
        Asked::Off => 100,
        Asked::Percent(p) => p,
        Asked::Auto => settled(
            PERCENT.load(Relaxed),
            percent_for(crate::frame::interval_us(), SMOOTHED.load(Relaxed) / 16),
        ),
    };
    let before = PERCENT.swap(percent, Relaxed);
    let off = demote_off();
    unsafe {
        for i in 0..2 {
            hold(i, at.limits + 4 * i, |own| scaled(own, percent));
        }
        hold(2, at.speed_threshold, |own| {
            if off && own != 0 {
                NEVER.to_bits()
            } else {
                own
            }
        });
    }
    say(before, percent);
}

static SAID_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static UNSAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const SAY_EVERY: u64 = 600;

fn worth_saying(said: u64, frame: u64, changed: bool, known: bool) -> bool {
    if said == u64::MAX {
        return known;
    }
    changed && frame.saturating_sub(said) >= SAY_EVERY
}

fn say(before: u32, percent: u32) {
    let own = [OWN[0].load(Relaxed), OWN[1].load(Relaxed)];
    let frame = crate::frame::current();
    if before != percent {
        UNSAID.store(true, Relaxed);
    }
    if !worth_saying(
        SAID_AT.load(Relaxed),
        frame,
        UNSAID.load(Relaxed),
        own != [0, 0],
    ) {
        return;
    }
    SAID_AT.store(frame, Relaxed);
    UNSAID.store(false, Relaxed);
    tracing::info!(
        percent,
        own = ?own,
        held = ?[scaled(own[0], percent), scaled(own[1], percent)],
        step_ms = SMOOTHED.load(Relaxed) / 16,
        interval_us = crate::frame::interval_us(),
        "texture streaming: mip job limits (fresh loads, entries) at the title's own times the frames it misses"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_make_up_for_the_frames_the_title_misses() {
        const SIXTY: u64 = 16_667;
        const THIRTY: u64 = 33_333;
        assert_eq!(percent_for(SIXTY, 16), 100);
        assert_eq!(percent_for(SIXTY, 17), 100);
        assert_eq!(percent_for(SIXTY, 8), 100);
        assert_eq!(percent_for(SIXTY, 40), 225);
        assert_eq!(percent_for(SIXTY, 47), 275);
        assert_eq!(percent_for(SIXTY, 52), 300);
        assert_eq!(percent_for(SIXTY, 100), MOST);
        assert_eq!(percent_for(SIXTY, 5000), MOST);
        assert_eq!(percent_for(THIRTY, 40), 100);
        assert_eq!(percent_for(THIRTY, 52), 150);
        assert_eq!(percent_for(0, 40), 100);
        assert_eq!(percent_for(SIXTY, 0), 100);
    }

    #[test]
    fn the_percentage_moves_in_quarter_steps_and_settles() {
        assert_eq!(settled(100, 125), 125);
        assert_eq!(settled(100, 150), 150);
        assert_eq!(settled(125, 100), 100);
        assert_eq!(settled(200, 225), 225);
        assert_eq!(settled(200, 250), 250);
        assert_eq!(settled(114, 125), 114);
    }

    #[test]
    fn a_limit_is_scaled_from_the_titles_own_and_unbounded_left_alone() {
        assert_eq!(scaled(128, 225), 288);
        assert_eq!(scaled(1, 225), 2);
        assert_eq!(scaled(UNBOUNDED, 400), UNBOUNDED);
        assert_eq!(scaled(u32::MAX, 400), u32::MAX);
        assert_eq!(own_of(192, 192, 128), 128);
        assert_eq!(own_of(128, 192, 128), 128);
        assert_eq!(own_of(500, 192, 128), 500);
        assert_eq!(own_of(192, u32::MAX, 0), 192);
    }

    #[test]
    fn the_switch_keeps_the_title_limits_unless_asked() {
        assert_eq!(asked_for(None), Asked::Off);
        assert_eq!(asked_for(Some("")), Asked::Off);
        assert_eq!(asked_for(Some("0")), Asked::Off);
        assert_eq!(asked_for(Some("off")), Asked::Off);
        assert_eq!(asked_for(Some("100")), Asked::Off);
        assert_eq!(asked_for(Some("auto")), Asked::Auto);
        assert_eq!(asked_for(Some("1")), Asked::Auto);
        assert_eq!(asked_for(Some("on")), Asked::Auto);
        assert_eq!(asked_for(Some("225")), Asked::Percent(225));
        assert_eq!(asked_for(Some("50")), Asked::Off);
        assert_eq!(asked_for(Some("900")), Asked::Percent(MOST));
        assert_eq!(asked_for(Some("soon")), Asked::Off);
    }

    #[test]
    fn a_line_is_said_once_known_then_throttled() {
        assert!(!worth_saying(u64::MAX, 10, false, false));
        assert!(worth_saying(u64::MAX, 10, false, true));
        assert!(!worth_saying(10, 500, true, true));
        assert!(worth_saying(10, 610, true, true));
        assert!(!worth_saying(10, 610, false, true));
    }
}
