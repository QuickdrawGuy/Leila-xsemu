use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

const TIMES: f64 = 2.5;
const LEAST_MS: f64 = 100.0;
const PLAY_DRAWS: f64 = 1000.0;
const BUSY: f64 = 90.0;
const ROW: u32 = 4;
const FINE_ROW: u32 = 3;
const FINE_TIMES: f64 = 1.5;
const BEFORE: usize = 30;
const BEFORE_LEAST: usize = 10;
const BEFORE_MS: u64 = 120_000;
const OTHER_ROW: u32 = 60;
const LONGEST_MS: u64 = 5_000;
const NAMED_MS: u64 = 2_000;
const NAMED_MOST_MS: u64 = 6_000;
const WAY_MOST_MS: u64 = 30_000;
const REST_MS: u64 = 300_000;
const MOVED_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Off,
    Log,
    On,
}

fn asked_of(value: Option<&str>) -> Asked {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Asked::Off,
        Some("log") => Asked::Log,
        _ => Asked::On,
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| asked_of(std::env::var("LEILA_CARD_SLOW").ok().as_deref()))
}

#[derive(Clone, Copy, Debug)]
struct Second {
    at: u64,
    ms: f64,
    draws: f64,
    busy: Option<f64>,
    making: bool,
}

fn slow(s: &Second, ms: f64, draws: f64) -> bool {
    long(s, ms) && s.draws > PLAY_DRAWS && same_scene(s, draws) && s.busy.is_some_and(|b| b >= BUSY) && !s.making
}

fn long(s: &Second, ms: f64) -> bool {
    s.ms >= LEAST_MS && s.ms >= TIMES * ms
}

fn same_scene(s: &Second, draws: f64) -> bool {
    s.draws >= 0.5 * draws && s.draws <= 2.0 * draws
}

fn median(of: impl Iterator<Item = f64>) -> f64 {
    let mut all: Vec<f64> = of.collect();
    all.sort_unstable_by(f64::total_cmp);
    all.get(all.len() / 2).copied().unwrap_or(0.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Back,
    Free,
}

const STEPS: [Step; 2] = [Step::Back, Step::Free];

impl Step {
    fn look_ms(self) -> u64 {
        match self {
            Step::Back => 5_000,
            Step::Free => 45_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum May {
    Yes,
    No,
    Later,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Began { ms: f64, draws: f64, now: Second },
    Act(Step),
    Over(u64, bool),
    Nothing,
}

impl PartialEq for Second {
    fn eq(&self, other: &Second) -> bool {
        self.at == other.at
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Watches,
    Acts(u64),
    Rests(u64),
}

struct Watch {
    usual: VecDeque<(u64, f64, f64)>,
    before: u64,
    row: u32,
    fine: u32,
    other: u32,
    phase: Phase,
    was: (f64, f64),
    began: u64,
    round: u64,
    acted: [Option<u64>; STEPS.len()],
}

impl Watch {
    const fn new() -> Watch {
        Watch {
            usual: VecDeque::new(),
            before: 0,
            row: 0,
            fine: 0,
            other: 0,
            phase: Phase::Watches,
            was: (0.0, 0.0),
            began: 0,
            round: 0,
            acted: [None; STEPS.len()],
        }
    }

    fn second(&mut self, s: Second, way: bool, may: impl Fn(Step) -> May) -> Option<Event> {
        let since = s.at.saturating_sub(std::mem::replace(&mut self.before, s.at));
        if self.phase == Phase::Watches { self.watches(s, since) } else { self.goes_on(s, way, may) }
    }

    fn watches(&mut self, s: Second, since: u64) -> Option<Event> {
        while self.usual.len() > BEFORE || self.usual.front().is_some_and(|u| u.0 + BEFORE_MS < s.at) {
            self.usual.pop_front();
        }
        let (ms, draws) = (median(self.usual.iter().map(|u| u.1)), median(self.usual.iter().map(|u| u.2)));
        if s.draws <= PLAY_DRAWS {
            self.row = 0;
            return None;
        }
        if self.usual.len() < BEFORE_LEAST || !long(&s, ms) {
            self.row = 0;
            self.usual.push_back((s.at, s.ms, s.draws));
            return None;
        }
        if same_scene(&s, draws) {
            for u in &mut self.usual {
                u.0 += since.min(LONGEST_MS);
            }
        }
        self.row = if slow(&s, ms, draws) { self.row + 1 } else { 0 };
        if self.row < ROW {
            return None;
        }
        (self.was, self.began, self.fine, self.other) = ((ms, draws), s.at, 0, 0);
        Some(self.begins(s))
    }

    fn begins(&mut self, now: Second) -> Event {
        self.round = now.at;
        self.phase = Phase::Acts(now.at + NAMED_MS);
        Event::Began { ms: self.was.0, draws: self.was.1, now }
    }

    fn goes_on(&mut self, s: Second, way: bool, may: impl Fn(Step) -> May) -> Option<Event> {
        let (ms, draws) = self.was;
        if s.draws <= PLAY_DRAWS {
            (self.row, self.fine) = (0, 0);
            return None;
        }
        let count = |row: u32, yes: bool| if yes { row + 1 } else { 0 };
        self.fine = count(self.fine, s.draws >= 0.5 * draws && (s.ms < FINE_TIMES * ms || s.ms < LEAST_MS / 2.0));
        self.row = count(self.row, slow(&s, ms, draws));
        self.other = count(self.other, !same_scene(&s, draws));
        if self.fine >= FINE_ROW || self.other >= OTHER_ROW {
            let fine = self.fine >= FINE_ROW;
            if !fine {
                self.usual.clear();
            }
            (self.row, self.phase) = (0, Phase::Watches);
            return Some(Event::Over(s.at - self.began, fine));
        }
        if let Phase::Acts(from) = &mut self.phase
            && way
            && self.acted[0].is_some_and(|at| s.at < at + WAY_MOST_MS)
        {
            *from = (*from).max(s.at + Step::Back.look_ms());
        }
        if self.row < ROW {
            return None;
        }
        match self.phase {
            Phase::Acts(from) if s.at >= from => {
                for (step, acted) in STEPS.into_iter().zip(&mut self.acted) {
                    if acted.is_some_and(|at| s.at < at + REST_MS) {
                        continue;
                    }
                    match may(step) {
                        May::Yes => {
                            *acted = Some(s.at);
                            self.phase = Phase::Acts(s.at + step.look_ms());
                            return Some(Event::Act(step));
                        }
                        May::Later if s.at < self.round + NAMED_MOST_MS => return None,
                        May::Later | May::No => {}
                    }
                }
                self.phase = Phase::Rests(s.at + REST_MS);
                Some(Event::Nothing)
            }
            Phase::Rests(until) if s.at >= until => Some(self.begins(s)),
            _ => None,
        }
    }

    fn taken(&self, now: u64) -> Vec<(Step, u64)> {
        let at = |at: &Option<u64>| at.filter(|&at| at >= self.began).map(|at| now.saturating_sub(at) / 1000);
        STEPS.into_iter().zip(&self.acted).filter_map(|(step, acted)| Some((step, at(acted)?))).collect()
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());
static FRAMES: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub(crate) fn frame(us: u32) {
    if asked() != Asked::Off {
        FRAMES.lock().unwrap_or_else(|e| e.into_inner()).push(us);
    }
}

static HEAP: AtomicU8 = AtomicU8::new(NOT_TOLD);
const ASKED: u8 = 0;
const CARDS: u8 = 1;
const PCS: u8 = 2;
const NOT_TOLD: u8 = 3;

static FREES: AtomicU64 = AtomicU64::new(0);

fn may(step: Step) -> May {
    match step {
        Step::Back => {
            if !crate::cardhome::may_go_back() {
                return May::No;
            }
            let (state, moved) = crate::cardhome::state();
            match goes_back(moved, state == crate::cardhome::State::OwnLost, HEAP.load(Relaxed)) {
                May::Yes if !crate::cardhome::back() => May::No,
                may => may,
            }
        }
        Step::Free => {
            let bytes = crate::cardpack::hurry();
            FREES.store(bytes, Relaxed);
            if bytes != 0 { May::Yes } else { May::No }
        }
    }
}

fn goes_back(moved: Option<u64>, lost: bool, heap: u8) -> May {
    match moved {
        None => May::No,
        Some(ago) if ago <= MOVED_MS || lost || heap == PCS => May::Yes,
        Some(_) if heap == ASKED => May::Later,
        Some(_) => May::No,
    }
}

pub(crate) fn second(draws: f64, busy: Option<f64>) {
    let asked = asked();
    if asked == Asked::Off {
        return;
    }
    let ms = median(std::mem::take(&mut *FRAMES.lock().unwrap_or_else(|e| e.into_inner())).into_iter().map(|us| f64::from(us) / 1e3));
    let s = Second { at: crate::host::now_ms(), ms, draws, busy, making: crate::pipeline::making() != 0 };
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let event = watch.second(s, crate::cardhome::goes_back(), |step| if asked == Asked::On { may(step) } else { May::No });
    let taken = watch.taken(s.at);
    drop(watch);
    match event {
        Some(Event::Began { ms, draws, now }) => names(format!(
            "card slow (LEILA_CARD_SLOW): for {ROW} s a frame takes {:.0} ms at {:.0} draws and not {ms:.0} at {draws:.0} as just before, the \
             card {:.0}% busy",
            now.ms,
            now.draws,
            now.busy.unwrap_or(0.0)
        )),
        Some(Event::Act(Step::Back)) => {
            tracing::warn!("card slow (LEILA_CARD_SLOW): the graphics heap goes back to a heap of the window's kind");
        }
        Some(Event::Act(Step::Free)) => {
            tracing::warn!(
                "card slow (LEILA_CARD_SLOW): the free space in the texture heaps goes back to the system faster for a minute, {} MB at most",
                FREES.load(Relaxed) >> 20
            );
        }
        Some(Event::Over(took, fine)) => {
            let steps: Vec<String> = taken.iter().map(|(step, ago)| format!("{step:?} {ago} s before")).collect();
            let after = if steps.is_empty() { "without a step of ours".to_owned() } else { format!("steps taken: {}", steps.join(", ")) };
            tracing::warn!(
                "card slow (LEILA_CARD_SLOW): {} after {:.0} s, {after}",
                if fine { format!("frames take {ms:.0} ms again") } else { "the scene is another".to_owned() },
                took as f64 / 1e3
            );
        }
        Some(Event::Nothing) => tracing::warn!(
            "card slow (LEILA_CARD_SLOW): {}, a frame still takes {ms:.0} ms; nothing more is tried for {} minutes",
            if !taken.is_empty() { "no step helped" } else if asked == Asked::On { "there was no step to take" } else { "only named" },
            REST_MS / 60_000
        ),
        None => {}
    }
}

fn read_at(host: &crate::host::Host, heap: Option<(windows::Win32::Graphics::Direct3D12::ID3D12Heap, u64)>) -> (String, Option<bool>) {
    let Some((heap, bytes)) = heap else { return ("not there".to_owned(), None) };
    let Ok(mut probe) = crate::cardwindow::Probe::new(&host.device, &heap, bytes) else { return ("not timed".to_owned(), None) };
    let Some(speeds) = probe.ask().and_then(|_| probe.ask()) else {
        std::mem::forget((probe, heap));
        return ("no answer".to_owned(), None);
    };
    let told = crate::cardwindow::told(speeds);
    let place = match told {
        Some(true) => "the card's",
        Some(false) => "THE PC'S MEMORY",
        None => "not known where",
    };
    (format!("{} ({place})", speeds.said()), told)
}

fn names(what: String) {
    HEAP.store(ASKED, Relaxed);
    let (state, moved) = crate::cardhome::state();
    let said = std::thread::Builder::new().name("leila-card-slow".into()).spawn(move || {
        let Some(host) = crate::host::host_if_initialized() else {
            HEAP.store(NOT_TOLD, Relaxed);
            return;
        };
        let (heap, told) = read_at(host, crate::cardwindow::watched());
        HEAP.store(told.map_or(NOT_TOLD, |card| if card { CARDS } else { PCS }), Relaxed);
        let (tables, _) = read_at(host, crate::cardrest::heap());
        let (pool, _) = read_at(host, crate::poolheap::heap());
        let moved = moved.map_or_else(|| "never moved".to_owned(), |ago| format!("moved {:.0} s ago", ago as f64 / 1e3));
        let card = crate::cardmem::figures().map_or_else(String::new, |f| {
            format!("; {} MB in use, target {}, budget {}", f.used >> 20, f.target() >> 20, f.budget >> 20)
        });
        let system = crate::cardroom::where_it_lies(host).map_or_else(String::new, |[card, pc]| {
            format!("; by the system's count {} MB of the game are on the card and {} MB wait in the PC's memory", card >> 20, pc >> 20)
        });
        tracing::warn!(
            "{what}; the card reads the graphics heap ({state:?}, {moved}) at {heap}; the strides beside it at {tables}; the alias \
             pool at {pool}; the view heap: not timed{card}{system}"
        );
    });
    if let Err(e) = said {
        tracing::warn!(error = %e, "card slow (LEILA_CARD_SLOW): no thread to look with");
        HEAP.store(NOT_TOLD, Relaxed);
    }
}

#[cfg(test)]
#[path = "cardslow_tests.rs"]
mod tests;
