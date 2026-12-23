use crate::gfx10::{Encoding, Instruction};
use crate::ir::{EXEC, Inst, Program, Reg};

mod plan;
pub(crate) use plan::note;

pub fn substituted(c: &crate::Container, native: &crate::NativeProgram, p: &Program) -> Option<Program> {
    if !host_ray_queries() || !listed(super::by_hash::hash(c)) {
        return None;
    }
    plan::substituted(c, native, p)
}

static HOST_RAY_QUERIES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_host_ray_queries(on: bool) {
    HOST_RAY_QUERIES.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn software_rt_asked(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let text = value.to_string_lossy().trim().to_ascii_lowercase();
    !matches!(text.as_str(), "" | "0" | "off" | "false" | "no")
}

pub fn host_ray_queries() -> bool {
    static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let forced = *FORCED.get_or_init(|| software_rt_asked(std::env::var_os("LEILA_SOFTWARE_RT").as_deref()));
    host_ray_queries_for(forced, HOST_RAY_QUERIES.load(std::sync::atomic::Ordering::Relaxed))
}

fn host_ray_queries_for(forced: bool, host: bool) -> bool {
    !forced && host
}

pub fn no_hit() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_NO_HIT.with(|c| c.get()) {
        return on;
    }
    static ON: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    let asked = *ON.get_or_init(|| {
        match std::env::var("LEILA_RT_NO_HIT").ok().as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("1" | "on" | "true" | "yes") => Some(true),
            Some("" | "0" | "off" | "false" | "no") => Some(false),
            _ => None,
        }
    });
    no_hit_choice(asked, super::host_ray_queries())
}

fn no_hit_choice(asked: Option<bool>, host_has_ray_queries: bool) -> bool {
    asked.unwrap_or(!host_has_ray_queries)
}

#[cfg(test)]
thread_local! {
    pub(in crate::emit) static TEST_NO_HIT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(in crate::emit) fn with_no_hit<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_NO_HIT.with(|c| c.set(self.0));
        }
    }
    let _guard = Reset(TEST_NO_HIT.replace(Some(on)));
    f()
}

#[cfg(test)]
pub(crate) fn test_inst(kind: Kind, site: u32, spare: u8, fields: u8, offset: usize, wave64: bool) -> Inst {
    Synthetic { kind, site, spare, fields }.inst(offset, wave64)
}

#[cfg(test)]
mod no_hit_tests {
    use super::no_hit_choice;

    #[test]
    fn no_hit_defaults_on_only_without_a_ray_query_host() {
        assert!(no_hit_choice(None, false));
        assert!(!no_hit_choice(None, true));
        assert!(no_hit_choice(Some(true), true));
        assert!(!no_hit_choice(Some(false), false));
    }
}

pub fn counted() -> bool {
    cfg!(feature = "diagnostics")
}

const FORCE_OPAQUE: u32 = 0x1;
const FORCE_NON_OPAQUE: u32 = 0x2;
const ACCEPT_FIRST_HIT_AND_END_SEARCH: u32 = 0x4;
const CULL_BACK_FACING_TRIANGLES: u32 = 0x10;
const CULL_FRONT_FACING_TRIANGLES: u32 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Meaning {
    Hit,
    Instance,
    Zero,
    CommittedTOrEntry,
    T,
    HitKind,
    BaryI,
    BaryJ,
}

impl Meaning {
    fn reads_entry(self) -> bool {
        matches!(self, Meaning::CommittedTOrEntry | Meaning::HitKind | Meaning::BaryI | Meaning::BaryJ)
    }

    fn pointer(self) -> bool {
        matches!(self, Meaning::Hit | Meaning::Instance)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    InstanceId,
    Contribution,
    Base,
    InstanceIndex,
    Geometry,
    Primitive,
}

pub(crate) const FIELD_REGS: u8 = 5;

impl Field {
    pub(crate) fn slot(self) -> Option<u8> {
        match self {
            Field::InstanceId => Some(0),
            Field::Contribution => Some(1),
            Field::InstanceIndex => Some(2),
            Field::Geometry => Some(3),
            Field::Primitive => Some(4),
            Field::Base => None,
        }
    }

    fn unknown(self) -> u32 {
        match self {
            Field::InstanceId | Field::Contribution => 0xFF00_0000,
            Field::Geometry => 1,
            _ => 0,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Body {
    pub c: usize,
    pub j: usize,
    pub decision: u8,
    pub commit: Commit,
    pub candidates: &'static [(u8, Meaning)],
    pub loads: &'static [(usize, Field)],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Commit {
    Eq(u32),
    Ne(u32),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Tmin {
    Const(f32),
    Reg { reg: u8, test: usize },
}

#[derive(Debug)]
pub(crate) struct Site {
    pub entry: usize,
    pub exit: usize,
    pub test: usize,
    pub bottom: Option<usize>,
    pub ray: [u8; 7],
    pub view: usize,
    pub roots: &'static [usize],
    pub flags: u32,
    pub mask: u32,
    pub tmin: Tmin,
    pub outputs: &'static [(u8, Meaning)],
    pub loads: &'static [(usize, Field)],
    pub body: Option<Body>,
    pub pair: Option<usize>,
}

impl Site {
    fn output(&self, r: Reg) -> bool {
        self.meaning(r).is_some()
    }

    fn meaning(&self, r: Reg) -> Option<Meaning> {
        match r {
            Reg::V(v) => self.outputs.iter().find(|o| o.0 == v).map(|o| o.1),
            _ => None,
        }
    }

    fn candidate(&self, r: Reg) -> bool {
        match (r, &self.body) {
            (Reg::V(v), Some(body)) => body.candidates.iter().any(|c| c.0 == v),
            _ => false,
        }
    }

    fn ray_inputs(&self) -> Vec<Reg> {
        let mut regs: Vec<Reg> = self.ray.iter().map(|&r| Reg::V(r)).collect();
        if let Tmin::Reg { reg, .. } = self.tmin {
            regs.push(Reg::V(reg));
        }
        dedup(regs)
    }

    fn entry_outputs(&self) -> Vec<Reg> {
        self.outputs.iter().filter(|o| o.1.reads_entry()).map(|o| Reg::V(o.0)).collect()
    }

    pub(crate) fn needs_t(&self) -> bool {
        self.outputs.iter().any(|o| o.1 == Meaning::CommittedTOrEntry)
    }

    fn inputs(&self) -> Vec<Reg> {
        dedup(self.ray_inputs().into_iter().chain(self.entry_outputs()).collect())
    }
}

fn dedup(regs: Vec<Reg>) -> Vec<Reg> {
    let mut out: Vec<Reg> = Vec::with_capacity(regs.len());
    for r in regs {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

struct Entry {
    hash: u64,
    sites: &'static [Site],
}

const TABLE: &[Entry] = include!("sites/table.rs");

pub const PROGRAMS: usize = TABLE.len();

pub const RTAS_VIEWS: u8 = 4;
pub const SLOT_RTAS: u8 = 248;
pub const SLOT_RT_COUNTS: u8 = 252;
pub const RT_COUNTS: u32 = 4 * 64;
pub(crate) const SPARES: u8 = 16;
pub const SAMPLES_AT: u32 = RT_COUNTS + 4;
pub const SAMPLE_SITES: u32 = 16;
pub const SAMPLE_DWORDS: u32 = 16;
pub const SAMPLES_KEPT: u32 = 16;
pub const SITE_SAMPLES: u32 = 1 + SAMPLES_KEPT * SAMPLE_DWORDS;
pub const SAMPLES: u32 = SAMPLE_SITES * SITE_SAMPLES;
pub const USER_RTAS: u32 = 0x105;

pub fn counter_site(n: usize) -> Option<(u64, usize, usize, usize)> {
    TABLE
        .iter()
        .flat_map(|e| e.sites.iter().enumerate().map(move |(k, s)| (e.hash, k, e.sites.len(), s.entry)))
        .nth(n)
}

pub fn has_body(n: usize) -> bool {
    site(n as u32).is_some_and(|s| s.body.is_some())
}

pub fn sites_listed() -> usize {
    TABLE.iter().map(|e| e.sites.len()).sum()
}

pub fn listed(hash: u64) -> bool {
    TABLE.iter().any(|e| e.hash == hash)
}

pub fn has_bodies(hash: u64) -> bool {
    TABLE.iter().any(|e| e.hash == hash && e.sites.iter().any(|s| s.body.is_some()))
}

pub fn program(hash: u64) -> Option<usize> {
    TABLE.iter().position(|e| e.hash == hash)
}

pub fn program_hash(k: usize) -> Option<u64> {
    TABLE.get(k).map(|e| e.hash)
}

pub(crate) fn site(n: u32) -> Option<&'static Site> {
    TABLE.iter().flat_map(|e| e.sites.iter()).nth(n as usize)
}

pub fn view_slot(n: u32) -> Option<u32> {
    let mut first = 0;
    for e in TABLE {
        let len = e.sites.len() as u32;
        if n < first + len {
            let views = program_views(e.sites);
            return views.iter().position(|&v| v == e.sites[(n - first) as usize].view).map(|k| k as u32);
        }
        first += len;
    }
    None
}

fn program_views(sites: &[Site]) -> Vec<usize> {
    let mut views: Vec<usize> = Vec::new();
    for s in sites {
        if !views.contains(&s.view) {
            views.push(s.view);
        }
    }
    views
}

pub fn is_rtas_slot(slot: u8) -> bool {
    (SLOT_RTAS..SLOT_RTAS + RTAS_VIEWS).contains(&slot)
}

fn first_ordinal(hash: u64) -> u32 {
    TABLE.iter().take_while(|e| e.hash != hash).map(|e| e.sites.len() as u32).sum()
}

pub(super) fn feed(hash: u64, f: &mut super::by_hash::Feed) -> bool {
    if !host_ray_queries() {
        return false;
    }
    let Some(Entry { hash: _, sites }) = TABLE.iter().find(|e| e.hash == hash) else {
        return false;
    };
    f.u64(7);
    f.list(sites, feed_site);
    if counted() {
        f.u32(first_ordinal(hash));
    }
    true
}

#[cfg(test)]
pub(super) fn first_table_hash() -> u64 {
    TABLE[0].hash
}

#[cfg(test)]
pub(super) fn table_hashes() -> Vec<u64> {
    TABLE.iter().map(|e| e.hash).collect()
}

fn feed_site(f: &mut super::by_hash::Feed, s: &Site) {
    let Site { entry, exit, test, bottom, ray, view, roots, flags, mask, tmin, outputs, loads, body, pair } = s;
    let at = |f: &mut super::by_hash::Feed, at: &Option<usize>| match at {
        None => f.u64(0),
        Some(at) => {
            f.u64(1);
            f.usize(*at);
        }
    };
    let meaning = |m: Meaning| match m {
        Meaning::Hit => 0,
        Meaning::Instance => 1,
        Meaning::Zero => 2,
        Meaning::CommittedTOrEntry => 3,
        Meaning::T => 4,
        Meaning::HitKind => 5,
        Meaning::BaryI => 6,
        Meaning::BaryJ => 7,
    };
    let field = |x: Field| match x {
        Field::InstanceId => 0,
        Field::Contribution => 1,
        Field::Base => 2,
        Field::InstanceIndex => 3,
        Field::Geometry => 4,
        Field::Primitive => 5,
    };
    f.usize(*entry);
    f.usize(*exit);
    f.usize(*test);
    at(f, bottom);
    f.list(ray, |f, &r| f.u8(r));
    f.usize(*view);
    f.list(roots, |f, &r| f.usize(r));
    f.u32(*flags);
    f.u32(*mask);
    match *tmin {
        Tmin::Const(t) => {
            f.u64(0);
            f.u32(t.to_bits());
        }
        Tmin::Reg { reg, test } => {
            f.u64(1);
            f.u8(reg);
            f.usize(test);
        }
    }
    f.list(outputs, |f, &(r, m)| {
        f.u8(r);
        f.u64(meaning(m));
    });
    f.list(loads, |f, &(at, x)| {
        f.usize(at);
        f.u64(field(x));
    });
    match body {
        None => f.u64(0),
        Some(Body { c, j, decision, commit, candidates, loads }) => {
            f.u64(1);
            f.usize(*c);
            f.usize(*j);
            f.u8(*decision);
            match *commit {
                Commit::Eq(v) => {
                    f.u64(0);
                    f.u32(v);
                }
                Commit::Ne(v) => {
                    f.u64(1);
                    f.u32(v);
                }
            }
            f.list(candidates, |f, &(r, m)| {
                f.u8(r);
                f.u64(meaning(m));
            });
            f.list(loads, |f, &(at, x)| {
                f.usize(at);
                f.u64(field(x));
            });
        }
    }
    at(f, pair);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Query,
    Init,
    Trace,
    Proceed,
    Candidate,
    Commit,
    Committed,
}

const VNOP: u32 = 0x7E00_0000;
const MARK: u32 = 0x5254_4851;

pub(crate) const PROCEED: u8 = 0;
pub(crate) const CANDIDATE_FIELDS: u8 = 1;
pub(crate) const COMMITTED_FIELDS: u8 = CANDIDATE_FIELDS + FIELD_REGS;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Synthetic {
    pub kind: Kind,
    pub site: u32,
    pub spare: u8,
    pub fields: u8,
}

const KINDS: [Kind; 7] = [
    Kind::Query,
    Kind::Init,
    Kind::Trace,
    Kind::Proceed,
    Kind::Candidate,
    Kind::Commit,
    Kind::Committed,
];

impl Synthetic {
    pub(crate) fn of(inst: &Instruction) -> Option<Synthetic> {
        let w = &inst.words;
        if w.len() != 6 || w[0] != VNOP || w[1] != MARK {
            return None;
        }
        let kind = *KINDS.get(w[2] as usize)?;
        Some(Synthetic { kind, site: w[3], spare: w[4] as u8, fields: w[5] as u8 })
    }

    fn machine(self, offset: usize) -> Instruction {
        let kind = KINDS.iter().position(|&k| k == self.kind).expect("listed") as u32;
        Instruction {
            offset,
            encoding: Encoding::Vop1,
            opcode: 0,
            words: crate::gfx10::Words::from([VNOP, MARK, kind, self.site, u32::from(self.spare), u32::from(self.fields)]),
        }
    }

    pub(crate) fn proceed(self) -> Reg {
        Reg::V(self.spare + PROCEED)
    }

    pub(crate) fn candidate_fields(self) -> Vec<Reg> {
        (0..FIELD_REGS).map(|k| Reg::V(self.spare + CANDIDATE_FIELDS + k)).collect()
    }

    pub(crate) fn committed_fields(self) -> Vec<Reg> {
        (0..FIELD_REGS).map(|k| Reg::V(self.fields + k)).collect()
    }

    fn spares(self) -> Vec<Reg> {
        (0..SPARES).map(|k| Reg::V(self.spare + k)).collect()
    }

    pub(crate) fn effects(self, lanes: u8) -> (Vec<Reg>, Vec<Reg>) {
        let Some(site) = site(self.site) else { return (Vec::new(), Vec::new()) };
        let outputs: Vec<Reg> = site.outputs.iter().map(|o| Reg::V(o.0)).collect();
        let spares = self.spares();
        let candidates: Vec<Reg> = site
            .body
            .iter()
            .flat_map(|b| b.candidates.iter().map(|c| Reg::V(c.0)))
            .chain(self.candidate_fields())
            .collect();
        let committed: Vec<Reg> = outputs.iter().copied().chain(self.committed_fields()).collect();
        let reads_and = |w: &[Reg]| -> Vec<Reg> { self.operand_reads(lanes).into_iter().chain(w.iter().copied()).collect() };
        let (reads, writes) = match self.kind {
            Kind::Query => (self.operand_reads(lanes).into_iter().chain(outputs.clone()).collect(), outputs),
            Kind::Init => (Vec::new(), spares),
            Kind::Trace | Kind::Commit => (self.operand_reads(lanes), Vec::new()),
            Kind::Proceed => (reads_and(&[self.proceed()]), vec![self.proceed()]),
            Kind::Candidate => (reads_and(&candidates), candidates),
            Kind::Committed => (reads_and(&committed), committed),
        };
        (dedup(reads), writes)
    }

    pub(crate) fn operand_reads(self, lanes: u8) -> Vec<Reg> {
        let Some(site) = site(self.site) else { return Vec::new() };
        let exec = (0..lanes).map(|i| Reg::S(EXEC + i));
        match self.kind {
            Kind::Query => dedup(site.inputs().into_iter().chain(exec).collect()),
            Kind::Init => Vec::new(),
            Kind::Trace => dedup(site.ray_inputs().into_iter().chain(exec).collect()),
            Kind::Proceed | Kind::Candidate => exec.collect(),
            Kind::Commit => {
                let decision = site.body.as_ref().map(|b| Reg::V(b.decision));
                dedup(decision.into_iter().chain(exec).collect())
            }
            Kind::Committed => dedup(site.entry_outputs().into_iter().chain(exec).collect()),
        }
    }

    fn inst(self, offset: usize, wave64: bool) -> Inst {
        let machine = self.machine(offset);
        let fields = machine.fields(wave64);
        let (reads, writes) = self.effects(1 + u8::from(wave64));
        Inst {
            machine,
            fields,
            reads: reads.into_iter().map(|r| (r, crate::ir::NONE)).collect(),
            writes: writes.into_iter().map(|r| (r, crate::ir::NONE)).collect(),
        }
    }
}

#[cfg(test)]
mod software_rt_tests {
    use super::{host_ray_queries_for, software_rt_asked};
    use std::ffi::OsStr;

    #[test]
    fn the_switch_words_read_like_the_switch_helper() {
        for off in [None, Some(""), Some("0"), Some("off"), Some(" OFF "), Some("false"), Some("no")] {
            assert!(!software_rt_asked(off.map(OsStr::new)), "{off:?}");
        }
        for on in ["1", "on", "TRUE", "yes", "2", "something"] {
            assert!(software_rt_asked(Some(OsStr::new(on))), "{on}");
        }
    }

    #[test]
    fn forced_software_rt_turns_host_ray_queries_off() {
        assert!(!host_ray_queries_for(true, true));
        assert!(!host_ray_queries_for(true, false));
        assert!(host_ray_queries_for(false, true));
        assert!(!host_ray_queries_for(false, false));
    }
}
