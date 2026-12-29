use std::sync::{Mutex, OnceLock};

struct Part {
    word: &'static str,
    switch: &'static str,
    arms: &'static str,
}

const PARTS: [Part; 6] = [
    Part { word: "native", switch: "LEILA_NATIVE_DRAWS", arms: "native_draws" },
    Part { word: "uploads", switch: "LEILA_CARD_UPLOADS", arms: "card_uploads" },
    Part { word: "ahead", switch: "LEILA_LISTS_AHEAD", arms: "lists_ahead" },
    Part { word: "cleanup", switch: "LEILA_LATE_UNMAP", arms: "late_unmap" },
    Part { word: "storage", switch: "LEILA_STORAGE_HELD", arms: "storage_held" },
    Part { word: "draws", switch: "", arms: "no_main_draws,no_main_draws+lists_unbound" },
];

const PAIRS: usize = 24;
const APART: f64 = 0.06;
const LEAST_DRAWS: f64 = 1500.0;
const NOTHING_MOST: usize = 6;
const SHOWN_LINES: u32 = 4;

fn part_of(word: &str) -> Option<&'static Part> {
    PARTS.iter().find(|p| p.word.eq_ignore_ascii_case(word.trim()))
}

fn asked() -> Option<&'static Part> {
    static ASKED: OnceLock<Option<&'static Part>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let text = std::env::var("LEILA_COMPARE").ok().filter(|t| !matches!(t.trim(), "" | "0" | "off"))?;
        let flip = std::env::var("LEILA_FLIP").is_ok_and(|t| !t.trim().is_empty());
        let part = part_of(&text).filter(|_| !flip);
        match part {
            Some(p) => tracing::info!("compare (LEILA_COMPARE={}): {} is switched at every other frame-rate line", p.word, p.arms),
            None if flip => tracing::warn!("LEILA_COMPARE: not used, LEILA_FLIP is set"),
            None => tracing::warn!("LEILA_COMPARE: {text:?} is not a part; nothing is compared"),
        }
        part
    })
}

pub(crate) fn arms() -> Option<&'static str> {
    asked().map(|p| p.arms)
}

fn mean_of(values: &[f64]) -> (f64, f64) {
    let n = values.len() as f64;
    if values.is_empty() {
        return (0.0, 0.0);
    }
    let mean = values.iter().sum::<f64>() / n;
    let spread = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
    (mean, 2.0 * (spread / n).sqrt())
}

struct Tally {
    before: Option<f64>,
    turn: Option<(usize, f64)>,
    usual: Vec<f64>,
    apart: [Vec<f64>; 2],
    idle: Vec<f64>,
    nothing: usize,
    skipped: usize,
}

impl Tally {
    const fn new() -> Tally {
        Tally { before: None, turn: None, usual: Vec::new(), apart: [const { Vec::new() }; 2], idle: Vec::new(), nothing: 0, skipped: 0 }
    }

    fn line(&mut self, arm: Option<usize>, ms: f64, draws: f64, idle: Option<f64>, nothing: bool) {
        match arm {
            None if draws < LEAST_DRAWS => (self.before, self.turn) = (None, None),
            None => {
                if let (Some(before), Some((arm, turn))) = (self.before, self.turn.take()) {
                    let usual = (before + ms) / 2.0;
                    if (before - ms).abs() <= APART * usual {
                        self.usual.push(usual);
                        self.apart[arm.min(1)].push(turn - usual);
                        self.idle.extend(idle);
                    } else {
                        self.skipped += 1;
                    }
                }
                self.before = Some(ms);
            }
            Some(_) if self.before.is_none() => {}
            Some(_) if nothing => {
                self.nothing += 1;
                self.turn = None;
            }
            Some(arm) => self.turn = Some((arm, ms)),
        }
    }

    fn counted(&self) -> usize {
        self.usual.len()
    }

    fn done(&self) -> bool {
        self.counted() >= PAIRS || self.fruitless()
    }

    fn fruitless(&self) -> bool {
        self.counted() == 0 && self.nothing >= NOTHING_MOST
    }

    fn result(&self, part: &Part, configured: bool) -> Result {
        let usual = mean_of(&self.usual).0;
        let (first, first_spread) = mean_of(&self.apart[0]);
        if part.word == "draws" {
            let (second, second_spread) = mean_of(&self.apart[1]);
            let spread = first_spread.hypot(second_spread);
            return Result { without: usual + first, with: usual + second, less: second - first, spread };
        }
        let turned = usual + first;
        let (without, with) = if configured { (turned, usual) } else { (usual, turned) };
        Result { without, with, less: with - without, spread: first_spread }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Result {
    without: f64,
    with: f64,
    less: f64,
    spread: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Running(usize, usize, bool),
    Nothing,
    Done { without: f64, with: f64, spread: f64, line: String },
}

struct State {
    tally: Tally,
    status: Status,
    left: u32,
}

static STATE: Mutex<State> =
    Mutex::new(State { tally: Tally::new(), status: Status::Running(0, PAIRS, false), left: SHOWN_LINES });

pub static ON_DONE: OnceLock<fn(&str)> = OnceLock::new();

pub fn status() -> Option<Status> {
    asked()?;
    Some(STATE.lock().unwrap_or_else(|e| e.into_inner()).status.clone())
}

pub fn part() -> Option<&'static str> {
    asked().map(|p| p.word)
}

pub(crate) fn over() -> bool {
    asked().is_some() && !matches!(STATE.lock().unwrap_or_else(|e| e.into_inner()).status, Status::Running(..))
}

fn said(part: &Part, r: Result, pairs: usize, idle: Option<f64>, pc: &str) -> String {
    let what = if part.word == "draws" { ["draws bound", "draws unbound"] } else { ["off", "on"] };
    let idle = idle.map_or(String::new(), |ms| format!(" | card idle {ms:.2} ms"));
    format!(
        "Leila compare | {} | {} {:.2} ms | {} {:.2} ms | difference {:+.2} ms +-{:.2} | {pairs} turns{idle} | {pc}",
        part.word, what[0], r.without, what[1], r.with, r.less, r.spread,
    )
}

fn pc() -> String {
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get());
    let bar = crate::heapfeed::card_way().rsplit('.').next().unwrap_or("");
    format!("{} | {threads} threads | card memory: {bar}", crate::host::card_said().unwrap_or_else(|| "card unknown".to_owned()))
}

fn panel(lines: &[String]) {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    let rows = lines
        .iter()
        .enumerate()
        .map(|(at, line)| Row {
            band: if at == 0 { Band::Title } else { Band::Plain },
            spans: vec![Span { column: 0, text: line.clone(), tone: if at == 0 { Tone::Heading } else { Tone::Text } }],
        })
        .collect();
    crate::overlay::show_painted_at_top(crate::overlay::card::panel(Panel { columns: 0, rows }.fit(0)));
}

pub fn words(status: &Status) -> Vec<String> {
    use leila_core::i18n::{format as with, text};
    match status {
        Status::Running(n, of, moved) => {
            let mut lines = vec![with("look.compare.running", &[n, of]), text("look.compare.still").to_owned()];
            if *moved {
                lines.push(text("look.compare.moved").to_owned());
            }
            if part() == Some("draws") {
                lines.push(text("look.compare.vanish").to_owned());
            }
            lines
        }
        Status::Nothing => vec![text("look.compare.nothing").to_owned()],
        Status::Done { without, with: on, spread, .. } => {
            let two = |ms: &f64| format!("{ms:.2}");
            vec![with("look.compare.done", &[&two(without), &two(on), &two(spread)])]
        }
    }
}

pub(crate) fn line(arm: Option<usize>, ms: f64, draws: f64, idle: Option<f64>, nothing: bool) {
    let Some(part) = asked() else { return };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(state.status, Status::Running(..)) {
        if state.left > 0 {
            state.left -= 1;
            if state.left == 0 {
                crate::overlay::hide_top();
            }
        }
        return;
    }
    state.tally.line(arm, ms, draws, idle, nothing);
    if !state.tally.done() {
        let begun = state.tally.before.is_some();
        let running = Status::Running(state.tally.counted(), PAIRS, state.tally.skipped > 2);
        let was = std::mem::replace(&mut state.status, running);
        let now = state.status.clone();
        drop(state);
        if begun && (was != now || now == Status::Running(0, PAIRS, false)) {
            panel(&words(&now));
        }
        return;
    }
    state.status = if state.tally.fruitless() {
        tracing::info!("compare (LEILA_COMPARE={}): the part does nothing on this PC", part.word);
        Status::Nothing
    } else {
        let configured = match part.word {
            "uploads" => crate::carduploads::configured(),
            _ => !part.switch.is_empty() && leila_core::switch::on(part.switch),
        };
        let r = state.tally.result(part, configured);
        let idle = (!state.tally.idle.is_empty()).then(|| mean_of(&state.tally.idle).0);
        let line = said(part, r, state.tally.counted(), idle, &pc());
        tracing::info!("{line}");
        if let Some(keep) = ON_DONE.get() {
            keep(&line);
        }
        Status::Done { without: r.without, with: r.with, spread: r.spread, line }
    };
    let mut lines = words(&state.status);
    drop(state);
    lines.push(leila_core::i18n::text("look.compare.open").to_owned());
    panel(&lines);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(word: &str) -> &'static Part {
        part_of(word).unwrap()
    }

    fn feed(t: &mut Tally, base: f64, arms: &[f64]) {
        t.line(None, base, 7000.0, Some(1.0), false);
        while !t.done() {
            for (i, by) in arms.iter().enumerate() {
                t.line(Some(i), base + by, 7000.0, None, false);
                t.line(None, base, 7000.0, Some(1.0), false);
            }
        }
    }

    #[test]
    fn a_part_gains_what_its_turns_are_faster_by() {
        let mut t = Tally::new();
        feed(&mut t, 40.0, &[-2.0]);
        assert_eq!(t.counted(), PAIRS);
        let r = t.result(part("uploads"), false);
        assert_eq!((r.without, r.with, r.less, r.spread), (40.0, 38.0, -2.0, 0.0));
        let r = t.result(part("uploads"), true);
        assert_eq!((r.without, r.with, r.less), (38.0, 40.0, 2.0));
    }

    #[test]
    fn the_draws_are_compared_with_each_other() {
        let mut t = Tally::new();
        feed(&mut t, 40.0, &[-20.0, -26.0]);
        let r = t.result(part("draws"), false);
        assert_eq!((r.without, r.with, r.less), (20.0, 14.0, -6.0));
        assert!(said(part("draws"), r, 24, None, "x").contains("draws unbound 14.00 ms | difference -6.00 ms"));
    }

    #[test]
    fn menus_and_moves_do_not_count() {
        let mut t = Tally::new();
        for _ in 0..20 {
            t.line(None, 5.0, 200.0, None, false);
            t.line(Some(0), 5.0, 200.0, None, false);
        }
        assert_eq!((t.counted(), t.skipped, t.nothing), (0, 0, 0));
        t.line(None, 40.0, 7000.0, None, false);
        t.line(Some(0), 39.0, 7000.0, None, false);
        t.line(None, 50.0, 7000.0, None, false);
        assert_eq!((t.counted(), t.skipped), (0, 1));
        t.line(Some(0), 49.0, 7000.0, None, false);
        t.line(None, 50.0, 7000.0, None, false);
        assert_eq!(t.counted(), 1);
    }

    #[test]
    fn a_part_that_does_nothing_ends_early() {
        let mut t = Tally::new();
        for _ in 0..NOTHING_MOST {
            t.line(None, 40.0, 7000.0, None, false);
            t.line(Some(0), 40.0, 7000.0, None, true);
        }
        assert!(t.done() && t.fruitless());
    }

    #[test]
    fn every_part_has_arms_and_its_line_no_line_break() {
        for p in &PARTS {
            assert!(crate::flip::readable(p.arms), "{}", p.word);
            let r = Result { without: 40.0, with: 39.5, less: -0.5, spread: 0.2 };
            assert!(!said(p, r, 24, Some(1.5), "card").contains('\n'));
        }
        assert!(part_of("lists").is_none() && part_of(" Uploads ").is_some());
    }

    #[test]
    fn the_spread_is_twice_the_standard_error() {
        let (mean, spread) = mean_of(&[1.0, 3.0]);
        assert_eq!(mean, 2.0);
        assert!((spread - 2.0).abs() < 1e-9);
        assert_eq!((mean_of(&[]), mean_of(&[4.0])), ((0.0, 0.0), (4.0, 0.0)));
    }
}
