use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use crate::barriers::{ACCESS_UNORDERED_ACCESS, Global};
use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

fn locked<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Between {
    calls: u64,
    own: u64,
    unordered: u64,
    other: u64,
    textures: u64,
    work: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sum {
    hits: u64,
    lists: u64,
    apart: u64,
    bare: u64,
    waited: u64,
    between: Between,
}

#[derive(Default)]
struct Gaps {
    lists: HashMap<usize, (u64, Between)>,
    sum: Sum,
    known: HashMap<String, bool>,
}

impl Gaps {
    fn barrier(&mut self, list: usize, unordered: u64, other: u64, textures: u64) {
        if let Some((_, b)) = self.lists.get_mut(&list) {
            b.calls += 1;
            b.unordered += unordered;
            b.other += other;
            b.textures += textures;
        }
    }

    fn own(&mut self, list: usize) {
        if let Some((_, b)) = self.lists.get_mut(&list) {
            b.own += 1;
        }
    }

    fn work(&mut self, list: usize) {
        if let Some((_, b)) = self.lists.get_mut(&list) {
            b.work = true;
        }
    }

    fn hit(&mut self, list: usize, id: u64) {
        self.sum.hits += 1;
        let before = self.lists.insert(list, (id, Between::default()));
        let Some((_, b)) = before.filter(|b| b.0 == id) else {
            self.sum.lists += 1;
            return;
        };
        if b.work {
            self.sum.apart += 1;
        } else if b.calls == 0 {
            self.sum.bare += 1;
        } else {
            self.sum.waited += 1;
            let sum = &mut self.sum.between;
            sum.calls += b.calls;
            sum.own += b.own;
            sum.unordered += b.unordered;
            sum.other += b.other;
            sum.textures += b.textures;
        }
    }
}

static GAPS: Mutex<Option<Gaps>> = Mutex::new(None);

fn gaps(f: impl FnOnce(&mut Gaps)) {
    f(locked(&GAPS).get_or_insert_with(Gaps::default));
}

fn list7(list: &HostList) -> usize {
    use windows::core::Interface;
    list.list7.as_raw() as usize
}

pub(crate) fn barrier(list: usize, globals: &[Global], textures: usize) {
    let unordered = globals.iter().filter(|g| g.access == [ACCESS_UNORDERED_ACCESS; 2]).count();
    gaps(|g| g.barrier(list, unordered as u64, (globals.len() - unordered) as u64, textures as u64));
}

pub(crate) fn own(list: usize) {
    gaps(|g| g.own(list));
}

pub(crate) fn other_work(list: &HostList) {
    gaps(|g| g.work(list7(list)));
}

fn shades_hits(name: &str) -> bool {
    name.starts_with("CS_RaytracingResolve")
}

pub(crate) fn dispatched(list: &HostList, p: &HostPipeline) {
    let Some(stage) = p.stages.first() else { return };
    let (at, id) = (list7(list), list.id());
    gaps(|g| {
        let hash = stage.shader.hash.as_str();
        let hit = match g.known.get(hash) {
            Some(&hit) => hit,
            None => {
                let hit = stage.shader.title_name().is_some_and(shades_hits);
                g.known.insert(hash.to_owned(), hit);
                hit
            }
        };
        if hit {
            g.hit(at, id);
        } else {
            g.work(at);
        }
    });
}

fn gaps_line(s: &Sum, frames: f64) -> String {
    let per = |n: u64| n as f64 / frames;
    let b = &s.between;
    format!(
        "ray-hit shading per frame: {:.1} dispatches in {:.1} host lists; next to each other {:.1} times with no barrier \
         between and {:.1} times with some: {:.1} calls ({:.1} of them our own waits) of {:.1} barriers from unordered \
         access to unordered access, {:.1} other global ones, {:.1} of textures; {:.1} times with other work between",
        per(s.hits),
        per(s.lists),
        per(s.bare),
        per(s.waited),
        per(b.calls),
        per(b.own),
        per(b.unordered),
        per(b.other),
        per(b.textures),
        per(s.apart),
    )
}

const BAKES: [&str; 2] = ["0560ac646b358460", "c381deaed1adb29e"];

pub(crate) fn bake(hash: &str) -> Option<usize> {
    BAKES.iter().position(|b| *b == hash)
}

const MOST: u64 = 4096;

#[derive(Default)]
pub(crate) struct Digest {
    hash: blake3::Hasher,
    unread: bool,
}

impl Digest {
    pub(crate) fn words(&mut self, words: &[u32]) {
        self.hash.update(&(words.len() as u64).to_le_bytes());
        for w in words {
            self.hash.update(&w.to_le_bytes());
        }
    }

    pub(crate) fn memory(&mut self, view: Option<(u64, u64)>) {
        let Some((address, len)) = view.filter(|v| v.0 != 0) else {
            self.unread = true;
            return;
        };
        let mut bytes = vec![0u8; len.min(MOST) as usize];
        if !crate::host::read_into(address as *const u8, &mut bytes) {
            self.unread = true;
            return;
        }
        self.hash.update(&len.to_le_bytes());
        self.hash.update(&bytes);
    }

    pub(crate) fn done(self) -> Option<[u8; 32]> {
        (!self.unread).then(|| *self.hash.finalize().as_bytes())
    }
}

type Inputs = [Option<[u8; 32]>; 3];

#[derive(Default)]
struct Bake {
    last: Option<(Inputs, Vec<usize>)>,
    runs: u64,
    same: [u64; 3],
    unread: [u64; 3],
    target: u64,
    all: u64,
    others: u64,
}

impl Bake {
    fn ran(&mut self, inputs: Inputs, targets: Vec<usize>) {
        self.runs += 1;
        for (n, input) in self.unread.iter_mut().zip(&inputs) {
            *n += u64::from(input.is_none());
        }
        if let Some((last, at)) = &self.last {
            let same: [bool; 3] = std::array::from_fn(|i| inputs[i].is_some() && inputs[i] == last[i]);
            for (n, same) in self.same.iter_mut().zip(same) {
                *n += u64::from(same);
            }
            let target = !targets.is_empty() && *at == targets;
            self.target += u64::from(target);
            self.all += u64::from(target && same == [true; 3]);
        }
        self.last = Some((inputs, targets));
    }

    fn named(&mut self, targets: &[usize]) {
        if self.last.as_ref().is_some_and(|(_, at)| at.iter().any(|t| targets.contains(t))) {
            self.others += 1;
        }
    }

    fn said(&mut self, name: &str, frames: f64) -> Option<String> {
        let now = std::mem::take(self);
        self.last = now.last;
        if now.runs == 0 {
            return None;
        }
        let part = |n: u64| 100.0 * n as f64 / now.runs as f64;
        Some(format!(
            "{name} {:.2} dispatches a frame, as the time before: constants {:.0}%, constant buffers {:.0}%, other \
             buffers {:.0}%, target {:.0}%, all of them {:.0}%; not readable, so never counted as the same: constant \
             buffers {:.0}%, other buffers and textures {:.0}%; its target named by {:.2} other dispatches a frame",
            now.runs as f64 / frames,
            part(now.same[0]),
            part(now.same[1]),
            part(now.same[2]),
            part(now.target),
            part(now.all),
            part(now.unread[1]),
            part(now.unread[2]),
            now.others as f64 / frames,
        ))
    }
}

static BAKED: Mutex<[Option<Bake>; 2]> = Mutex::new([None, None]);
static TARGETS: AtomicBool = AtomicBool::new(false);

pub(crate) fn has_targets() -> bool {
    TARGETS.load(Relaxed)
}

pub(crate) fn baked(which: usize, inputs: Inputs, targets: Vec<usize>) {
    let mut bakes = locked(&BAKED);
    if let Some(other) = &mut bakes[1 - which] {
        other.named(&targets);
    }
    bakes[which].get_or_insert_with(Bake::default).ran(inputs, targets);
    TARGETS.store(true, Relaxed);
}

pub(crate) fn wrote(targets: &[usize]) {
    if targets.is_empty() {
        return;
    }
    for bake in locked(&BAKED).iter_mut().flatten() {
        bake.named(targets);
    }
}

const FULL: u32 = 0;

fn rate_name(rate: u32) -> String {
    match rate {
        0 => "1x1".to_owned(),
        1 => "1x2".to_owned(),
        4 => "2x1".to_owned(),
        5 => "2x2".to_owned(),
        6 => "2x4".to_owned(),
        9 => "4x2".to_owned(),
        10 => "4x4".to_owned(),
        _ => format!("{rate:#x}"),
    }
}

#[derive(Default)]
struct Rates {
    lists: HashMap<usize, (u32, Option<String>)>,
    calls: HashMap<u32, u64>,
    coarse: HashMap<(String, u32), u64>,
}

impl Rates {
    fn count(&mut self, list: usize) {
        if let Some((rate, Some(name))) = self.lists.get(&list)
            && *rate != FULL
        {
            *self.coarse.entry((name.clone(), *rate)).or_default() += 1;
        }
    }

    fn reset(&mut self, list: usize, pipeline: Option<String>) {
        self.lists.insert(list, (FULL, pipeline));
    }

    fn pipeline(&mut self, list: usize, name: Option<String>) {
        self.lists.entry(list).or_default().1 = name;
        self.count(list);
    }

    fn rate(&mut self, list: usize, rate: u32) {
        *self.calls.entry(rate).or_default() += 1;
        let before = std::mem::replace(&mut self.lists.entry(list).or_default().0, rate);
        if before != rate {
            self.count(list);
        }
    }

    fn said(&mut self, frames: f64) -> Option<String> {
        let mut calls: Vec<_> = std::mem::take(&mut self.calls).into_iter().collect();
        let mut coarse: Vec<_> = std::mem::take(&mut self.coarse).into_iter().collect();
        if calls.is_empty() {
            return None;
        }
        calls.sort_unstable();
        coarse.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let calls: Vec<String> =
            calls.iter().map(|(rate, n)| format!("{} {:.1}", rate_name(*rate), *n as f64 / frames)).collect();
        let most: Vec<String> = coarse
            .iter()
            .take(24)
            .map(|((name, rate), n)| format!("{name} at {} {:.1}", rate_name(*rate), *n as f64 / frames))
            .collect();
        Some(format!(
            "calls per frame by rate: {}; pipelines set under a coarser one, per frame ({} of them, most first): {}",
            calls.join(", "),
            coarse.len(),
            if most.is_empty() { "none".to_owned() } else { most.join("; ") },
        ))
    }
}

static RATES: Mutex<Option<Rates>> = Mutex::new(None);

fn rates(f: impl FnOnce(&mut Rates)) {
    f(locked(&RATES).get_or_insert_with(Rates::default));
}

fn name_of(pipeline: This) -> Option<String> {
    crate::pipeline::peek_host_pipeline(pipeline).map(|p| p.name.clone())
}

pub(crate) fn rate_reset(list: usize, pipeline: This) {
    let name = name_of(pipeline);
    rates(|r| r.reset(list, name));
}

pub(crate) fn pipeline_set(list: usize, pipeline: This) {
    let name = name_of(pipeline);
    rates(|r| r.pipeline(list, name));
}

pub(crate) fn rate_set(list: usize, rate: u32) {
    rates(|r| r.rate(list, rate));
}

pub(crate) fn line(frames: f64) {
    let frames = frames.max(1.0);
    let sum = locked(&GAPS).as_mut().map(|g| std::mem::take(&mut g.sum)).unwrap_or_default();
    tracing::info!("{}", gaps_line(&sum, frames));
    let bakes: Vec<String> = locked(&BAKED)
        .iter_mut()
        .zip(BAKES)
        .filter_map(|(b, name)| b.as_mut()?.said(name, frames))
        .collect();
    tracing::info!("table bakes: {}", if bakes.is_empty() { "none ran".to_owned() } else { bakes.join("; ") });
    let said = locked(&RATES).as_mut().and_then(|r| r.said(frames));
    tracing::info!("the title's shading rates: {}", said.as_deref().unwrap_or("none asked for"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barriers_count_only_between_two_hits_of_one_recording() {
        let mut g = Gaps::default();
        g.barrier(1, 1, 0, 0);
        g.hit(1, 10);
        g.hit(1, 10);
        g.barrier(1, 1, 0, 2);
        g.own(1);
        g.barrier(1, 0, 1, 0);
        g.barrier(2, 5, 5, 5);
        g.hit(1, 10);
        g.barrier(1, 1, 0, 0);
        g.work(1);
        g.hit(1, 10);
        g.barrier(1, 1, 0, 0);
        g.hit(1, 11);
        let between = Between { calls: 2, own: 1, unordered: 1, other: 1, textures: 2, work: false };
        assert_eq!(g.sum, Sum { hits: 5, lists: 2, apart: 1, bare: 1, waited: 1, between });
    }

    #[test]
    fn the_ray_hit_programs_are_known_by_name() {
        assert!(shades_hits("CS_RaytracingResolve_a56bfb9c_Wrapped"));
        for other in ["CS_DummyResolve_0123abcd_Wrapped", "CS_TemporalResolve1_Alpha", "PS_CS_RaytracingResolve"] {
            assert!(!shades_hits(other), "{other}");
        }
    }

    #[test]
    fn a_bake_repeats_only_with_every_input_and_the_target() {
        let input = |n: u8| Some([n; 32]);
        let mut b = Bake::default();
        b.ran([input(1), input(2), input(3)], vec![7]);
        b.ran([input(1), input(2), input(3)], vec![7]);
        b.ran([input(1), input(4), input(3)], vec![7]);
        b.ran([input(1), input(4), input(3)], vec![8]);
        b.ran([input(1), input(4), None], vec![8]);
        b.ran([input(1), input(4), None], vec![8]);
        assert_eq!((b.runs, b.same, b.target, b.all), (6, [5, 4, 3], 4, 1));
        assert_eq!(b.unread, [0, 0, 2]);
        b.named(&[7]);
        b.named(&[3, 8]);
        assert_eq!(b.others, 1);
        assert!(b.said("a", 2.0).is_some_and(|s| s.starts_with("a 3.00 dispatches a frame")));
        assert!(b.runs == 0 && b.last.is_some());
        assert_eq!(b.said("a", 2.0), None);
    }

    #[test]
    fn the_bakes_are_two_programs() {
        assert_eq!(bake("0560ac646b358460"), Some(0));
        assert_eq!(bake("c381deaed1adb29e"), Some(1));
        assert_eq!(bake("214cae4f6e1ef745"), None);
    }

    #[test]
    fn a_digest_follows_the_bytes_and_not_the_address() {
        let done = |view| {
            let mut d = Digest::default();
            d.memory(view);
            d.done()
        };
        let (a, b, c) = ([5u8; 64], [5u8; 64], [6u8; 64]);
        let view = |bytes: &[u8; 64]| Some((bytes.as_ptr() as u64, 64));
        assert!(done(view(&a)).is_some());
        assert_eq!(done(view(&a)), done(view(&b)));
        assert_ne!(done(view(&a)), done(view(&c)));
        assert_eq!(done(None), None);
    }

    #[test]
    fn coarse_rates_are_counted_by_the_pipelines_set_under_them() {
        let mut r = Rates::default();
        let name = |n: &str| Some(n.to_owned());
        r.reset(1, None);
        r.pipeline(1, name("a"));
        r.rate(1, 5);
        r.pipeline(1, name("b"));
        r.rate(1, 5);
        r.rate(1, 0);
        r.pipeline(1, name("c"));
        r.rate(1, 5);
        r.reset(1, name("d"));
        r.pipeline(1, name("e"));
        let coarse = |n: &str| r.coarse.get(&(n.to_owned(), 5)).copied();
        assert_eq!(["a", "b", "c", "d", "e"].map(coarse), [Some(1), Some(1), Some(1), None, None]);
        assert_eq!((r.calls[&5], r.calls[&0]), (3, 1));
        assert!(r.said(1.0).is_some_and(|s| s.contains("2x2 3.0") && s.contains("a at 2x2 1.0")));
        assert_eq!(r.said(1.0), None);
    }
}
