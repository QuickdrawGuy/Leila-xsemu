use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use crate::pipeline::host::{Recipe, TablePso};
use crate::shader_replace::LabFile;

const BLOCK: u32 = 32;
const SETTLE: u32 = 2;
const COUNTED: u32 = BLOCK - SETTLE;
const GRACE: u32 = 1;
const SCAN: Duration = Duration::from_millis(500);
const WRITE: Duration = Duration::from_secs(10);
const RESULTS: &str = "lab-results.tsv";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn folder() -> Option<&'static Path> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER.get_or_init(|| folder_from(std::env::var("LEILA_SHADER_LAB").ok().as_deref())).as_deref()
}

fn folder_from(value: Option<&str>) -> Option<PathBuf> {
    let value = value?.trim().trim_matches('"').trim();
    (!value.is_empty() && value != "0").then(|| PathBuf::from(value))
}

#[inline]
pub(crate) fn on() -> bool {
    folder().is_some()
}

static FRAME: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
pub(crate) fn frame() {
    if on() {
        FRAME.fetch_add(1, Ordering::Relaxed);
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(start);
    }
}

fn block_now() -> u32 {
    FRAME.load(Ordering::Relaxed) / BLOCK
}

fn runs_b(test: u32, block: u32) -> bool {
    let mut x = ((u64::from(test) << 32) | u64::from(block / 2)).wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    (x & 1 == 1) != (block & 1 == 1)
}

#[derive(Clone, Copy, Default)]
struct Samples {
    n: u32,
    a: f64,
    b: f64,
    mean: f64,
    squares: f64,
}

impl Samples {
    fn add(&mut self, a: f64, b: f64) {
        self.n += 1;
        self.a += a;
        self.b += b;
        let off = b - a - self.mean;
        self.mean += off / f64::from(self.n);
        self.squares += off * (b - a - self.mean);
    }

    fn two_errors(&self) -> Option<f64> {
        (self.n > 1).then(|| {
            let n = f64::from(self.n);
            2.0 * (self.squares / (n - 1.0) / n).sqrt()
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Side {
    us: f64,
    stretches: u32,
}

#[derive(Default)]
struct Sums {
    open: HashMap<u32, [Side; 2]>,
    lost: HashSet<u32>,
    next: u32,
    dropped: u32,
    samples: Samples,
}

impl Sums {
    fn add(&mut self, block: u32, b: bool, us: f64) {
        let pair = block / 2;
        if pair < self.next {
            return;
        }
        let side = &mut self.open.entry(pair).or_default()[usize::from(b)];
        side.us += us;
        side.stretches += 1;
    }

    fn settle(&mut self, now: u32) {
        let next = now.saturating_sub(GRACE) / 2;
        if next <= self.next {
            return;
        }
        let mut done: Vec<u32> = self.open.keys().copied().filter(|&p| p < next).collect();
        done.sort_unstable();
        for pair in done {
            let [a, b] = self.open.remove(&pair).unwrap_or_default();
            if a.stretches > 0 && b.stretches > 0 && !self.lost.contains(&pair) {
                let frames = f64::from(COUNTED);
                self.samples.add(a.us / frames, b.us / frames);
            }
        }
        let lost = self.lost.len();
        self.lost.retain(|&p| p >= next);
        self.dropped += (lost - self.lost.len()) as u32;
        self.next = next;
    }
}

#[derive(Default)]
struct Built {
    made: u32,
    refused: u32,
    same: Option<bool>,
    note: String,
}

struct Test {
    id: u32,
    hash: String,
    stage: &'static str,
    file: LabFile,
    sums: Mutex<Sums>,
    built: Mutex<Built>,
}

impl Test {
    fn refuse(&self, pipeline: &str, why: &str) {
        let mut built = lock(&self.built);
        built.refused += 1;
        if built.note != why {
            tracing::warn!(hash = %self.hash, stage = self.stage, pipeline, "shader lab: refused, {why}");
            why.clone_into(&mut built.note);
        }
    }
}

#[derive(Clone)]
pub(crate) struct Tags {
    tests: [Option<(Arc<Test>, bool)>; 2],
    block: u32,
}

impl Tags {
    pub(crate) fn block(&self) -> u32 {
        self.block
    }

    pub(crate) fn landed(&self, queue: usize, ticks: u64) {
        let Some(tick) = tick_us(queue) else {
            return self.lost();
        };
        for (test, b) in self.tests.iter().flatten() {
            lock(&test.sums).add(self.block, *b, ticks as f64 * tick);
        }
    }

    pub(crate) fn lost(&self) {
        for (test, _) in self.tests.iter().flatten() {
            lock(&test.sums).lost.insert(self.block / 2);
        }
    }
}

fn tick_us(queue: usize) -> Option<f64> {
    static TICKS: [OnceLock<f64>; 2] = [const { OnceLock::new() }; 2];
    let ticks = TICKS.get(queue)?;
    if let Some(&tick) = ticks.get() {
        return Some(tick);
    }
    let (_, hz) = crate::host::host_if_initialized()?.queue_clock(queue).filter(|c| c.1 != 0)?;
    Some(*ticks.get_or_init(|| 1e6 / hz as f64))
}

struct Alts {
    tests: Vec<Arc<Test>>,
    psos: Vec<TablePso>,
    from: u32,
}

unsafe impl Send for Alts {}
unsafe impl Sync for Alts {}

pub(crate) struct Seat {
    recipe: Recipe,
    bound: AtomicBool,
    any: AtomicBool,
    alts: RwLock<Option<Arc<Alts>>>,
    wanted: Mutex<Vec<u32>>,
}

unsafe impl Send for Seat {}
unsafe impl Sync for Seat {}

static SEATS: Mutex<Vec<Weak<Seat>>> = Mutex::new(Vec::new());

pub(crate) struct Turn {
    alts: Arc<Alts>,
    mask: usize,
    tags: Option<Tags>,
}

impl Turn {
    pub(crate) fn other(&self) -> Option<&TablePso> {
        self.alts.psos.get(self.mask.checked_sub(1)?)
    }

    pub(crate) fn tags(&self) -> Option<Tags> {
        self.tags.clone()
    }
}

pub(crate) fn turn(seat: &Arc<Seat>) -> Option<Turn> {
    if !seat.bound.load(Ordering::Relaxed) && !seat.bound.swap(true, Ordering::Relaxed) {
        lock(&SEATS).push(Arc::downgrade(seat));
    }
    if !seat.any.load(Ordering::Acquire) {
        return None;
    }
    let alts = seat.alts.read().unwrap_or_else(|e| e.into_inner()).clone()?;
    let frame = FRAME.load(Ordering::Relaxed);
    let block = frame / BLOCK;
    if block / 2 < alts.from {
        return None;
    }
    let mut mask = 0;
    let mut tests = [None, None];
    for (i, test) in alts.tests.iter().take(2).enumerate() {
        let b = runs_b(test.id, block);
        mask |= usize::from(b) << i;
        tests[i] = Some((test.clone(), b));
    }
    let tags = (frame % BLOCK >= SETTLE).then_some(Tags { tests, block });
    Some(Turn { alts, mask, tags })
}

impl Seat {
    pub(crate) fn new(recipe: Recipe) -> Self {
        Seat {
            recipe,
            bound: AtomicBool::new(false),
            any: AtomicBool::new(false),
            alts: RwLock::new(None),
            wanted: Mutex::new(Vec::new()),
        }
    }

    fn install(&self, new: Option<(Vec<Arc<Test>>, Vec<TablePso>)>) {
        let mut alts = self.alts.write().unwrap_or_else(|e| e.into_inner());
        let pair = block_now() / 2;
        if let Some(old) = alts.take() {
            for test in &old.tests {
                lock(&test.sums).lost.insert(pair);
                let mut built = lock(&test.built);
                built.made = built.made.saturating_sub(1);
            }
        }
        if let Some((tests, _)) = &new {
            for test in tests {
                lock(&test.built).made += 1;
            }
        }
        *alts = new.map(|(tests, psos)| Arc::new(Alts { tests, psos, from: pair + 1 }));
        self.any.store(alts.is_some(), Ordering::Release);
    }

    fn runs_ended(&self, ids: &[u32]) -> bool {
        let alts = self.alts.read().unwrap_or_else(|e| e.into_inner());
        alts.as_ref().is_some_and(|a| a.tests.iter().any(|t| !ids.contains(&t.id)))
    }
}

type Job = (Weak<Seat>, Vec<(usize, Arc<Test>)>);
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static MORE: Condvar = Condvar::new();

std::thread_local! {
    static BUILDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
pub(crate) fn building() -> bool {
    BUILDING.get()
}

fn low_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

fn start() {
    let builders = std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).clamp(1, 4));
    let spawn = |name: String, run: fn()| {
        if let Err(e) = std::thread::Builder::new().name(name).spawn(run) {
            tracing::warn!(error = %e, "shader lab: a thread could not be started");
        }
    };
    for n in 0..builders {
        spawn(format!("leila-lab-{n}"), || {
            low_priority();
            BUILDING.set(true);
            loop {
                let job = {
                    let mut jobs = lock(&JOBS);
                    loop {
                        match jobs.pop_front() {
                            Some(job) => break job,
                            None => jobs = MORE.wait(jobs).unwrap_or_else(|e| e.into_inner()),
                        }
                    }
                };
                make(job);
            }
        });
    }
    spawn("leila-lab".into(), || {
        low_priority();
        watch();
    });
}

fn make((seat, mut tests): Job) {
    let Some(seat) = seat.upgrade() else { return };
    let ids: Vec<u32> = tests.iter().map(|(_, t)| t.id).collect();
    let current = |seat: &Seat| *lock(&seat.wanted) == ids;
    if !current(&seat) {
        return;
    }
    let recipe = &seat.recipe;
    tests.retain(|(stage, test)| {
        let Some(running) = recipe.running(*stage) else { return false };
        if let Some(why) = crate::shader_replace::lab_mismatch(&test.file, running) {
            test.refuse(&recipe.name, &why);
            return false;
        }
        lock(&test.built).same = Some(running.dxil[..] == test.file.bytes[..]);
        true
    });
    while !tests.is_empty() {
        let mut psos = Vec::new();
        let mut failed = None;
        for mask in 1..1usize << tests.len() {
            let mut codes: Vec<Option<Arc<[u8]>>> = Vec::new();
            for (i, (stage, test)) in tests.iter().enumerate() {
                if (mask >> i) & 1 == 1 {
                    codes.resize(codes.len().max(stage + 1), None);
                    codes[*stage] = Some(test.file.bytes.clone());
                }
            }
            match recipe.build("shader lab", &codes) {
                Ok(pso) => psos.push(pso),
                Err(why) => {
                    failed = Some((mask.ilog2() as usize, why));
                    break;
                }
            }
        }
        let Some((at, why)) = failed else {
            let wanted = lock(&seat.wanted);
            if *wanted == ids {
                seat.install(Some((tests.into_iter().map(|(_, t)| t).collect(), psos)));
            }
            return;
        };
        tests.remove(at).1.refuse(&recipe.name, why);
    }
    let wanted = lock(&seat.wanted);
    if *wanted == ids {
        seat.install(None);
    }
}

struct Entry {
    stamp: (Option<SystemTime>, u64),
    test: Result<Arc<Test>, String>,
}

type Program = (String, &'static str);

fn files(folder: &Path) -> Option<HashMap<Program, (PathBuf, (Option<SystemTime>, u64))>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(HashMap::new()),
        Err(_) => return None,
    };
    let mut found = HashMap::new();
    for entry in entries {
        let entry = entry.ok()?;
        let Some(program) = entry.file_name().to_str().and_then(crate::shader_replace::lab_key) else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        found.insert(program, (entry.path(), (meta.modified().ok(), meta.len())));
    }
    Some(found)
}

fn watch() {
    let Some(folder) = folder() else { return };
    let results = results_file(folder);
    tracing::info!(
        folder = %folder.display(),
        results = %results.display(),
        block = BLOCK,
        "shader lab: open (LEILA_SHADER_LAB); each <hash>.<stage>.dxil there runs by turns with the program's own code"
    );
    let mut entries: HashMap<Program, Entry> = HashMap::new();
    let mut last_id = 0;
    let mut written = Instant::now();
    loop {
        let seats: Vec<Arc<Seat>> = {
            let mut seats = lock(&SEATS);
            seats.retain(|s| s.strong_count() > 0);
            seats.iter().filter_map(Weak::upgrade).collect()
        };
        if let Some(found) = files(folder) {
            entries.retain(|program, entry| {
                let kept = found.contains_key(program);
                if !kept && entry.test.is_ok() {
                    tracing::info!(hash = %program.0, stage = program.1, "shader lab: test ended, its file is gone");
                }
                kept
            });
            for (program, (path, stamp)) in found {
                if entries.get(&program).is_some_and(|e| e.stamp == stamp) {
                    continue;
                }
                let test = crate::shader_replace::lab_load(&path).map(|file| {
                    last_id += 1;
                    Arc::new(Test {
                        id: last_id,
                        hash: program.0.clone(),
                        stage: program.1,
                        file,
                        sums: Mutex::default(),
                        built: Mutex::default(),
                    })
                });
                if let Err(why) = &test {
                    tracing::warn!(hash = %program.0, stage = program.1, "shader lab: refused, {why}");
                }
                entries.insert(program, Entry { stamp, test });
            }
        }
        ask(&seats, &entries);
        if written.elapsed() >= WRITE {
            written = Instant::now();
            report(&results, &entries);
        }
        std::thread::sleep(SCAN);
    }
}

fn ask(seats: &[Arc<Seat>], entries: &HashMap<Program, Entry>) {
    for seat in seats {
        let tests: Vec<(usize, Arc<Test>)> = seat
            .recipe
            .programs()
            .filter_map(|(i, hash, stage)| {
                let test = entries.get(&(hash.to_owned(), stage))?.test.as_ref().ok()?;
                Some((i, test.clone()))
            })
            .take(2)
            .collect();
        let ids: Vec<u32> = tests.iter().map(|(_, t)| t.id).collect();
        let mut wanted = lock(&seat.wanted);
        if *wanted == ids {
            continue;
        }
        if seat.runs_ended(&ids) {
            seat.install(None);
        }
        *wanted = ids;
        drop(wanted);
        if !tests.is_empty() {
            lock(&JOBS).push_back((Arc::downgrade(seat), tests));
            MORE.notify_one();
        }
    }
}

const HEAD: &str = "hash\tstage\ta_us\tb_us\tdiff_us\ttwo_se_us\tframes\tpairs\tlost\tcode\tsame_code\tpipelines\trefused\tnote\n";

fn line(program: &Program, samples: &Samples, lost: u32, code: &str, built: &Built) -> String {
    let n = f64::from(samples.n);
    let or = |value: Option<f64>| value.map_or("-".to_owned(), |v| format!("{v:.3}"));
    let some = |v: f64| or((samples.n > 0).then_some(v));
    let same = match built.same {
        Some(true) => "1",
        Some(false) => "0",
        None => "-",
    };
    let note = if built.note.is_empty() && built.made == 0 { "no second pipeline yet" } else { &built.note };
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{lost}\t{code}\t{same}\t{}\t{}\t{}\n",
        program.0,
        program.1,
        some(samples.a / n),
        some(samples.b / n),
        some(samples.mean),
        or(samples.two_errors()),
        samples.n * 2 * COUNTED,
        samples.n,
        built.made,
        built.refused,
        note.replace(['\t', '\n', '\r'], " "),
    )
}

fn report(path: &Path, entries: &HashMap<Program, Entry>) {
    if entries.is_empty() {
        return;
    }
    let now = block_now();
    let mut programs: Vec<_> = entries.iter().collect();
    programs.sort_by(|a, b| a.0.cmp(b.0));
    let mut text = HEAD.to_owned();
    let (mut timed, mut running, mut refused) = (0, 0, 0);
    for (program, entry) in programs {
        match &entry.test {
            Ok(test) => {
                let (samples, lost) = {
                    let mut sums = lock(&test.sums);
                    sums.settle(now);
                    (sums.samples, sums.dropped)
                };
                let built = lock(&test.built);
                timed += u32::from(samples.n > 1);
                running += u32::from(built.made > 0);
                refused += u32::from(built.made == 0 && built.refused > 0);
                text.push_str(&line(program, &samples, lost, &test.file.code, &built));
            }
            Err(why) => {
                refused += 1;
                let built = Built { refused: 1, note: why.clone(), ..Built::default() };
                text.push_str(&line(program, &Samples::default(), 0, "-", &built));
            }
        }
    }
    let part = path.with_extension("tsv.part");
    if let Err(e) = std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, path)) {
        tracing::warn!(error = %e, file = %path.display(), "shader lab: the results could not be written");
        return;
    }
    tracing::info!(
        files = entries.len(),
        running,
        timed,
        refused,
        waiting = lock(&JOBS).len(),
        frame = FRAME.load(Ordering::Relaxed),
        "shader lab: results written ({RESULTS})"
    );
}

fn results_file(folder: &Path) -> PathBuf {
    log_file().as_deref().and_then(Path::parent).unwrap_or(folder).join(RESULTS)
}

fn log_file() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::HANDLE;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> HANDLE;
        fn GetFileType(file: HANDLE) -> u32;
        fn GetFinalPathNameByHandleW(file: HANDLE, path: *mut u16, room: u32, flags: u32) -> u32;
    }
    const STD_ERROR: u32 = -12i32 as u32;
    const FILE_TYPE_DISK: u32 = 1;
    let mut path = vec![0u16; 32768];
    let length = unsafe {
        let file = GetStdHandle(STD_ERROR);
        if file.is_null() || GetFileType(file) != FILE_TYPE_DISK {
            return None;
        }
        GetFinalPathNameByHandleW(file, path.as_mut_ptr(), path.len() as u32, 0)
    } as usize;
    let path = std::ffi::OsString::from_wide(path.get(..length).filter(|p| !p.is_empty())?);
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(plain) if !plain.starts_with("UNC\\") => Some(PathBuf::from(plain)),
        _ => Some(PathBuf::from(&path)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_the_switch_without_what_cmd_leaves() {
        assert_eq!(folder_from(Some(" \"C:\\lab\" ")), Some(PathBuf::from("C:\\lab")));
        for off in [None, Some(""), Some("  "), Some("\"\""), Some("0"), Some("0 ")] {
            assert_eq!(folder_from(off), None, "{off:?}");
        }
    }

    #[test]
    fn every_pair_of_blocks_runs_both_sides_and_tests_do_not_go_in_step() {
        let mut first = 0;
        let mut together = 0;
        for pair in 0..1000 {
            for test in [1, 2] {
                assert_ne!(runs_b(test, pair * 2), runs_b(test, pair * 2 + 1));
            }
            first += u32::from(runs_b(1, pair * 2));
            together += u32::from(runs_b(1, pair * 2) == runs_b(2, pair * 2));
        }
        assert!((400..600).contains(&first), "{first}");
        assert!((400..600).contains(&together), "{together}");
    }

    #[test]
    fn a_difference_comes_with_its_error() {
        let mut s = Samples::default();
        assert!(s.two_errors().is_none());
        s.add(10.0, 9.0);
        assert!(s.two_errors().is_none());
        s.add(20.0, 17.0);
        s.add(30.0, 28.0);
        assert!((s.mean + 2.0).abs() < 1e-12);
        assert!((s.two_errors().unwrap() - 2.0 / 3f64.sqrt()).abs() < 1e-12);
        assert_eq!((s.a, s.b), (60.0, 54.0));
    }

    #[test]
    fn a_pair_counts_once_landed_with_both_sides_and_nothing_lost() {
        let mut s = Sums::default();
        let frames = f64::from(COUNTED);
        s.add(0, false, frames);
        s.add(0, false, frames);
        s.add(1, true, frames);
        s.add(2, false, frames);
        s.add(4, false, frames);
        s.add(5, true, frames);
        s.lost.insert(2);
        s.add(6, false, frames);
        s.settle(1 + GRACE);
        assert_eq!((s.samples.n, s.next), (0, 0));
        s.settle(6 + GRACE);
        assert_eq!(s.samples.n, 1);
        assert_eq!((s.samples.a, s.samples.b), (2.0, 1.0));
        s.add(0, true, frames);
        assert!(!s.open.contains_key(&0) && s.open.contains_key(&3));
        assert!(s.lost.is_empty());
        assert_eq!(s.dropped, 1);
    }

    #[test]
    fn a_line_has_as_many_fields_as_the_first() {
        let program = ("0123456789abcdef".to_owned(), "pixel");
        let mut samples = Samples::default();
        let built = Built { note: "a\tb\nc".into(), ..Built::default() };
        let fields = |l: &str| l.trim_end_matches('\n').split('\t').count();
        assert_eq!(fields(&line(&program, &samples, 0, "00", &built)), fields(HEAD));
        samples.add(4.0, 3.0);
        samples.add(4.0, 3.0);
        let built = Built { made: 2, same: Some(false), ..Built::default() };
        let text = line(&program, &samples, 3, "00", &built);
        assert_eq!(fields(&text), fields(HEAD));
        assert!(text.starts_with("0123456789abcdef\tpixel\t4.000\t3.000\t-1.000\t0.000\t120\t2\t3\t00\t0\t2\t0\t"), "{text}");
    }
}
