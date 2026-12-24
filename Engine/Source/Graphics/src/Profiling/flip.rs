use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub const LANES_FREE: u64 = 1;
pub const JOB_BELOW: u64 = 1 << 1;
pub const JOB_SPILL: u64 = 1 << 2;
pub const COMPARE_IN_PLACE: u64 = 1 << 3;
pub const RT_LEAN: u64 = 1 << 4;
pub const JOB_ROOM: u64 = 1 << 5;
pub const JOB_LEVEL: u64 = 1 << 6;
pub const CLEAR_LOW: u64 = 1 << 7;
pub const CLEAR_LISTS_MOST: u64 = 1 << 8;
pub const LISTS_OVER: u64 = 1 << 9;
pub const LISTS_READY: u64 = 1 << 10;
pub const COPIES_FIRST: u64 = 1 << 11;
pub const COPIES_AHEAD: u64 = 1 << 12;
pub const FG_COMPUTE: u64 = 1 << 13;
pub const SETTINGS: u64 = 1 << 14;
pub const PAGES_CHANGED: u64 = 1 << 15;
pub const COPY_LAST_BYTES: u64 = 1 << 16;
pub const BARRIER_RANGES: u64 = 1 << 17;
pub const BARRIER_COVERED: u64 = 1 << 18;
pub const BARRIER_READS: u64 = 1 << 19;
pub const BARRIER_EARLY: u64 = 1 << 20;
pub const DROP_UAV_WAITS: u64 = 1 << 21;
pub const NO_PIXELS: u64 = 1 << 22;
pub const NO_SHADOW_DRAWS: u64 = 1 << 23;
pub const NO_MAIN_DRAWS: u64 = 1 << 24;
pub const NO_SCREEN_DRAWS: u64 = 1 << 25;
pub const NO_RAY_HITS: u64 = 1 << 26;
pub const HALF_RAY_HITS: u64 = 1 << 27;
pub const NO_SHADOW_RAYS: u64 = 1 << 28;
pub const RAYS_MISS: u64 = 1 << 29;
pub const NO_PROBES: u64 = 1 << 30;
pub const NO_VOLUMETRICS: u64 = 1 << 31;
pub const NO_SIMS: u64 = 1 << 32;
pub const NO_BUILDS: u64 = 1 << 33;
pub const NO_UPSCALE: u64 = 1 << 34;
pub const NO_FRAMEGEN: u64 = 1 << 35;
pub const STATE_TWICE: u64 = 1 << 36;
pub const COMPARE_WATCH: u64 = 1 << 37;
pub const COMPARE_ONCE: u64 = 1 << 38;
pub const NO_COMPARE: u64 = 1 << 39;
pub const HEAP_STREAM: u64 = 1 << 40;
pub const HEAP_IN_PLACE: u64 = 1 << 41;
pub const HEAP_IN_PLACE_ALL: u64 = 1 << 42;
pub const VIDEO_DIRECT: u64 = 1 << 43;
pub const NO_VIDEO: u64 = 1 << 44;
pub const ARENA_WARM: u64 = 1 << 45;
pub const LISTS_WORDS: u64 = 1 << 46;
pub const LISTS_STATE: u64 = 1 << 47;
pub const LISTS_UNBOUND: u64 = 1 << 48;
pub const COMPARE_LATER: u64 = 1 << 51;
pub const COMPARE_SMALL: u64 = 1 << 52;
pub const TAKEN_WATCH: u64 = 1 << 53;
pub const HEAP_PAGES: u64 = 1 << 54;
pub const HEAP_FROZEN: u64 = 1 << 55;
pub const CORES: u64 = JOB_SPILL | CLEAR_LOW | CLEAR_LISTS_MOST | LISTS_OVER | LISTS_READY;

static STATE: Alone = Alone(AtomicU64::new(0));

#[repr(align(128))]
struct Alone(AtomicU64);

#[inline]
pub fn on(bit: u64) -> bool {
    STATE.0.load(Relaxed) & bit != 0
}

pub static JOBS_MOVED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

pub static CLEARED: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

pub static TRANSLATORS_LEVEL: AtomicBool = AtomicBool::new(false);
pub static TRANSLATORS_OVER: AtomicBool = AtomicBool::new(false);
pub static TRANSLATORS_READY: AtomicBool = AtomicBool::new(false);

pub(crate) const OVER_MOST: usize = 4;
pub(crate) const OVER_US: u64 = 4000;

static OVER: AtomicUsize = AtomicUsize::new(0);
static STAYS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn take_over() -> bool {
    if !TRANSLATORS_OVER.load(Relaxed) || !TRANSLATORS_LEVEL.load(Relaxed) {
        return false;
    }
    if OVER.fetch_add(1, Relaxed) >= OVER_MOST {
        OVER.fetch_sub(1, Relaxed);
        return false;
    }
    RAISED.fetch_add(1, Relaxed);
    true
}

pub(crate) fn leave_over(us: Option<u64>, cut: bool) {
    OVER.fetch_sub(1, Relaxed);
    if let Some(us) = us {
        STAYS[0].fetch_add(1, Relaxed);
        STAYS[1].fetch_add(us, Relaxed);
        STAYS[2].fetch_max(us, Relaxed);
        STAYS[3].fetch_add(u64::from(cut), Relaxed);
    }
}

#[inline]
pub(crate) fn resting_translator() -> i32 {
    if TRANSLATORS_READY.load(Relaxed) && TRANSLATORS_LEVEL.load(Relaxed) { 2 } else { 0 }
}

static RESTED: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn rests_at(priority: i32) {
    if priority != 0 {
        RESTED.fetch_add(1, Relaxed);
    }
}

static RAISED: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn wanted_translator() -> i32 {
    if !TRANSLATORS_LEVEL.load(Relaxed) {
        return 1;
    }
    RAISED.fetch_add(1, Relaxed);
    2
}

pub(crate) fn after_over() -> i32 {
    if TRANSLATORS_LEVEL.load(Relaxed) { 2 } else { 1 }
}

static SIDE_ASKED: AtomicU8 = AtomicU8::new(0);
static SIDE_TOOK: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Took {
    Given = 1,
    NoChange,
    Refused,
}

#[inline]
pub fn settings_wait() -> bool {
    SIDE_ASKED.load(Relaxed) != 0
}

pub fn take_settings() -> Option<bool> {
    match SIDE_ASKED.swap(0, Relaxed) {
        0 => None,
        side => Some(side == 2),
    }
}

pub fn settings_took(took: Took) {
    SIDE_TOOK.store(took as u8, Relaxed);
}

fn side(state: u64) -> u8 {
    1 + u8::from(state & SETTINGS != 0)
}

fn settings_idle(asked: u8, took: u8) -> Option<&'static str> {
    match (asked, took) {
        (0, 1) => None,
        (0, 2) => Some("the title took no change of its settings"),
        (0, 3) => Some("nothing in LEILA_FLIP_SETTINGS can be switched while the title runs"),
        _ => Some("the settings were not handed over (the title did not ask for them)"),
    }
}

pub(crate) static COPIES_SENT: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

#[cfg(test)]
pub(crate) static STANDING: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
struct Arm {
    name: String,
    state: u64,
}

fn arm(text: &str) -> Option<Arm> {
    let mut state = 0;
    for part in text.split('+') {
        state |= match part.trim() {
            "none" => 0,
            "lanes_free" => LANES_FREE,
            "job_below" => JOB_BELOW,
            "job_spill" => JOB_SPILL,
            "job_room" => JOB_SPILL | JOB_ROOM,
            "job_level" => JOB_SPILL | JOB_LEVEL,
            "job_over" => JOB_SPILL | JOB_LEVEL | LISTS_OVER,
            "job_ready" => JOB_SPILL | JOB_LEVEL | LISTS_READY,
            "lists_over" => LISTS_OVER,
            "lists_ready" => LISTS_READY,
            "clear_low" => CLEAR_LOW,
            "clear_lists_most" => CLEAR_LISTS_MOST,
            "compare_in_place" => COMPARE_IN_PLACE,
            "rt_lean" => RT_LEAN,
            "copies_first" => COPIES_FIRST,
            "copies_ahead" => COPIES_AHEAD,
            "fg_compute" => FG_COMPUTE,
            "settings" => SETTINGS,
            "pages_changed" => PAGES_CHANGED,
            "copy_last_bytes" => COPY_LAST_BYTES,
            "barrier_ranges" => BARRIER_RANGES,
            "barrier_covered" => BARRIER_COVERED,
            "barrier_reads" => BARRIER_READS,
            "barrier_early" => BARRIER_EARLY,
            "drop_uav_waits" => DROP_UAV_WAITS,
            "no_pixels" => NO_PIXELS,
            "no_shadow_draws" => NO_SHADOW_DRAWS,
            "no_main_draws" => NO_MAIN_DRAWS,
            "no_screen_draws" => NO_SCREEN_DRAWS,
            "no_draws" => NO_SHADOW_DRAWS | NO_MAIN_DRAWS | NO_SCREEN_DRAWS,
            "no_ray_hits" => NO_RAY_HITS,
            "half_ray_hits" => HALF_RAY_HITS,
            "no_shadow_rays" => NO_SHADOW_RAYS,
            "rays_miss" => RAYS_MISS,
            "no_ray_traces" => NO_SHADOW_RAYS | RAYS_MISS,
            "no_probes" => NO_PROBES,
            "no_volumetrics" => NO_VOLUMETRICS,
            "no_sims" => NO_SIMS,
            "no_builds" => NO_BUILDS,
            "no_upscale" => NO_UPSCALE,
            "no_framegen" => NO_FRAMEGEN,
            "state_twice" => STATE_TWICE,
            "compare_watch" => COMPARE_WATCH,
            "compare_once" => COMPARE_ONCE,
            "no_compare" => NO_COMPARE,
            "compare_later" => COMPARE_LATER,
            "compare_small" => COMPARE_SMALL,
            "taken_watch" => TAKEN_WATCH,
            "heap_stream" => HEAP_STREAM,
            "heap_in_place" => HEAP_IN_PLACE,
            "heap_in_place_all" => HEAP_IN_PLACE_ALL,
            "video_direct" => VIDEO_DIRECT,
            "no_video" => NO_VIDEO,
            "arena_warm" => ARENA_WARM,
            "lists_words" => LISTS_WORDS,
            "lists_state" => LISTS_STATE,
            "lists_unbound" => LISTS_UNBOUND,
            "heap_pages" => HEAP_PAGES,
            "heap_frozen" => HEAP_FROZEN,
            _ => return None,
        };
    }
    Some(Arm { name: text.to_owned(), state })
}

fn arms(text: &str) -> Result<Vec<Arm>, &str> {
    text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| arm(s).ok_or(s)).collect()
}

fn plan() -> &'static [Arm] {
    static PLAN: OnceLock<Vec<Arm>> = OnceLock::new();
    PLAN.get_or_init(|| {
        let Ok(text) = std::env::var("LEILA_FLIP") else { return Vec::new() };
        match arms(&text) {
            Ok(plan) => {
                if !plan.is_empty() {
                    tracing::info!(arms = plan.len(), "flip (LEILA_FLIP={text}): switched at every frame-rate line");
                }
                plan
            }
            Err(wrong) => {
                tracing::warn!("LEILA_FLIP: {wrong:?} is not an arm; nothing is switched");
                Vec::new()
            }
        }
    })
}

pub fn armed() -> bool {
    !plan().is_empty()
}

pub fn switches(bits: u64) -> bool {
    plan().iter().any(|a| a.state & bits != 0)
}

fn hold_of(text: Option<&str>, settings: bool) -> Option<usize> {
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => t.parse().ok().filter(|n| (1..=60).contains(n)),
        None => Some(if settings { 4 } else { 1 }),
    }
}

fn hold() -> usize {
    static HOLD: OnceLock<usize> = OnceLock::new();
    *HOLD.get_or_init(|| {
        let text = std::env::var("LEILA_FLIP_HOLD").ok();
        let settings = switches(SETTINGS);
        hold_of(text.as_deref(), settings).unwrap_or_else(|| {
            tracing::warn!("LEILA_FLIP_HOLD: not a number of lines from 1 to 60, not used");
            if settings { 4 } else { 1 }
        })
    })
}

fn turn(n: usize, arms: usize) -> Option<usize> {
    (n % 2 == 1 && arms != 0).then(|| n / 2 % arms)
}

struct Run {
    window: usize,
    side: u8,
    since: Option<std::time::Instant>,
}

static RUN: Mutex<Run> = Mutex::new(Run { window: 0, side: 0, since: None });

type Frame = (u32, u32);

static FRAMES: Mutex<(u64, Vec<Frame>)> = Mutex::new((0, Vec::new()));

pub(crate) fn presented(us: u32) {
    if !armed() || !crate::feed::clock_log() {
        return;
    }
    let waited = crate::feed::waited();
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let wait = waited.saturating_sub(std::mem::replace(&mut frames.0, waited));
    if frames.1.len() < 1 << 16 {
        frames.1.push((us, wait.min(u64::from(u32::MAX)) as u32));
    }
}

fn slowest(mut frames: Vec<Frame>) -> Option<(usize, [f64; 4], usize)> {
    let n = frames.len() / 20;
    if n == 0 {
        return None;
    }
    frames.sort_unstable_by_key(|f| std::cmp::Reverse(f.0));
    let (slow, rest) = frames.split_at(n);
    let mean = |of: &[Frame], what: fn(&Frame) -> u32| {
        of.iter().map(|f| f64::from(what(f))).sum::<f64>() / 1e3 / of.len() as f64
    };
    let [time, wait, usual, usual_wait] =
        [mean(slow, |f| f.0), mean(slow, |f| f.1), mean(rest, |f| f.0), mean(rest, |f| f.1)];
    let by_wait =
        slow.iter().filter(|f| f64::from(f.1) / 1e3 - usual_wait >= (f64::from(f.0) / 1e3 - usual) / 2.0).count();
    Some((n, [time, wait, usual, usual_wait], by_wait))
}

fn longest(frames: &[Frame]) -> [f64; 2] {
    let (us, wait) = frames.iter().copied().max_by_key(|f| f.0).unwrap_or_default();
    [us, wait].map(|us| f64::from(us) / 1e3)
}

fn slow_line(frames: f64) {
    let all = std::mem::take(&mut FRAMES.lock().unwrap_or_else(|e| e.into_inner()).1);
    let stays = STAYS.each_ref().map(|s| s.swap(0, Relaxed));
    let [most, most_wait] = longest(&all);
    let Some((n, [time, wait, usual, usual_wait], by_wait)) = slowest(all) else { return };
    tracing::info!(
        "slow frames (LEILA_FLIP): the {n} slowest took {time:.2} ms and waited {wait:.2} ms for lists, the others \
         {usual:.2} and {usual_wait:.2}; {by_wait} of the {n} are slow by that wait; the \
         longest frame {most:.2} ms, {most_wait:.2} ms of waiting; translators above the job \
         threads {:.2} times a frame, {:.3} ms a frame in all, the longest {:.2} ms, {} cut short",
        stays[0] as f64 / frames.max(1.0),
        stays[1] as f64 / 1e3 / frames.max(1.0),
        stays[2] as f64 / 1e3,
        stays[3],
    );
}

pub(crate) fn line(frames: f64, draws: f64) {
    let plan = plan();
    if plan.is_empty() {
        return;
    }
    let mut run = RUN.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let name = |arm: Option<usize>| arm.map_or("as configured", |i| plan[i].name.as_str());
    let was = turn(run.window / hold(), plan.len());
    let next = turn((run.window + 1) / hold(), plan.len());
    let settings = switches(SETTINGS);
    if let Some(since) = run.since.replace(now) {
        let idle = was
            .and_then(|i| idle(plan[i].state))
            .or_else(|| settings.then(|| settings_idle(SIDE_ASKED.load(Relaxed), SIDE_TOOK.load(Relaxed))).flatten());
        let ms = (now - since).as_secs_f64() * 1e3 / frames.max(1.0);
        tracing::info!(
            "flip (LEILA_FLIP): window {} ran [{}] {ms:.3} ms/frame over {frames:.0} frames{}{}; [{}] from now{}{}",
            run.window,
            name(was),
            if idle.is_some() { ", NO EFFECT: " } else { "" },
            idle.unwrap_or(""),
            name(next),
            crate::ablate::card_said(ms, draws),
            crate::ablate::said(frames),
        );
        slow_line(frames);
        crate::dlssfg::flip_line(frames);
    }
    run.window += 1;
    let state = next.map_or(0, |i| plan[i].state);
    STATE.0.store(state, Relaxed);
    if settings && run.side != side(state) {
        run.side = side(state);
        SIDE_TOOK.store(0, Relaxed);
        SIDE_ASKED.store(run.side, Relaxed);
    }
}

fn idle(arm: u64) -> Option<&'static str> {
    if arm & LANES_FREE != 0
        && let Some(why) = crate::heapfeed::flip_idle()
    {
        return Some(why);
    }
    if arm & JOB_BELOW != 0 && JOBS_MOVED[0].load(Relaxed) == 0 {
        return Some("no job thread changed its priority");
    }
    if arm & JOB_SPILL != 0 && JOBS_MOVED[1].load(Relaxed) == 0 {
        return Some("no job thread changed its cores");
    }
    if arm & JOB_LEVEL != 0 && RAISED.load(Relaxed) == 0 {
        return Some("no translator was raised (LEILA_THIN_SCHED=1 with demand priority is needed)");
    }
    if arm & LISTS_OVER != 0 && !(TRANSLATORS_OVER.load(Relaxed) && TRANSLATORS_LEVEL.load(Relaxed)) {
        return Some("no translator could go above the job threads (LEILA_JOB_CORES=level is needed)");
    }
    if arm & LISTS_READY != 0 && RESTED.load(Relaxed) == 0 {
        return Some("no translator rested level with the job threads (LEILA_JOB_CORES=level and demand priority are needed)");
    }
    if arm & CLEAR_LOW != 0 && CLEARED[0].load(Relaxed) == 0 {
        return Some("no low thread left the better cores");
    }
    if arm & CLEAR_LISTS_MOST != 0 && CLEARED[1].load(Relaxed) == 0 {
        return Some("no translator was moved");
    }
    if arm & COMPARE_IN_PLACE != 0 && !crate::shadow::COMPARED_IN_PLACE.load(Relaxed) {
        return Some("no buffer object was compared in place");
    }
    if let Some(why) = crate::shadow::compare_idle(arm) {
        return Some(why);
    }
    if arm & COPIES_FIRST != 0 && COPIES_SENT[0].load(Relaxed) == 0 {
        return Some("no copy was queued when a submission began");
    }
    if arm & COPIES_AHEAD != 0 && COPIES_SENT[1].load(Relaxed) == 0 {
        return Some("no copy was sent while a submission waited for its lists");
    }
    if arm & FG_COMPUTE != 0 && crate::dlssfg::MADE_BESIDE.load(Relaxed) == 0 {
        return Some("no frame was generated on the compute queue (FSR with LEILA_FG_PRESENT_QUEUE=1 is needed)");
    }
    if arm & PAGES_CHANGED != 0 && !crate::heapfeed::PAGE_LEFT_OUT.load(Relaxed) {
        return Some("no block of a transient page was unchanged");
    }
    if arm & COPY_LAST_BYTES != 0 && !crate::host::COPIES_CUT.load(Relaxed) {
        return Some("no two copies of a send wrote the same bytes");
    }
    if let Some(why) = crate::heapfeed::flip_idle_copies(arm) {
        return Some(why);
    }
    if let Some(why) = crate::waits::flip_idle(arm) {
        return Some(why);
    }
    if let Some(why) = crate::ownmem::flip_idle(arm) {
        return Some(why);
    }
    if arm & RT_LEAN != 0 && !crate::rt::memo_answered() {
        return Some("no ray tracing build was asked for twice");
    }
    if let Some(why) = crate::texevents::flip_idle(arm) {
        return Some(why);
    }
    if arm & ARENA_WARM != 0 && !crate::pager::WARM_HANDED.load(Relaxed) {
        return Some("no page of the streaming arena given back was handed out again");
    }
    crate::ablate::idle(arm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_switches_nothing() {
        assert!(!armed() && !switches(!0));
        line(100.0, 5000.0);
        assert!(!on(!0));
        assert!(!settings_wait() && take_settings().is_none());
        assert_eq!(hold(), 1);
    }

    #[test]
    fn the_settings_arm_has_the_second_values_and_holds_longer() {
        let plan = arms("settings,settings+rt_lean,none").unwrap();
        let sides: Vec<_> = plan.iter().map(|a| side(a.state)).collect();
        assert_eq!((sides, side(0)), (vec![2, 2, 1], 1));
        assert_eq!([hold_of(None, false), hold_of(None, true), hold_of(Some(" "), true)], [Some(1), Some(4), Some(4)]);
        assert_eq!([hold_of(Some("6"), true), hold_of(Some(" 2 "), false)], [Some(6), Some(2)]);
        for wrong in ["0", "61", "-1", "long"] {
            assert_eq!(hold_of(Some(wrong), true), None, "{wrong}");
        }
        let got: Vec<_> = (0..12).map(|n| turn(n / 4, 1)).collect();
        assert_eq!(got, [[None; 4], [Some(0); 4], [None; 4]].concat());
    }

    #[test]
    fn a_stretch_without_its_values_says_so() {
        assert_eq!(settings_idle(0, Took::Given as u8), None);
        for (asked, took) in [(1, 0), (2, 1), (0, 0), (0, Took::NoChange as u8), (0, Took::Refused as u8)] {
            assert!(settings_idle(asked, took).is_some_and(|why| !why.contains(';')), "{asked} {took}");
        }
    }

    #[test]
    fn arms_are_read() {
        let plan = arms("none, lanes_free+compare_in_place+rt_lean ,job_below,").unwrap();
        assert_eq!(plan.len(), 3);
        assert_eq!((plan[0].state, plan[0].name.as_str()), (0, "none"));
        assert_eq!(plan[1].state, LANES_FREE | COMPARE_IN_PLACE | RT_LEAN);
        assert_eq!(plan[2].state, JOB_BELOW);
        let plan = arms("job_room,job_level,job_room+job_level,clear_low+clear_lists_most").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states[..2], [JOB_SPILL | JOB_ROOM, JOB_SPILL | JOB_LEVEL]);
        assert_eq!(states[2..], [JOB_SPILL | JOB_ROOM | JOB_LEVEL, CLEAR_LOW | CLEAR_LISTS_MOST]);
        for wrong in ["lanes", "none:1", "lanes_free+", "job_both"] {
            assert!(arms(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_translators_arms_are_read() {
        let plan = arms("job_over,job_ready,job_ready+job_over,lists_over,lists_ready").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        let level = JOB_SPILL | JOB_LEVEL;
        assert_eq!(states[..3], [level | LISTS_OVER, level | LISTS_READY, level | LISTS_OVER | LISTS_READY]);
        assert_eq!(states[3..], [LISTS_OVER, LISTS_READY]);
    }

    #[test]
    fn the_cards_arms_are_read_and_every_bit_is_one_arms() {
        let plan = arms("copies_first+copies_ahead,fg_compute,job_level+copies_first+copies_ahead+fg_compute").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        let copies = COPIES_FIRST | COPIES_AHEAD;
        assert_eq!(states, [copies, FG_COMPUTE, JOB_SPILL | JOB_LEVEL | copies | FG_COMPUTE]);
        let bits = [
            LANES_FREE, JOB_BELOW, JOB_SPILL, COMPARE_IN_PLACE, RT_LEAN, JOB_ROOM, JOB_LEVEL, CLEAR_LOW,
            CLEAR_LISTS_MOST, LISTS_OVER, LISTS_READY, COPIES_FIRST, COPIES_AHEAD, FG_COMPUTE,
            SETTINGS, PAGES_CHANGED,
            COPY_LAST_BYTES,
            BARRIER_RANGES, BARRIER_COVERED, BARRIER_READS, BARRIER_EARLY,
            DROP_UAV_WAITS, NO_PIXELS, NO_SHADOW_DRAWS, NO_MAIN_DRAWS, NO_SCREEN_DRAWS, NO_RAY_HITS, HALF_RAY_HITS,
            NO_SHADOW_RAYS, RAYS_MISS, NO_PROBES, NO_VOLUMETRICS, NO_SIMS, NO_BUILDS, NO_UPSCALE, NO_FRAMEGEN,
            STATE_TWICE,
            COMPARE_WATCH, COMPARE_ONCE, NO_COMPARE,
            HEAP_STREAM, HEAP_IN_PLACE, HEAP_IN_PLACE_ALL,
            VIDEO_DIRECT, NO_VIDEO, ARENA_WARM,
            LISTS_WORDS, LISTS_STATE, LISTS_UNBOUND,
            COMPARE_LATER, COMPARE_SMALL, TAKEN_WATCH,
            HEAP_PAGES, HEAP_FROZEN,
        ];
        assert_eq!(bits.iter().fold(0, |all, bit| all | bit).count_ones() as usize, bits.len());
        assert!(bits.iter().all(|bit| bit.is_power_of_two()));
    }

    #[test]
    fn the_copies_arms_are_read() {
        let plan = arms("pages_changed,pages_changed+copy_last_bytes").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states, [PAGES_CHANGED, PAGES_CHANGED | COPY_LAST_BYTES]);
    }

    #[test]
    fn the_compares_arms_are_read() {
        let plan = arms("compare_watch,compare_once,compare_watch+compare_once,no_compare").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states, [COMPARE_WATCH, COMPARE_ONCE, COMPARE_WATCH | COMPARE_ONCE, NO_COMPARE]);
        assert_eq!([COMPARE_WATCH, COMPARE_ONCE, NO_COMPARE], [1 << 37, 1 << 38, 1 << 39]);
        let plan = arms("compare_later,compare_later+compare_small,taken_watch").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states, [COMPARE_LATER, COMPARE_LATER | COMPARE_SMALL, TAKEN_WATCH]);
        assert_eq!([COMPARE_LATER, COMPARE_SMALL, TAKEN_WATCH], [1 << 51, 1 << 52, 1 << 53]);
    }

    #[test]
    fn the_fed_heaps_arms_are_read() {
        let plan = arms("heap_stream,heap_in_place,heap_in_place_all,heap_stream+heap_in_place,heap_pages,heap_frozen").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states[..4], [HEAP_STREAM, HEAP_IN_PLACE, HEAP_IN_PLACE_ALL, HEAP_STREAM | HEAP_IN_PLACE]);
        assert_eq!(states[4..], [1 << 54, 1 << 55]);
        assert!(states.iter().all(|&s| crate::heapfeed::flip_idle_copies(s).is_some()));
        assert_eq!(crate::heapfeed::flip_idle_copies(!states.iter().fold(0, |all, s| all | s)), None);
    }

    #[test]
    fn the_streams_arms_are_read_and_say_why_they_did_nothing() {
        let plan = arms("video_direct,no_video,arena_warm,video_direct+arena_warm").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states, [VIDEO_DIRECT, NO_VIDEO, ARENA_WARM, VIDEO_DIRECT | ARENA_WARM]);
        for state in [VIDEO_DIRECT, NO_VIDEO] {
            assert!(idle(state).is_some_and(|why| !why.contains(';')), "{state:#x}");
        }
    }

    #[test]
    fn the_lists_arms_are_read() {
        let plan = arms("lists_words,lists_state,lists_words+lists_state,lists_unbound").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states, [LISTS_WORDS, LISTS_STATE, LISTS_WORDS | LISTS_STATE, LISTS_UNBOUND]);
    }

    #[test]
    fn the_barriers_arms_are_read() {
        let plan = arms("barrier_ranges,barrier_covered,barrier_reads,barrier_early,barrier_ranges+barrier_early").unwrap();
        let states: Vec<_> = plan.iter().map(|a| a.state).collect();
        assert_eq!(states[..4], [BARRIER_RANGES, BARRIER_COVERED, BARRIER_READS, BARRIER_EARLY]);
        assert_eq!(states[4], BARRIER_RANGES | BARRIER_EARLY);
    }

    #[test]
    fn the_arms_that_leave_work_out_are_read() {
        let state = |name: &str| arms(name).unwrap()[0].state;
        assert_eq!(state("no_draws"), NO_SHADOW_DRAWS | NO_MAIN_DRAWS | NO_SCREEN_DRAWS);
        assert_eq!(state("no_ray_traces"), NO_SHADOW_RAYS | RAYS_MISS);
        assert_eq!(state("no_upscale+no_framegen"), NO_UPSCALE | NO_FRAMEGEN);
        let one = "drop_uav_waits,no_pixels,no_shadow_draws,no_main_draws,no_screen_draws,no_ray_hits,half_ray_hits,\
                   no_shadow_rays,rays_miss,no_probes,no_volumetrics,no_sims,no_builds,no_upscale,no_framegen,state_twice";
        let one = arms(one).unwrap();
        assert_eq!(one.len(), 16);
        assert!(one.iter().all(|a| a.state.is_power_of_two() && a.state > FG_COMPUTE));
    }

    #[test]
    fn without_an_arm_no_translator_is_above_and_all_rest_as_before() {
        let _alone = STANDING.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!take_over());
        assert_eq!((OVER.load(Relaxed), resting_translator()), (0, 0));
        presented(50_000);
        assert!(FRAMES.lock().unwrap().1.is_empty());
    }

    #[test]
    fn slow_frames_are_set_against_the_others() {
        assert_eq!(slowest(vec![(50_000, 10_000); 19]), None);
        let mut frames = vec![(50_000, 10_000); 38];
        frames.extend([(70_000, 25_000), (80_000, 12_000)]);
        assert_eq!(longest(&frames), [80.0, 12.0]);
        assert_eq!(longest(&[]), [0.0, 0.0]);
        assert_eq!(slowest(frames), Some((2, [75.0, 18.5, 50.0, 10.0], 1)));
    }

    #[test]
    fn a_wanted_translator_is_one_above_normal() {
        let _alone = STANDING.lock().unwrap_or_else(|e| e.into_inner());
        let before = RAISED.load(Relaxed);
        assert_eq!((wanted_translator(), RAISED.load(Relaxed)), (1, before));
    }

    #[test]
    fn every_other_window_is_as_configured_and_the_arms_take_turns() {
        let got: Vec<_> = (0..9).map(|n| turn(n, 3)).collect();
        assert_eq!(got, [None, Some(0), None, Some(1), None, Some(2), None, Some(0), None]);
        assert_eq!(turn(1, 0), None);
    }
}
