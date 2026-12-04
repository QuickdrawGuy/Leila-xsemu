use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) fn on() -> bool {
    crate::asked_for!("LEILA_SWEEP_OFF_THREAD")
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Due {
    pub(crate) whole: Option<u64>,
    pub(crate) census: bool,
}

pub(crate) struct Line {
    whole: AtomicU64,
    census: AtomicBool,
    worker: OnceLock<std::thread::Thread>,
    replaced: AtomicU64,
}

impl Line {
    pub(crate) const fn new() -> Self {
        Self { whole: AtomicU64::new(0), census: AtomicBool::new(false), worker: OnceLock::new(), replaced: AtomicU64::new(0) }
    }

    pub(crate) fn serve_here(&self) {
        let _ = self.worker.set(std::thread::current());
    }

    pub(crate) fn ask_whole(&self, now: u64) -> bool {
        let replaced = self.whole.swap(now.max(1), Ordering::AcqRel) != 0;
        if replaced {
            self.replaced.fetch_add(1, Ordering::Relaxed);
        }
        self.wake();
        replaced
    }

    pub(crate) fn ask_census(&self) {
        self.census.store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        if let Some(worker) = self.worker.get() {
            worker.unpark();
        }
    }

    pub(crate) fn take(&self) -> Option<Due> {
        let whole = self.whole.swap(0, Ordering::AcqRel);
        let census = self.census.swap(false, Ordering::AcqRel);
        (whole != 0 || census).then_some(Due { whole: (whole != 0).then_some(whole), census })
    }

    pub(crate) fn next(&self) -> Due {
        loop {
            if let Some(due) = self.take() {
                return due;
            }
            std::thread::park();
        }
    }
}

static LINE: Line = Line::new();

fn thread() -> bool {
    static MADE: OnceLock<bool> = OnceLock::new();
    *MADE.get_or_init(|| {
        let made = std::thread::Builder::new().name("leila-sweep".into()).spawn(run).is_ok();
        if made {
            tracing::info!("the sweep's thread is made: the whole sweep runs there (LEILA_SWEEP_OFF_THREAD)");
        } else {
            tracing::warn!("the sweep's thread was not made; the sweep stays on the submitting thread");
        }
        made
    })
}

fn run() {
    crate::cores::keep_off_the_frames_cores("leila-sweep");
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
    HERE.set(true);
    LINE.serve_here();
    loop {
        let due = LINE.next();
        SLICES.with_borrow_mut(|s| *s = Slices::begin("the pass's start"));
        if due.whole.is_some() {
            super::sweep_pass(false);
        }
        if due.census {
            slice("the memory census");
            #[cfg(feature = "diagnostics")]
            crate::copystat::log_memory();
        }
        let done = SLICES.with_borrow_mut(Slices::end);
        STATS.pass(&done);
        line();
    }
}

pub(crate) fn ask(now: u64) -> bool {
    if !thread() {
        return false;
    }
    LINE.ask_whole(now);
    true
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn ask_census() -> bool {
    if !on() || !thread() {
        return false;
    }
    LINE.ask_census();
    true
}

thread_local! {
    static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SLICES: RefCell<Slices> = RefCell::new(Slices::begin(""));
}

pub(crate) fn here() -> bool {
    HERE.get()
}

pub(crate) const SLICE: Duration = Duration::from_millis(5);
const YIELD: Duration = Duration::from_millis(1);

#[derive(Debug)]
pub(crate) struct Slices {
    step: &'static str,
    step_work: Duration,
    mark: Instant,
    since_yield: Duration,
    work: Duration,
    longest_step: (Duration, &'static str),
    yields: u64,
}

impl Slices {
    pub(crate) fn begin(step: &'static str) -> Self {
        Self {
            step,
            step_work: Duration::ZERO,
            mark: Instant::now(),
            since_yield: Duration::ZERO,
            work: Duration::ZERO,
            longest_step: (Duration::ZERO, ""),
            yields: 0,
        }
    }

    fn run(&mut self) {
        let now = Instant::now();
        let ran = now - self.mark;
        self.step_work += ran;
        self.since_yield += ran;
        self.mark = now;
    }

    fn close_step(&mut self) {
        if self.step_work > self.longest_step.0 {
            self.longest_step = (self.step_work, self.step);
        }
        self.step_work = Duration::ZERO;
    }

    pub(crate) fn between(&mut self, step: &'static str, most: Duration, pause: impl FnOnce()) {
        self.run();
        if step != self.step {
            self.close_step();
            self.step = step;
        }
        if self.since_yield >= most {
            self.work += std::mem::take(&mut self.since_yield);
            pause();
            self.yields += 1;
            self.mark = Instant::now();
        }
    }

    pub(crate) fn end(&mut self) -> Self {
        self.run();
        self.close_step();
        self.work += std::mem::take(&mut self.since_yield);
        std::mem::replace(self, Self::begin(""))
    }
}

pub(crate) fn slice(step: &'static str) {
    if here() {
        SLICES.with_borrow_mut(|s| s.between(step, SLICE, || std::thread::sleep(YIELD)));
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Held {
    SlotLook,
    Heaps,
    TexturesLook,
    Windows,
}

const HELD_NAMES: [&str; 4] =
    ["the textures (slot eviction, a part)", "the heaps (slot eviction)", "the textures (sweep)", "the windows (write)"];

pub(crate) fn held(what: Held, since: Instant) {
    if here() {
        STATS.held[what as usize].fetch_max(since.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
}

pub(crate) fn skipped() {
    if here() {
        STATS.skipped.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn submit_side(took: Duration) {
    STATS.asks.fetch_add(1, Ordering::Relaxed);
    STATS.submit_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

struct Stats {
    passes: AtomicU64,
    work_us: AtomicU64,
    longest_pass_us: AtomicU64,
    longest_step: Mutex<(Duration, &'static str)>,
    yields: AtomicU64,
    asks: AtomicU64,
    submit_us: AtomicU64,
    skipped: AtomicU64,
    held: [AtomicU64; 4],
    line_at: AtomicU64,
}

static STATS: Stats = Stats {
    passes: AtomicU64::new(0),
    work_us: AtomicU64::new(0),
    longest_pass_us: AtomicU64::new(0),
    longest_step: Mutex::new((Duration::ZERO, "")),
    yields: AtomicU64::new(0),
    asks: AtomicU64::new(0),
    submit_us: AtomicU64::new(0),
    skipped: AtomicU64::new(0),
    held: [const { AtomicU64::new(0) }; 4],
    line_at: AtomicU64::new(0),
};

impl Stats {
    fn pass(&self, done: &Slices) {
        let us = done.work.as_micros() as u64;
        self.passes.fetch_add(1, Ordering::Relaxed);
        self.work_us.fetch_add(us, Ordering::Relaxed);
        self.longest_pass_us.fetch_max(us, Ordering::Relaxed);
        self.yields.fetch_add(done.yields, Ordering::Relaxed);
        let mut longest = self.longest_step.lock().unwrap_or_else(|e| e.into_inner());
        if done.longest_step.0 > longest.0 {
            *longest = done.longest_step;
        }
    }
}

fn line() {
    let now = super::now_ms();
    let at = STATS.line_at.load(Ordering::Relaxed);
    if now < at + 1000 {
        return;
    }
    STATS.line_at.store(now, Ordering::Relaxed);
    let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
    let ms = |us: u64| us as f64 / 1e3;
    let (step_took, step) = std::mem::take(&mut *STATS.longest_step.lock().unwrap_or_else(|e| e.into_inner()));
    let held: Vec<String> = STATS
        .held
        .iter()
        .zip(HELD_NAMES)
        .filter_map(|(us, name)| {
            let us = take(us);
            (us > 0).then(|| format!("{name} {:.1} ms", ms(us)))
        })
        .collect();
    tracing::info!(
        "sweep aside: {} passes, {:.1} ms of work (longest pass {:.1} ms, longest step {:.1} ms: {step}), {} yields, {} replaced \
         before they began; the submitting thread {:.2} ms on sweep duties in {} words; {} skipped for locks; longest lock holds: {}",
        take(&STATS.passes),
        ms(take(&STATS.work_us)),
        ms(take(&STATS.longest_pass_us)),
        step_took.as_secs_f64() * 1e3,
        take(&STATS.yields),
        take(&LINE.replaced),
        ms(take(&STATS.submit_us)),
        take(&STATS.asks),
        take(&STATS.skipped),
        if held.is_empty() { "none".to_owned() } else { held.join(", ") },
    );
}

#[cfg(test)]
mod tests {
    use super::{Due, Line, Slices};
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::Duration;

    fn leaked() -> &'static Line {
        Box::leak(Box::new(Line::new()))
    }

    #[test]
    fn a_sweep_asked_for_is_taken_by_the_serving_thread() {
        let line = leaked();
        let me = std::thread::current().id();
        let (ready, is_ready) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            line.serve_here();
            ready.send(()).unwrap();
            let due = line.next();
            (std::thread::current().id(), due)
        });
        is_ready.recv().unwrap();
        assert!(!line.ask_whole(1234));
        let (them, due) = worker.join().unwrap();
        assert_ne!(them, me);
        assert_eq!(due, Due { whole: Some(1234), census: false });
    }

    #[test]
    fn sweeps_asked_while_a_pass_runs_never_wait_and_the_newest_wins() {
        let line = leaked();
        let gate = Arc::new(Barrier::new(2));
        let (began, has_begun) = mpsc::channel();
        let worker = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                line.serve_here();
                let mut seen = Vec::new();
                for _ in 0..2 {
                    let due = line.next();
                    seen.push(due.whole.unwrap());
                    began.send(()).unwrap();
                    gate.wait();
                }
                seen
            })
        };
        line.ask_whole(1);
        has_begun.recv().unwrap();
        let (said, all_said) = mpsc::channel();
        std::thread::spawn(move || {
            assert!(!line.ask_whole(2));
            assert!(line.ask_whole(3));
            assert!(line.ask_whole(4));
            said.send(()).unwrap();
        });
        all_said.recv_timeout(Duration::from_secs(5)).expect("asking waited for the pass");
        gate.wait();
        has_begun.recv().unwrap();
        gate.wait();
        assert_eq!(worker.join().unwrap(), vec![1, 4]);
        assert_eq!(line.replaced.load(Relaxed), 2);
        assert!(line.take().is_none());
    }

    #[test]
    fn the_census_goes_with_the_next_pass_once() {
        let line = leaked();
        line.ask_census();
        line.ask_census();
        line.ask_whole(5);
        assert_eq!(line.take(), Some(Due { whole: Some(5), census: true }));
        assert!(line.take().is_none());
    }

    #[test]
    fn a_word_given_before_the_thread_parks_is_not_lost() {
        let line = leaked();
        assert!(line.take().is_none());
        line.ask_census();
        let worker = std::thread::spawn(move || {
            line.serve_here();
            line.next()
        });
        assert_eq!(worker.join().unwrap(), Due { whole: None, census: true });
    }

    #[test]
    fn a_long_pass_yields_between_slices_and_counts_only_its_work() {
        let work = |ms: u64| {
            let began = std::time::Instant::now();
            while began.elapsed() < Duration::from_millis(ms) {
                std::hint::spin_loop();
            }
        };
        const MOST: Duration = Duration::from_millis(20);
        let mut s = Slices::begin("first");
        let mut paused = 0;
        work(2);
        s.between("second", MOST, || paused += 1);
        assert_eq!(paused, 0, "2 ms of work is under the slice");
        work(25);
        s.between("second", MOST, || {
            paused += 1;
            std::thread::sleep(Duration::from_millis(300));
        });
        assert_eq!(paused, 1, "27 ms of work is over it");
        work(1);
        let done = s.end();
        assert_eq!(done.yields, 1);
        assert!(done.work >= Duration::from_millis(28), "{:?}", done.work);
        assert!(done.work < Duration::from_millis(300), "the yield counted as work: {:?}", done.work);
        assert_eq!(done.longest_step.1, "second");
    }
}
