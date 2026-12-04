use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crate::memguard::{Figures, Floors, Verdict};

const MB: u64 = 1 << 20;

pub(crate) const FIRST_GUESS: u64 = 1 << 30;
const LEAST: u64 = 256 * MB;
const MOST: u64 = 6 << 30;
const TRUSTED_AFTER: u64 = 4;
const SAMPLE_MS: u64 = 250;
const LINE_MS: u64 = 5_000;
const WAIT_WORKER: Duration = Duration::from_secs(10);
const WAIT_OTHER: Duration = Duration::from_millis(1000);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_COMPILE_MEMORY").is_none_or(|v| v != "0");
        tracing::info!(
            on,
            "compile memory: a driver compile starts only while the PC's commit, less what the compiles running are expected to take (first guess {} MB each, then learned), stays over the commit floor; under the soft floor of free memory they go one at a time (LEILA_COMPILE_MEMORY=0 turns it off)",
            FIRST_GUESS >> 20
        );
        on
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Estimator {
    samples: u64,
    mean: f64,
    peak: f64,
}

impl Estimator {
    pub(crate) fn record(&mut self, bytes: u64) {
        let b = bytes as f64;
        self.samples += 1;
        self.mean = if self.samples == 1 { b } else { self.mean * 0.8 + b * 0.2 };
        self.peak = (self.peak * 0.95).max(b);
    }

    pub(crate) fn expected(&self) -> u64 {
        if self.samples < TRUSTED_AFTER {
            return FIRST_GUESS.max(self.peak as u64).min(MOST);
        }
        ((self.mean * 1.5).max(self.peak * 0.5) as u64).clamp(LEAST, MOST)
    }
}

pub(crate) fn admit(figures: Option<Figures>, floors: Floors, running: usize, expected: u64, just_failed: bool) -> Verdict {
    let verdict = crate::memguard::decide((running as u64).saturating_mul(expected), figures, floors);
    if verdict == Verdict::Allow && just_failed && running > 0 { Verdict::Throttle } else { verdict }
}

struct Running {
    id: u64,
    name: String,
    private_at_start: u64,
    peak_private: u64,
    overlap: u64,
}

#[derive(Default)]
struct State {
    running: Vec<Running>,
    next_id: u64,
    estimator: Estimator,
    started: u64,
    finished: u64,
    most_at_once: u64,
    waited: u64,
    waited_ms: u64,
    deferred: u64,
    biggest: Vec<(u64, String)>,
    started_since_line: u64,
}

impl State {
    fn try_start(
        &mut self,
        name: &str,
        figures: Option<Figures>,
        floors: Floors,
        private: u64,
        gated: bool,
        just_failed: bool,
    ) -> (Verdict, u64) {
        let mut verdict = if gated {
            admit(figures, floors, self.running.len(), self.estimator.expected(), just_failed)
        } else {
            Verdict::Allow
        };
        if verdict == Verdict::Throttle && self.running.is_empty() {
            verdict = Verdict::Allow;
        }
        let id = self.next_id;
        if verdict == Verdict::Allow {
            self.next_id += 1;
            self.started += 1;
            self.started_since_line += 1;
            self.running.push(Running { id, name: name.to_owned(), private_at_start: private, peak_private: private, overlap: 1 });
            let n = self.running.len() as u64;
            self.most_at_once = self.most_at_once.max(n);
            for r in &mut self.running {
                r.overlap = r.overlap.max(n);
            }
        }
        (verdict, id)
    }

    fn finish(&mut self, id: u64, private_now: u64) -> Option<u64> {
        let at = self.running.iter().position(|r| r.id == id)?;
        let r = self.running.swap_remove(at);
        self.finished += 1;
        let peak = r.peak_private.max(private_now);
        let baseline = r.private_at_start.max(private_now);
        let took = peak.saturating_sub(baseline) / r.overlap.max(1);
        self.estimator.record(took);
        self.biggest.push((took, r.name));
        self.biggest.sort_by_key(|b| std::cmp::Reverse(b.0));
        self.biggest.truncate(3);
        Some(took)
    }

    fn sample(&mut self, private: u64) {
        for r in &mut self.running {
            r.peak_private = r.peak_private.max(private);
        }
    }
}

struct Gate {
    state: Mutex<State>,
    changed: Condvar,
}

fn gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    static SAMPLER: Once = Once::new();
    let g = GATE.get_or_init(|| Gate { state: Mutex::new(State::default()), changed: Condvar::new() });
    SAMPLER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("leila-compile-memory".into()).spawn(sampler) {
            tracing::warn!(error = %e, "no compile memory sampler");
        }
    });
    g
}

pub(crate) struct Permit {
    id: u64,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let g = gate();
        let private = process_memory().private;
        g.state.lock().unwrap_or_else(|e| e.into_inner()).finish(self.id, private);
        g.changed.notify_all();
    }
}

pub(crate) fn begin(name: &str) -> Option<Permit> {
    let g = gate();
    let floors = crate::memguard::floors();
    let gated = on();
    let worker = std::thread::current().name().is_some_and(|n| n.starts_with("leila-pipelines-"));
    let patience = if worker { WAIT_WORKER } else { WAIT_OTHER };
    let began = Instant::now();
    let mut waited = false;
    let mut state = g.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let figures = crate::memguard::figures_now();
        let private = process_memory().private;
        let (verdict, id) = state.try_start(name, figures, floors, private, gated, crate::residency::upload_refused());
        if verdict == Verdict::Allow {
            if waited {
                state.waited += 1;
                state.waited_ms += began.elapsed().as_millis() as u64;
            }
            return Some(Permit { id });
        }
        let impatient = !worker && began.elapsed() >= patience;
        if (verdict.refuses() && (state.running.is_empty() || began.elapsed() >= patience)) || impatient {
            if waited {
                state.waited += 1;
                state.waited_ms += began.elapsed().as_millis() as u64;
            }
            state.deferred += 1;
            drop(state);
            crate::memguard::refuse_compile(name, verdict, figures);
            return None;
        }
        waited = true;
        state = g.changed.wait_timeout(state, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Process {
    pub(crate) private: u64,
    pub(crate) working: u64,
}

pub(crate) fn process_memory() -> Process {
    use crate::memcalls::ps::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    if ok { Process { private: c.PrivateUsage as u64, working: c.WorkingSetSize as u64 } } else { Process::default() }
}

fn sampler() {
    let mut last_line = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(SAMPLE_MS));
        let g = gate();
        let active = !g.state.lock().unwrap_or_else(|e| e.into_inner()).running.is_empty();
        if active {
            let private = process_memory().private;
            g.state.lock().unwrap_or_else(|e| e.into_inner()).sample(private);
        }
        if last_line.elapsed() >= Duration::from_millis(LINE_MS) {
            last_line = Instant::now();
            line(g);
        }
    }
}

static LINES: AtomicU64 = AtomicU64::new(0);

fn line(g: &Gate) {
    let text = {
        let mut s = g.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.running.is_empty() && s.started_since_line == 0 {
            return;
        }
        s.started_since_line = 0;
        let biggest: Vec<String> = s.biggest.iter().map(|(b, n)| format!("{n} {} MB", b >> 20)).collect();
        format!(
            "{} running (most at once {}), {} started, {} finished, {} waited to start ({} ms in all), {} put off after waiting; \
             one is expected to take {} MB (first guess {} MB; learned from {}: the mean {} MB, the biggest lately {} MB); \
             biggest measured: {}",
            s.running.len(),
            s.most_at_once,
            s.started,
            s.finished,
            s.waited,
            s.waited_ms,
            s.deferred,
            s.estimator.expected() >> 20,
            FIRST_GUESS >> 20,
            s.estimator.samples,
            (s.estimator.mean as u64) >> 20,
            (s.estimator.peak as u64) >> 20,
            if biggest.is_empty() { "none yet".to_owned() } else { biggest.join(", ") },
        )
    };
    let p = process_memory();
    let sys = crate::memguard::figures_now();
    let mb = |b: u64| b >> 20;
    let n = LINES.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(
        n,
        pressured = crate::residency::pressured(),
        "compile memory: process {} MB private, {} MB in memory; the PC has {} MB free and {} MB left to commit; buffer mirror span {} MB, texture staging {} MB; compiles: {text}",
        mb(p.private),
        mb(p.working),
        sys.map_or(0, |f| mb(f.free_physical)),
        sys.map_or(0, |f| mb(f.free_commit)),
        mb(crate::shadow::live_span_bytes()),
        mb(crate::texture::live_staging_bytes()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn figures(free_physical: u64, free_commit: u64) -> Option<Figures> {
        Some(Figures { physical: 31 * GB, free_physical, free_commit })
    }

    fn floors() -> Floors {
        crate::memguard::floors_of(None, None)
    }

    fn start(s: &mut State, name: &str, f: Option<Figures>, private: u64) -> Verdict {
        s.try_start(name, f, floors(), private, true, false).0
    }

    #[test]
    fn the_first_guess_is_one_gb_until_four_are_measured() {
        let mut e = Estimator::default();
        assert_eq!(e.expected(), GB);
        for _ in 0..3 {
            e.record(100 * MB);
        }
        assert_eq!(e.expected(), GB, "three small ones do not lower a guess");
        e.record(100 * MB);
        assert_eq!(e.expected(), LEAST, "measured, and not under the least");
        let mut big = Estimator::default();
        for _ in 0..4 {
            big.record(2 * GB);
        }
        assert_eq!(big.expected(), 3 * GB, "the mean and a half");
    }

    #[test]
    fn a_big_compile_raises_the_expectation_at_once() {
        let mut e = Estimator::default();
        e.record(3 * GB);
        assert_eq!(e.expected(), 3 * GB);
        for _ in 0..10 {
            e.record(200 * MB);
        }
        let after = e.expected();
        assert!((256 * MB..3 * GB).contains(&after), "it falls as small ones are measured: {after}");
        let mut huge = Estimator::default();
        huge.record(100 * GB);
        assert_eq!(huge.expected(), 6 * GB, "and has a ceiling");
    }

    #[test]
    fn none_running_asks_only_the_floors() {
        assert_eq!(admit(figures(GB, 40 * GB), floors(), 0, GB, false), Verdict::Allow);
        assert_eq!(admit(figures(GB - 1, 40 * GB), floors(), 0, GB, false), Verdict::Throttle);
        assert_eq!(admit(figures(40 * GB, 4 * GB - 1), floors(), 0, GB, false), Verdict::Commit);
    }

    #[test]
    fn the_cost_of_the_running_ones_is_taken_off_the_free_memory() {
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 7, GB, false), Verdict::Allow);
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 8, GB, false), Verdict::Throttle);
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 3, 3 * GB, false), Verdict::Throttle);
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 2, 3 * GB, false), Verdict::Allow);
        assert_eq!(admit(figures(30 * GB, 7 * GB), floors(), 3, GB, false), Verdict::Allow);
        assert_eq!(admit(figures(30 * GB, 7 * GB), floors(), 4, GB, false), Verdict::Commit);
    }

    #[test]
    fn unknown_figures_and_off_floors_admit() {
        assert_eq!(admit(None, floors(), 12, 6 * GB, false), Verdict::Allow);
        let off = crate::memguard::floors_of(Some("0"), Some("0"));
        assert_eq!(admit(figures(0, 0), off, 12, 6 * GB, false), Verdict::Allow);
    }

    #[test]
    fn an_allocation_that_just_failed_lets_no_second_compile_start() {
        let f = figures(20 * GB, 40 * GB);
        assert_eq!(admit(f, floors(), 0, GB, true), Verdict::Allow, "one always runs");
        let second = admit(f, floors(), 1, GB, true);
        assert_eq!(second, Verdict::Throttle);
        assert!(!second.refuses());
        assert_eq!(admit(f, floors(), 1, GB, false), Verdict::Allow);
        let mut s = State::default();
        assert_eq!(s.try_start("a", f, floors(), 0, true, true).0, Verdict::Allow);
        assert_eq!(s.try_start("b", f, floors(), 0, true, true).0, Verdict::Throttle);
        assert_eq!(s.try_start("c", f, floors(), 0, false, true).0, Verdict::Allow);
    }

    #[test]
    fn the_state_starts_compiles_until_the_rule_says_wait_and_one_always_runs() {
        let mut s = State::default();
        let f = figures(8 * GB, 40 * GB);
        let mut started = 0;
        while start(&mut s, "p", f, 0) == Verdict::Allow {
            started += 1;
            assert!(started < 100);
        }
        assert_eq!(started, 8, "the eighth sees seven running, 7 GB over the floor");
        assert_eq!(s.running.len(), 8);
        let mut low = State::default();
        let short = figures(GB / 2, 40 * GB);
        assert_eq!(start(&mut low, "a", short, 0), Verdict::Allow);
        let second = start(&mut low, "b", short, 0);
        assert_eq!(second, Verdict::Throttle);
        assert!(!second.refuses());
        assert!(start(&mut State::default(), "c", figures(40 * GB, GB), 0).refuses());
        let mut dear = State::default();
        dear.estimator.record(6 * GB);
        assert_eq!(start(&mut dear, "q", figures(3 * GB, 40 * GB), 0), Verdict::Allow);
        let mut off = State::default();
        for _ in 0..20 {
            assert_eq!(off.try_start("p", figures(GB, GB), floors(), 0, false, false).0, Verdict::Allow);
        }
    }

    #[test]
    fn a_finished_compile_is_measured_by_its_peak_shared_among_the_overlapping() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);
        start(&mut s, "a", f, 10 * GB);
        start(&mut s, "b", f, 10 * GB);
        s.sample(14 * GB);
        s.sample(12 * GB);
        let id = s.running[0].id;
        assert_eq!(s.finish(id, 10 * GB), Some(2 * GB));
        assert_eq!(s.finish(id, 10 * GB), None, "once");
        assert_eq!(s.finished, 1);
        assert_eq!(s.biggest, vec![(2 * GB, "a".to_owned())]);
        let mut alone = State::default();
        start(&mut alone, "c", f, GB);
        alone.sample(2 * GB);
        let id = alone.running[0].id;
        assert_eq!(alone.finish(id, GB), Some(GB));
    }

    #[test]
    fn concurrent_persistent_allocation_does_not_poison_estimator() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);
        for i in 0..4 {
            start(&mut s, &format!("small{i}"), f, 10 * GB);
            let id = s.running[0].id;
            s.sample(10 * GB + 100 * MB);
            assert_eq!(s.finish(id, 10 * GB), Some(100 * MB));
        }
        assert_eq!(s.estimator.expected(), LEAST);

        start(&mut s, "during-load", f, 10 * GB);
        let id = s.running[0].id;
        s.sample(17 * GB);
        assert_eq!(s.finish(id, 17 * GB), Some(0));
        assert_eq!(s.estimator.expected(), LEAST, "persistent growth must not poison expected");

        start(&mut s, "spike-during-load", f, 10 * GB);
        let id = s.running[0].id;
        s.sample(17 * GB + 512 * MB);
        assert_eq!(s.finish(id, 17 * GB), Some(512 * MB));
        assert_eq!(s.biggest[0], (512 * MB, "spike-during-load".to_owned()));
    }

    #[test]
    fn fast_compile_without_sample_and_unrelated_free_below_start() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);

        start(&mut s, "fast", f, 10 * GB);
        let id = s.running[0].id;
        assert_eq!(s.finish(id, 13 * GB), Some(0));

        start(&mut s, "with-free", f, 10 * GB);
        let id = s.running[0].id;
        s.sample(12 * GB);
        assert_eq!(s.finish(id, 7 * GB), Some(2 * GB));
    }

    #[test]
    fn overlapping_compiles_with_persistent_growth_isolate_transient_spike() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);
        start(&mut s, "a", f, 10 * GB);
        start(&mut s, "b", f, 10 * GB);
        s.sample(18 * GB);
        let id_a = s.running[0].id;
        let id_b = s.running[1].id;
        assert_eq!(s.finish(id_a, 17 * GB), Some(512 * MB));
        assert_eq!(s.finish(id_b, 16 * GB), Some(GB));
    }

    #[test]
    fn the_biggest_three_are_kept() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);
        for (i, size) in [1u64, 5, 3, 4, 2].into_iter().enumerate() {
            start(&mut s, &format!("p{i}"), f, 0);
            let id = s.running[0].id;
            s.sample(size * GB);
            s.finish(id, 0);
        }
        let sizes: Vec<u64> = s.biggest.iter().map(|b| b.0 / GB).collect();
        assert_eq!(sizes, vec![5, 4, 3]);
    }

    #[test]
    fn begin_lets_one_compile_run_and_frees_the_gate_when_it_ends() {
        crate::memguard::take_deferred();
        let permit = begin("a test");
        assert_eq!(permit.is_none(), crate::memguard::take_deferred());
        drop(permit);
        assert!(!crate::memguard::take_deferred());
    }
}
