mod drawing;
mod steps;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::flip::{MESH_COUNTS, MESH_LEAN, MESH_PACK, MESH_READS};
use crate::pipeline::host::{Recipe, TablePso};
use leila_shader::emit::lean::{self, Form, How, Pairs};
use steps::Curve;

static COUNTS: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];

const LEAN_SAVES: f32 = 0.08;
const PAIRS_SAVE: f32 = 0.1;
const READS_SAVE: f32 = 0.1;

fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !leila_core::switch::off("LEILA_MESH_LEAN");
        tracing::info!(on, "mesh programs hand over only what their pixel program reads (LEILA_MESH_LEAN)");
        on
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pack {
    Auto,
    Off,
    On,
}

fn pack_of(text: Option<&str>) -> Pack {
    match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Pack::Off,
        Some("1" | "on" | "true" | "yes") => Pack::On,
        _ => Pack::Auto,
    }
}

fn pack() -> Pack {
    static HOW: OnceLock<Pack> = OnceLock::new();
    *HOW.get_or_init(|| {
        let how = pack_of(std::env::var("LEILA_MESH_PACK").ok().as_deref());
        if wanted() {
            tracing::info!(?how, "mesh programs hand over pairs of 16-bit values as one (LEILA_MESH_PACK)");
        }
        how
    })
}

fn reads_configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_MESH_READS");
        if wanted() && reads_wanted_with(on) {
            tracing::info!(on, "mesh programs make the first reads of all their waves together (LEILA_MESH_READS)");
        }
        on
    })
}

fn reads_wanted_with(on: bool) -> bool {
    (on || crate::flip::switches_more(MESH_READS)) && leila_shader::emit::host_waves_always_32()
}

fn reads_wanted() -> bool {
    reads_wanted_with(reads_configured())
}

fn reads_on() -> bool {
    reads_configured() != crate::flip::on_more(MESH_READS)
}

fn counts_configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_MESH_COUNTS");
        if wanted() && (on || crate::flip::switches_more(MESH_COUNTS)) {
            tracing::info!(on, "mesh programs ask for their own counts (LEILA_MESH_COUNTS)");
        }
        on
    })
}

fn counts_wanted() -> bool {
    counts_configured() || crate::flip::switches_more(MESH_COUNTS)
}

fn counts_on() -> bool {
    counts_configured() != crate::flip::on_more(MESH_COUNTS)
}

pub(crate) fn wants(programs: usize) -> bool {
    wanted() && (programs == 2 || (programs == 1 && (reads_wanted() || counts_wanted())))
}

static READS_PAY: AtomicBool = AtomicBool::new(false);

static PAIRS_RIGHT: AtomicBool = AtomicBool::new(false);

pub(crate) fn wanted() -> bool {
    configured() || crate::flip::switches_more(MESH_LEAN)
}

fn pairs_wanted() -> bool {
    (pack() != Pack::Off || crate::flip::switches_more(MESH_PACK)) && leila_shader::emit::host_barycentrics()
}

fn on() -> bool {
    configured() != crate::flip::on_more(MESH_LEAN)
}

fn pairs_on() -> bool {
    (pack() != Pack::Off) != crate::flip::on_more(MESH_PACK)
}

pub(crate) fn flip_idle(arm: u64) -> Option<&'static str> {
    let none = |n: usize| COUNTS[n].load(Ordering::Relaxed) == 0;
    let arms = [(MESH_LEAN, 0), (MESH_PACK, 3), (MESH_READS, 4), (MESH_COUNTS, 5)];
    let idle = arms.iter().filter(|a| arm & a.0 != 0).all(|a| none(a.1));
    if arms.iter().all(|a| arm & a.0 == 0) || !idle {
        return None;
    }
    if arm & (MESH_LEAN | MESH_PACK) == 0 {
        return Some("no mesh pipeline was made that reads ahead or has its own counts");
    }
    Some("no mesh pipeline was made that hands over less")
}

const BINDS: u32 = 64;

const MOST_A_GIB: u64 = 40;

static PIPELINES: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy)]
struct Arms {
    reads: bool,
    counts: bool,
}

impl Arms {
    fn of_the_run() -> Self {
        Arms { reads: crate::flip::switches_more(MESH_READS), counts: crate::flip::switches_more(MESH_COUNTS) }
    }

    fn made<C, P>(self, codes: [Option<C>; 2], mut build: impl FnMut(C) -> Option<P>) -> [Option<P>; 2] {
        let [ahead, counts] = codes;
        let counts = counts.and_then(&mut build);
        let ahead = ahead.filter(|_| counts.is_none() || self.counts).and_then(build);
        [ahead, counts]
    }

    fn plain<P>(self, [ahead, counts]: &[Option<P>; 2]) -> bool {
        (ahead.is_none() || self.reads) && (counts.is_none() || self.counts)
    }
}

const REST: u32 = 2;
const REST_MOST: Duration = Duration::from_secs(8);

type Made = [Option<TablePso>; 4];

const READS_AHEAD: How = How { ahead: true, counts: false };

pub(crate) struct Seat {
    recipe: Recipe,
    binds: AtomicU32,
    made: OnceLock<Made>,
}

unsafe impl Send for Seat {}
unsafe impl Sync for Seat {}

impl Seat {
    pub(crate) fn new(recipe: Recipe) -> Arc<Self> {
        let seat = Arc::new(Seat { recipe, binds: AtomicU32::new(0), made: OnceLock::new() });
        if worker().noted.contains(&seat.mark()) {
            seat.binds.store(BINDS - 1, Ordering::Relaxed);
        }
        seat
    }

    fn mark(&self) -> u64 {
        let bytes = self.recipe.name.bytes().chain([0]).chain(self.recipe.state().bytes());
        bytes.fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
    }

    fn build(&self, curve: &Curve) -> Result<Made, &'static str> {
        const UNKNOWN: &str = "its mesh program's outputs are not known";
        let (mesh, pixel) = self.recipe.lean_stages().ok_or("its programs are not the title's own")?;
        let whole = &mesh.running().dxil;
        let (vertices, values) = lean::declared(whole).ok_or(UNKNOWN)?;
        let saves = |from: u32, to: u32| curve.saves(vertices * from, vertices * to);
        let nothing = || {
            COUNTS[1].fetch_add(1, Ordering::Relaxed);
            Ok([const { None }; 4])
        };
        let ahead = reads_wanted() && READS_PAY.load(Ordering::Acquire);
        let ways = [ahead.then_some(READS_AHEAD), counts_wanted().then_some(How { ahead, counts: true })];
        if saves(values, 0) < LEAN_SAVES && ways == [None; 2] {
            return nothing();
        }
        let arms = Arms::of_the_run();
        let mut failed = None;
        let mut build = |codes: Vec<Vec<u8>>| {
            let codes: Vec<_> = codes.into_iter().map(|code| Some(code.into())).collect();
            self.recipe.build("lean mesh", &codes).map_err(|why| failed = Some(why)).ok()
        };
        let Some(pixel) = pixel else {
            let formed = |how| mesh.lean(Form::Mesh(&[], Pairs::default(), how)).ok_or("its mesh program would bind otherwise");
            let mut last = formed(How::default())?;
            let can = formed(READS_AHEAD).is_ok_and(|code| code != last);
            let mut codes = [None, None];
            for (code, how) in codes.iter_mut().zip(ways) {
                let Some(how) = how.filter(|_| can) else { continue };
                let new = formed(how)?;
                if new != last {
                    last.clone_from(&new);
                    *code = Some(vec![new]);
                }
            }
            let [ahead, counts] = arms.made(codes, build);
            return match (ahead, counts, failed) {
                (None, None, Some(why)) => Err(why),
                (None, None, None) => nothing(),
                (ahead, counts, _) => Ok([None, None, ahead, counts]),
            };
        };
        let lean_pixel = pixel.lean(Form::Pixel(&[])).ok_or("its pixel program would bind otherwise")?;
        let reads = lean::reads(&lean_pixel).map_err(|_| "its pixel program's inputs are not known")?;
        let kept = lean::would_declare(whole, &reads).ok_or(UNKNOWN)?;
        let formed = |pairs, how| mesh.lean(Form::Mesh(&reads, pairs, how)).ok_or("its mesh program would bind otherwise");
        let mesh = |pairs| formed(pairs, How::default());
        let agreed = |mesh: Vec<u8>, pixel: Vec<u8>| match lean::agree(&mesh, &pixel) {
            true => Ok(vec![mesh, pixel]),
            false => Err("its mesh program would not hand over all that is read"),
        };
        let paired = || -> Result<Option<(Vec<Vec<u8>>, Pairs)>, &'static str> {
            let row = lean::free_row(&lean_pixel).map_err(|_| "its pixel program's inputs are not known")?;
            let all = mesh(Pairs { most: u32::MAX, row })?;
            let least = lean::declared(&all).ok_or(UNKNOWN)?.1;
            let most = kept.saturating_sub(least);
            let best = saves(kept, least);
            if best >= PAIRS_SAVE
                && let Some(few) = (1..=most).find(|&n| saves(kept, kept - n) >= best - 0.05)
            {
                let pairs = Pairs { most: if few == most { u32::MAX } else { few }, row };
                let code = if few == most { all } else { mesh(pairs)? };
                let packed = lean::packed(&code).map_err(|_| UNKNOWN)?;
                let pixel = pixel.lean(Form::Pixel(&packed)).ok_or("its pixel program would bind otherwise")?;
                return agreed(code, pixel).map(|codes| Some((codes, pairs)));
            }
            Ok(None)
        };
        let mut two = None;
        if pairs_wanted() && PAIRS_RIGHT.load(Ordering::Acquire) {
            two = paired().unwrap_or_else(|why| {
                tracing::debug!(pipeline = %self.recipe.name, "mesh pipeline with pairs: none, {why}");
                None
            });
        }
        let pairs = two.as_ref().map_or(Pairs::default(), |t| t.1);
        let mut codes = [None, None];
        if ways != [None; 2] {
            let mut last = mesh(pairs)?;
            let can = formed(pairs, READS_AHEAD).is_ok_and(|code| code != last);
            for (codes, how) in codes.iter_mut().zip(ways) {
                let Some(how) = how.filter(|_| can) else { continue };
                let mut one = || -> Result<Option<Vec<Vec<u8>>>, &'static str> {
                    let code = formed(pairs, how)?;
                    if code == last {
                        return Ok(None);
                    }
                    last.clone_from(&code);
                    let packed = lean::packed(&code).map_err(|_| UNKNOWN)?;
                    let pixel = pixel.lean(Form::Pixel(&packed)).ok_or("its pixel program would bind otherwise")?;
                    agreed(code, pixel).map(Some)
                };
                *codes = one().unwrap_or_else(|why| {
                    tracing::debug!(pipeline = %self.recipe.name, ?how, "mesh pipeline: none, {why}");
                    None
                });
            }
        }
        let ways = arms.made(codes, &mut build);
        let mut made: Made = [const { None }; 4];
        if arms.plain(&ways) {
            made[1] = two.and_then(|t| build(t.0));
            if saves(values, kept) >= LEAN_SAVES && (made[1].is_none() || crate::flip::switches_more(MESH_PACK)) {
                made[0] = build(agreed(mesh(Pairs::default())?, lean_pixel.clone())?);
            }
        }
        [made[2], made[3]] = ways;
        if made.iter().all(Option::is_none) {
            return failed.map_or_else(nothing, Err);
        }
        tracing::trace!(pipeline = %self.recipe.name, vertices, values, kept, lean = made[0].is_some(), pairs = made[1].is_some(), ahead = made[2].is_some(), counts = made[3].is_some(), "lean mesh pipeline");
        Ok(made)
    }
}

#[inline]
pub(crate) fn turn(seat: &Arc<Seat>) -> Option<&TablePso> {
    if !on() {
        return None;
    }
    match seat.made.get() {
        Some([lean, pairs, ahead, counts]) => {
            let counts = counts.as_ref().filter(|_| counts_on());
            let ahead = ahead.as_ref().filter(|_| reads_on());
            counts.or(ahead).or(pairs.as_ref().filter(|_| pairs_on())).or(lean.as_ref())
        }
        None => {
            if seat.binds.fetch_add(1, Ordering::Relaxed) + 1 == BINDS {
                worker().ask(seat);
            }
            None
        }
    }
}

struct Worker {
    send: Option<Mutex<Sender<Weak<Seat>>>>,
    noted: HashSet<u64>,
}

impl Worker {
    #[cold]
    fn ask(&self, seat: &Arc<Seat>) {
        if let Some(send) = &self.send {
            let _ = send.lock().unwrap_or_else(|e| e.into_inner()).send(Arc::downgrade(seat));
        }
    }
}

fn worker() -> &'static Worker {
    static WORKER: OnceLock<Worker> = OnceLock::new();
    WORKER.get_or_init(|| {
        let notes = Notes::read();
        let noted = notes.marks.clone();
        let (send, take) = channel::<Weak<Seat>>();
        let mut builder = std::thread::Builder::new().name("leila-mesh-lean".to_owned());
        if let Some(stack) = crate::pipeline::worker_stack() {
            builder = builder.stack_size(stack);
        }
        let started = builder.spawn(move || run(&take, notes));
        if let Err(e) = &started {
            tracing::warn!(error = %e, "lean mesh pipelines: the thread could not be started, none are made");
        }
        Worker { send: started.is_ok().then_some(Mutex::new(send)), noted }
    })
}

fn run(take: &Receiver<Weak<Seat>>, mut notes: Notes) {
    low_priority();
    let mut waiting: Vec<Arc<Seat>> = Vec::new();
    if unasked(&notes) {
        wait_for_quiet(take, &mut waiting);
    }
    let curve = ask_card(&mut notes);
    let most = crate::pipeline::total_ram_gib().map_or(usize::MAX, |g| (g.max(4) * MOST_A_GIB) as usize);
    let arms = Arms::of_the_run();
    let most = if arms.reads || arms.counts { most.saturating_mul(2) } else { most };
    let mut said = ([0; 4], Instant::now());
    loop {
        if waiting.is_empty() {
            let Ok(seat) = take.recv() else { return };
            waiting.extend(seat.upgrade());
        }
        waiting.extend(take.try_iter().filter_map(|s| s.upgrade()));
        let Some(seat) = most_bound(&mut waiting) else { continue };
        let since = Instant::now();
        if PIPELINES.load(Ordering::Relaxed) >= most {
            let _ = seat.made.set([const { None }; 4]);
        } else if one(&seat, &curve) {
            notes.marks.insert(seat.mark());
        }
        let worked = since.elapsed();
        let [made, enough, left, pairs, ahead, counts] = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
        if [made, pairs, ahead, counts] != said.0 && (waiting.is_empty() || said.1.elapsed() >= Duration::from_secs(30)) {
            said = ([made, pairs, ahead, counts], Instant::now());
            tracing::info!(
                "lean mesh pipelines: {made} made, {pairs} with pairs, {ahead} with reads ahead, {counts} with their own counts, {enough} would gain nothing, {left} left as they are, {} waiting{}",
                waiting.len(),
                if PIPELINES.load(Ordering::Relaxed) >= most { "; as many as this PC's memory is for" } else { "" }
            );
            notes.write();
        }
        if crate::pipeline::phases_done() {
            std::thread::sleep(rest(worked));
        }
    }
}

fn rest(worked: Duration) -> Duration {
    (worked * REST).min(REST_MOST)
}

fn most_bound(waiting: &mut Vec<Arc<Seat>>) -> Option<Arc<Seat>> {
    waiting.retain(|s| Arc::strong_count(s) > 1);
    let at = waiting.iter().enumerate().max_by_key(|(_, s)| s.binds.load(Ordering::Relaxed))?.0;
    Some(waiting.swap_remove(at))
}

const TRIES: u8 = 3;

fn unasked(notes: &Notes) -> bool {
    let picture = pairs_wanted() && pack() != Pack::On;
    notes.tries < TRIES && (notes.curve.is_none() || (picture && notes.pairs.is_none()) || (reads_wanted() && notes.reads_pay.is_none()))
}

const LOOK: Duration = Duration::from_millis(250);
const QUIET_LOOKS: u32 = 4;
const WAITS_MOST: Duration = Duration::from_secs(30);

fn wait_for_quiet(take: &Receiver<Weak<Seat>>, waiting: &mut Vec<Arc<Seat>>) {
    let (mut quiet, mut first) = (0, None);
    while !quiet_enough(&mut quiet, crate::pipeline::none_being_made(), first.map(|at: Instant| at.elapsed())) {
        match take.recv_timeout(LOOK) {
            Ok(seat) => {
                waiting.extend(seat.upgrade());
                first.get_or_insert_with(Instant::now);
                std::thread::sleep(LOOK);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        waiting.extend(take.try_iter().filter_map(|s| s.upgrade()));
    }
}

fn quiet_enough(quiet: &mut u32, none_being_made: bool, waited: Option<Duration>) -> bool {
    *quiet = if none_being_made { *quiet + 1 } else { 0 };
    *quiet > QUIET_LOOKS || waited.is_some_and(|w| w >= WAITS_MOST)
}

fn ask_card(notes: &mut Notes) -> Curve {
    let picture = pairs_wanted() && pack() != Pack::On;
    let known = notes.curve.clone();
    let device = crate::host::host().map(|h| h.device.clone()).filter(|_| notes.tries < TRIES);
    if let Some(device) = &device
        && (known.is_none() || (picture && notes.pairs.is_none()) || (reads_wanted() && notes.reads_pay.is_none()))
    {
        notes.tries += 1;
        notes.write();
        let timed = known.is_some() || timed(device, notes);
        let drawn = !picture || notes.pairs.is_some() || drawn(device, notes);
        let read = !reads_wanted() || notes.reads_pay.is_some() || reads_timed(device, notes);
        if timed && drawn && read {
            notes.tries = 0;
        }
        notes.write();
    }
    READS_PAY.store(notes.reads_pay == Some(true), Ordering::Release);
    let right = pack() == Pack::On || notes.pairs == Some(true);
    PAIRS_RIGHT.store(right, Ordering::Release);
    if picture && !right {
        tracing::info!("mesh programs hand over no pairs on this card: they are not known to come out right");
    }
    let curve = notes.curve.clone().unwrap_or_else(|| {
        tracing::warn!("mesh groups on this card: not timed, the known steps are taken");
        Curve::known()
    });
    if notes.unsure {
        notes.curve = None;
    }
    if known.is_some() {
        tracing::info!("mesh groups on this card, as timed before: {curve}");
    }
    curve
}

fn timed(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, notes: &mut Notes) -> bool {
    let since = Instant::now();
    match steps::time(device) {
        Ok((curve, sure)) => {
            let how = if sure { "" } else { ", each time otherwise, so again at the next start" };
            tracing::info!("mesh groups on this card, timed in {} ms{how}: {curve}", since.elapsed().as_millis());
            notes.curve = Some(curve);
            notes.unsure = !sure;
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "mesh groups on this card: the timing failed");
            false
        }
    }
}

fn reads_timed(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, notes: &mut Notes) -> bool {
    match steps::reads_save(device) {
        Ok(part) => {
            let pays = part >= READS_SAVE;
            tracing::info!(pays, "mesh programs with their reads ahead on this card: {:.0} % of the time saved", part * 100.0);
            notes.reads_pay = Some(pays);
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "mesh programs with their reads ahead on this card: the timing failed");
            false
        }
    }
}

fn drawn(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, notes: &mut Notes) -> bool {
    let since = Instant::now();
    match drawing::right(device) {
        Ok(said) => {
            let ms = since.elapsed().as_millis();
            match &said {
                Ok(()) => tracing::info!("pairs of values come out right on this card, drawn in {ms} ms"),
                Err(why) => tracing::info!("pairs of values do not come out right on this card, drawn in {ms} ms: {why}"),
            }
            notes.pairs = Some(said.is_ok());
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "pairs of values on this card: the drawing failed");
            false
        }
    }
}

fn one(seat: &Seat, curve: &Curve) -> bool {
    let count = |n: usize| COUNTS[n].fetch_add(1, Ordering::Relaxed);
    let made = seat.build(curve).unwrap_or_else(|why| {
        tracing::debug!(pipeline = %seat.recipe.name, "lean mesh pipeline: none, {why}");
        count(2);
        [const { None }; 4]
    });
    let is = made.each_ref().map(Option::is_some);
    PIPELINES.fetch_add(is.iter().filter(|is| **is).count(), Ordering::Relaxed);
    let _ = seat.made.set(made);
    if is[1] {
        count(3);
    }
    if is[2] {
        count(4);
    }
    if is[3] {
        count(5);
    }
    let any = is.contains(&true);
    if any {
        count(0);
    }
    any
}

#[derive(Default)]
struct Notes {
    path: Option<PathBuf>,
    card: Option<String>,
    curve: Option<Curve>,
    unsure: bool,
    pairs: Option<bool>,
    reads_pay: Option<bool>,
    tries: u8,
    marks: HashSet<u64>,
}

const PAIRS: &str = "pairs-1";
const READS: &str = "reads-1";
const STARTS: &str = "starts";

impl Notes {
    fn read() -> Self {
        let path = crate::pipeline::blobs::dir().map(|d| d.join("mesh-lean-v1.txt"));
        let card = crate::pipeline::blobs::windows_identity().map(|i| {
            let adapter: String = i.adapter.iter().map(|b| format!("{b:02x}")).collect();
            format!("{adapter}-{:x}", i.driver)
        });
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        Notes { path, ..Self::parse(&text, card) }
    }

    fn parse(text: &str, card: Option<String>) -> Self {
        let mut lines = text.lines();
        let curve = lines.next().and_then(|l| l.split_once(' ')).filter(|(of, _)| card.as_deref() == Some(*of));
        let curve = curve.and_then(|(_, times)| Curve::read(times));
        let (mut pairs, mut reads_pay, mut tries, mut marks) = (None, None, 0, HashSet::new());
        let word = |said: &str| ["no", "yes"].iter().position(|w| *w == said).map(|n| n == 1);
        for line in lines {
            let mut words = line.split(' ');
            let first = words.next().unwrap_or_default();
            match (first, words.next(), words.next()) {
                (PAIRS, of, Some(said)) if of == card.as_deref() => pairs = word(said),
                (READS, of, Some(said)) if of == card.as_deref() => reads_pay = word(said),
                (STARTS, of, Some(n)) if of == card.as_deref() => tries = n.parse().unwrap_or(0),
                _ => marks.extend(u64::from_str_radix(line, 16).ok()),
            }
        }
        let (pairs, reads_pay, tries) = if card.is_some() { (pairs, reads_pay, tries) } else { (None, None, 0) };
        Notes { path: None, card, curve, pairs, reads_pay, tries, marks, unsure: false }
    }

    fn text(&self) -> String {
        let mut marks: Vec<_> = self.marks.iter().collect();
        marks.sort();
        let mut first = match (&self.card, &self.curve) {
            (Some(card), Some(curve)) if !self.unsure => format!("{card} {}\n", curve.words()),
            _ => "-\n".to_owned(),
        };
        if let Some(card) = &self.card {
            if let Some(right) = self.pairs {
                first += &format!("{PAIRS} {card} {}\n", if right { "yes" } else { "no" });
            }
            if let Some(pays) = self.reads_pay {
                first += &format!("{READS} {card} {}\n", if pays { "yes" } else { "no" });
            }
            if self.tries > 0 {
                first += &format!("{STARTS} {card} {}\n", self.tries);
            }
        }
        marks.iter().fold(first, |text, mark| format!("{text}{mark:016x}\n"))
    }

    fn write(&self) {
        let Some(path) = &self.path else { return };
        let new = path.with_extension("new");
        if let Err(e) = std::fs::write(&new, self.text()).and_then(|()| std::fs::rename(&new, path)) {
            tracing::debug!(error = %e, "lean mesh pipelines: not noted for the next run");
        }
    }
}

fn low_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arms_say_why_they_did_nothing() {
        assert_eq!(flip_idle(0), None);
        for arm in [MESH_LEAN, MESH_PACK, MESH_READS, MESH_COUNTS] {
            assert!(flip_idle(arm).is_some_and(|why| !why.contains(';')));
        }
    }

    #[test]
    fn the_card_is_asked_once_no_pipeline_is_being_made() {
        let mut quiet = 0;
        let looks = |quiet: &mut u32, all: &[bool]| all.iter().map(|&none| quiet_enough(quiet, none, None)).collect::<Vec<_>>();
        assert!(!looks(&mut quiet, &[false, true, true, true, false, true, true, true, true]).contains(&true));
        assert_eq!(looks(&mut quiet, &[true]), [true]);
        assert!(!quiet_enough(&mut 0, false, Some(WAITS_MOST / 2)));
        assert!(quiet_enough(&mut 0, false, Some(WAITS_MOST)));
    }

    #[test]
    fn notes_come_back_for_the_same_card_alone() {
        let card = |s: &str| Some(s.to_owned());
        let notes = Notes { path: None, card: card("a-1"), curve: Some(Curve::known()), pairs: Some(true), reads_pay: Some(false), tries: 2, marks: [7, u64::MAX].into(), unsure: false };
        let same = Notes::parse(&notes.text(), card("a-1"));
        assert_eq!((same.curve, same.marks), (Some(Curve::known()), notes.marks.clone()));
        assert_eq!((same.pairs, same.reads_pay, same.tries), (Some(true), Some(false), 2));
        let other = Notes::parse(&notes.text(), card("a-2"));
        assert_eq!((other.curve, other.marks), (None, notes.marks.clone()), "a hint holds on any card");
        assert_eq!((other.pairs, other.reads_pay, other.tries), (None, None, 0));
        let unsure = Notes { unsure: true, pairs: Some(false), tries: 0, ..notes };
        let next = Notes::parse(&unsure.text(), card("a-1"));
        assert_eq!((next.curve, next.pairs, next.tries, next.marks.len()), (None, Some(false), 0, 2), "timed again, not drawn");
        for text in ["", "-\nx\n", "a-1 1 2 3\n", "a-1"] {
            let none = Notes::parse(text, card("a-1"));
            assert!(none.curve.is_none() && none.marks.is_empty());
        }
        assert!(Notes::parse("- 1\n", None).curve.is_none());
    }

    #[test]
    fn the_word_for_pairs_is_read() {
        for (text, how) in [("", Pack::Auto), ("auto", Pack::Auto), (" 0 ", Pack::Off), ("OFF", Pack::Off), ("1", Pack::On), ("x", Pack::Auto)] {
            assert_eq!(pack_of(Some(text)), how, "{text}");
        }
        assert_eq!(pack_of(None), Pack::Auto);
    }

    #[test]
    fn only_what_can_be_bound_is_made() {
        let made = |reads, counts, codes| {
            let arms = Arms { reads, counts };
            let ways = arms.made(codes, Some::<u8>);
            (ways, arms.plain(&ways))
        };
        assert_eq!(made(false, false, [None, None]), ([None, None], true));
        assert_eq!(made(false, false, [Some(1), None]), ([Some(1), None], false));
        assert_eq!(made(false, false, [Some(1), Some(2)]), ([None, Some(2)], false));
        assert_eq!(made(true, false, [Some(1), Some(2)]), ([None, Some(2)], false));
        assert_eq!(made(true, false, [Some(1), None]), ([Some(1), None], true));
        assert_eq!(made(false, true, [Some(1), Some(2)]), ([Some(1), Some(2)], false));
        assert_eq!(made(true, true, [Some(1), Some(2)]), ([Some(1), Some(2)], true));
        let arms = Arms { reads: false, counts: false };
        let ways = arms.made([Some(1), Some(2)], |code| (code == 1).then_some(code));
        assert_eq!((ways, arms.plain(&ways)), ([Some(1), None], false));
    }

    #[test]
    fn it_rests_longer_than_it_works() {
        assert_eq!(rest(Duration::from_millis(5)), Duration::from_millis(10));
        assert_eq!(rest(Duration::from_secs(60)), REST_MOST);
    }
}
