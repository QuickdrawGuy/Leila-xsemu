use std::hash::{Hash, Hasher};

mod guarded_facts;
mod licm;
mod place;
pub(crate) mod profiles;
mod range;
mod uniform;
mod wave_gates;
mod wide;
mod shift_wide;
mod select_trees;
mod waterfall;

use super::{
    Attr, Bin, Cast, Const, Func, FxHashMap, FxHasher, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::lower::host_max_wave;
use crate::emit::shader::{ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES};

pub const DEAD: u32 = 1;
pub const FOLD: u32 = 2;
pub const REUSE: u32 = 4;
pub const FACTS: u32 = 8;
pub const LOADS: u32 = 16;
pub const FIXED: u32 = 64;
pub const FIRST: u32 = 32;
pub const MASKED_SELECT: u32 = 1024;
pub const HOIST: u32 = 128;
pub const GUARDED: u32 = 512;
pub const UNIFORM: u32 = 2048;
pub const WIDE: u32 = 4096;
pub const LICM: u32 = 8192;
pub const RANGE: u32 = 16384;
pub const PAIR_RETRY: u32 = 32768;
pub const PARTIAL_WAVE_TAIL: u32 = 1 << 17;
pub const VOP3_ACC: u32 = 65536;
pub const WAVE_GATES: u32 = 1 << 18;
pub const DOM_LOADS: u32 = 1 << 20;
pub const CBUF_ROWS: u32 = 1 << 21;
pub const BARRIERS: u32 = 1 << 22;
pub const SINK_INPUTS: u32 = 1 << 23;
pub const LOCAL_WAVE_BODY: u32 = 1 << 19;
pub const PLACE: u32 = 1 << 24;
pub const SHIFT_WIDE: u32 = 1 << 25;
pub const WATERFALL: u32 = 1 << 26;
pub const REGISTER_WATERFALL: u32 = 1 << 27;
pub const ROW_BASE: u32 = 1 << 28;
pub const TABLE_WIDE: u32 = 1 << 29;
pub const REVERSE_WIDE: u32 = 1 << 30;
pub const MESH_ROWS: u32 = 1 << 31;
pub const MODULE: u32 = DEAD
    | FOLD
    | REUSE
    | FACTS
    | LOADS
    | FIXED
    | HOIST
    | GUARDED
    | MASKED_SELECT
    | UNIFORM
    | WIDE
    | LICM
    | RANGE
    | VOP3_ACC
    | WAVE_GATES
    | DOM_LOADS
    | CBUF_ROWS
    | BARRIERS
    | SINK_INPUTS
    | PLACE
    | SHIFT_WIDE
    | WATERFALL
    | REGISTER_WATERFALL
    | TABLE_WIDE
    | REVERSE_WIDE;
pub const DEFAULT: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIXED | FIRST;
pub const ALL: u32 = MODULE | ROW_BASE | MESH_ROWS | FIRST | PAIR_RETRY | PARTIAL_WAVE_TAIL | LOCAL_WAVE_BODY;

const UNIFORM_INDEX: u8 = 1;
const NON_UNIFORM_INDEX: u8 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub wave_ops: bool,
    pub rovs: bool,
    pub int64: bool,
    pub typed_uav_loads: bool,
    pub heap_views: bool,
    pub heap_samplers: bool,
    pub atomic64: bool,
    pub discard: bool,
    pub uav_writes: bool,
}

const EMPTY_SLOT: u32 = u32::MAX;

const ELIDE_SELECT_WALK_BUDGET_PER_INST: usize = 32;
const ELIDE_SELECT_MIN_BLOCK_BUDGET: usize = 64;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ElideSelectStats {
    changed: bool,
    walk_steps: usize,
    resolve_steps: usize,
    budget_exhausted_blocks: usize,
}

const SPAN_LUT_MAX_GAP: u32 = 16;

#[derive(Default)]
struct SpanLut {
    runs: Vec<(u32, u32, u32)>,
    lut: Vec<u32>,
}

impl SpanLut {
    fn build(&mut self, sorted_insts: &[(u32, u32)]) {
        self.runs.clear();
        self.lut.clear();
        let Some(&(first_id, first_li)) = sorted_insts.first() else {
            return;
        };
        let last_id = sorted_insts[sorted_insts.len() - 1].0;
        let total_span = (last_id - first_id) as usize + 1;
        if total_span <= (SPAN_LUT_MAX_GAP as usize).saturating_mul(sorted_insts.len()) {
            self.lut.resize(total_span, EMPTY_SLOT);
            for &(id, li) in sorted_insts {
                self.lut[(id - first_id) as usize] = li;
            }
            self.runs.push((first_id, last_id, 0));
            return;
        }
        let mut run_base = first_id;
        let mut run_end = first_id;
        let mut run_off = 0u32;
        self.lut.push(first_li);
        for &(id, li) in &sorted_insts[1..] {
            let gap = id - run_end;
            if gap <= SPAN_LUT_MAX_GAP {
                if gap > 1 {
                    self.lut.resize(self.lut.len() + (gap - 1) as usize, EMPTY_SLOT);
                }
                self.lut.push(li);
                run_end = id;
            } else {
                self.runs.push((run_base, run_end, run_off));
                run_base = id;
                run_end = id;
                run_off = self.lut.len() as u32;
                self.lut.push(li);
            }
        }
        self.runs.push((run_base, run_end, run_off));
    }

    #[inline(always)]
    fn get(&self, id: u32) -> Option<u32> {
        let runs = self.runs.as_slice();
        match runs {
            [] => None,
            &[(base, end, off)] => {
                let delta = id.wrapping_sub(base);
                if delta <= end - base {
                    let v = self.lut[(off + delta) as usize];
                    if v != EMPTY_SLOT {
                        return Some(v);
                    }
                }
                None
            }
            _ if runs.len() <= 4 => {
                for &(base, end, off) in runs {
                    if id < base {
                        return None;
                    }
                    if id <= end {
                        let v = self.lut[(off + (id - base)) as usize];
                        return (v != EMPTY_SLOT).then_some(v);
                    }
                }
                None
            }
            _ => {
                let idx = runs.partition_point(|&(base, ..)| base <= id);
                if idx == 0 {
                    return None;
                }
                let (base, end, off) = runs[idx - 1];
                if id <= end {
                    let v = self.lut[(off + (id - base)) as usize];
                    if v != EMPTY_SLOT {
                        return Some(v);
                    }
                }
                None
            }
        }
    }
}

#[derive(Default)]
struct ElideSelectScratch {
    reached: Vec<bool>,
    reach_stack: Vec<usize>,
    func_pure_kind: Vec<u8>,
    cand_blocks: Vec<(usize, u32, u32, u32, u32, u32, u32)>,
    sorted_insts: Vec<(u32, u32)>,
    span_lut: SpanLut,
    total_uses: Vec<u32>,
    all_sels: Vec<(u32, u32, u32)>,
    blk_cond_ids: Vec<u32>,
    blk_cond_order: Vec<(u32, u32)>,
    sel_range: Vec<(u32, u32)>,
    desc_pairs: Vec<(u32, u8, u32)>,
    desc_range: Vec<(u32, u32)>,
    in_valid: Vec<u32>,
    valid_cs: Vec<u32>,
    rem_gen: Vec<u32>,
    rem_val: Vec<u32>,
    masked_gen: Vec<u32>,
    replaced_in_blk: Vec<bool>,
    queue: Vec<u32>,
    modified_cands: Vec<usize>,
    repl_pairs: Vec<(u32, V)>,
    resolved: Vec<Option<V>>,
    resolve_mark: Vec<u32>,
    chain: Vec<u32>,
    resolved_by_local: Vec<Option<V>>,
}

#[derive(Debug)]
enum Lookup {
    Hit(V),
    Inserted(u64),
    Unkeyable,
}

#[derive(Default)]
struct InstSet {
    slots: Vec<(u64, u32)>,
    len: usize,
}

#[inline]
fn inst_key_hash(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<u64> {
    let inst = &insts[i as usize];
    let mut h = FxHasher::default();
    match &inst.op {
        Op::Bin(op, a, b) => {
            let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            h.add(0);
            h.add(u64::from(*op as u8));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Cast(op, v) => {
            h.add(1);
            h.add(u64::from(*op as u8));
            h.add(u64::from(inst.ty.0));
            v.hash(&mut h);
        }
        Op::Cmp(p, a, b) => {
            let (p, a, b) = canonical_cmp(*p, *a, *b);
            h.add(2);
            h.add(u64::from(p));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Select(c, t, f) => {
            h.add(3);
            c.hash(&mut h);
            t.hash(&mut h);
            f.hash(&mut h);
        }
        Op::Extract(a, n) => {
            h.add(4);
            a.hash(&mut h);
            h.add(u64::from(*n));
        }
        Op::Call(f, args) => {
            h.add(5);
            h.add(u64::from(*f));
            h.add(args.len() as u64);
            for a in args {
                a.hash(&mut h);
            }
        }
        Op::Gep(ty, p, idx) => {
            h.add(6);
            h.add(u64::from(ty.0));
            p.hash(&mut h);
            h.add(idx.len() as u64);
            for x in idx {
                x.hash(&mut h);
            }
        }
        Op::Load(p) => {
            h.add(7);
            p.hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

#[inline]
fn inst_key_eq(insts: &[Inst], types: &[TypeDef], a_idx: u32, b_idx: u32) -> bool {
    let ia = &insts[a_idx as usize];
    let ib = &insts[b_idx as usize];
    match (&ia.op, &ib.op) {
        (Op::Bin(op1, x1, y1), Op::Bin(op2, x2, y2)) => {
            if op1 != op2 {
                return false;
            }
            let c1 = matches!(op1, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ia.ty.0 as usize], TypeDef::Int(_));
            let c2 = matches!(op2, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[ib.ty.0 as usize], TypeDef::Int(_));
            let (x1, y1) = if c1 && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if c2 && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Cast(op1, v1), Op::Cast(op2, v2)) => op1 == op2 && ia.ty == ib.ty && v1 == v2,
        (Op::Cmp(p1, x1, y1), Op::Cmp(p2, x2, y2)) => {
            canonical_cmp(*p1, *x1, *y1) == canonical_cmp(*p2, *x2, *y2)
        }
        (Op::Select(c1, t1, f1), Op::Select(c2, t2, f2)) => c1 == c2 && t1 == t2 && f1 == f2,
        (Op::Extract(x1, n1), Op::Extract(x2, n2)) => x1 == x2 && n1 == n2,
        (Op::Call(f1, args1), Op::Call(f2, args2)) => f1 == f2 && args1 == args2,
        (Op::Gep(ty1, p1, idx1), Op::Gep(ty2, p2, idx2)) => {
            ty1 == ty2 && p1 == p2 && idx1 == idx2
        }
        (Op::Load(p1), Op::Load(p2)) => p1 == p2,
        _ => false,
    }
}

impl InstSet {
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mask = new_cap - 1;
        let mut next = vec![(0u64, EMPTY_SLOT); new_cap];
        for &(h, cur) in &self.slots {
            if cur == EMPTY_SLOT {
                continue;
            }
            let mut idx = (h as usize) & mask;
            while next[idx].1 != EMPTY_SLOT {
                idx = (idx + 1) & mask;
            }
            next[idx] = (h, cur);
        }
        self.slots = next;
    }

    fn get_or_insert(&mut self, insts: &[Inst], types: &[TypeDef], i: u32) -> Lookup {
        let Some(hash) = inst_key_hash(insts, types, i) else {
            return Lookup::Unkeyable;
        };
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut idx = (hash as usize) & mask;
            loop {
                let (h, cur) = self.slots[idx];
                if cur == EMPTY_SLOT {
                    if (self.len + 1) * 10 < self.slots.len() * 7 {
                        self.slots[idx] = (hash, i);
                        self.len += 1;
                        return Lookup::Inserted(hash);
                    }
                    break;
                }
                if h == hash && inst_key_eq(insts, types, cur, i) {
                    return Lookup::Hit(V::Inst(cur));
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].1 != EMPTY_SLOT {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (hash, i);
        self.len += 1;
        Lookup::Inserted(hash)
    }

    fn remove(&mut self, hash: u64, i: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let cur = self.slots[idx].1;
            debug_assert_ne!(cur, EMPTY_SLOT, "InstSet::remove of absent entry");
            if cur == EMPTY_SLOT {
                return;
            }
            if cur == i {
                break;
            }
            idx = (idx + 1) & mask;
        }
        let mut hole = idx;
        let mut next = (hole + 1) & mask;
        loop {
            let (h, cur) = self.slots[next];
            if cur == EMPTY_SLOT {
                break;
            }
            let ideal = (h as usize) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            let dist_next = next.wrapping_sub(ideal) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = (h, cur);
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = (0, EMPTY_SLOT);
        self.len -= 1;
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill((0, EMPTY_SLOT));
            self.len = 0;
        }
    }
}

struct FixedFuncs {
    buf_load: Vec<bool>,
    annotate: Option<u32>,
    binding: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DomLoadKey {
    region: usize,
    f: u32,
    args: Vec<V>,
}

#[derive(Clone, Copy)]
enum UsageCall {
    Other,
    Wave,
    Heap,
    Annotate,
    Discard,
    UavWrite,
    Atomic64,
    TypedLoad,
}

struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    preds: Vec<Vec<usize>>,
    idom: Vec<usize>,
}

pub(super) fn dominates(idom: &[usize], a: usize, mut b: usize) -> bool {
    if a >= idom.len() || b >= idom.len() || idom[a] == usize::MAX || idom[b] == usize::MAX {
        return false;
    }
    loop {
        if b == a {
            return true;
        }
        if b == 0 {
            return false;
        }
        let d = idom[b];
        if d == b || d == usize::MAX {
            return false;
        }
        b = d;
    }
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum HandleSig {
    Global(u32),
    Func(u32),
    Int(u32, u64),
    Const(u32),
    Inst(u32),
    Bin(u8, Ty, Box<HandleSig>, Box<HandleSig>),
    Cast(u8, Ty, Box<HandleSig>),
    Extract(Box<HandleSig>, u32),
    Call(u32, Vec<HandleSig>),
}

impl HandleSig {
    fn nodes(&self) -> usize {
        match self {
            Self::Bin(_, _, a, b) => 1 + a.nodes() + b.nodes(),
            Self::Cast(_, _, a) | Self::Extract(a, _) => 1 + a.nodes(),
            Self::Call(_, args) => 1 + args.iter().map(Self::nodes).sum::<usize>(),
            _ => 1,
        }
    }
}

fn canonical_cmp(p: u8, a: V, b: V) -> (u8, V, V) {
    match p {
        pred::EQ
        | pred::NE
        | pred::OEQ
        | pred::UEQ
        | pred::ONE
        | pred::UNE
        | pred::ORD
        | pred::UNO => {
            if b < a {
                (p, b, a)
            } else {
                (p, a, b)
            }
        }
        pred::IUGT => (pred::IULT, b, a),
        pred::IUGE => (pred::IULE, b, a),
        pred::SGT => (pred::SLT, b, a),
        pred::SGE => (pred::SLE, b, a),
        pred::OGT => (pred::OLT, b, a),
        pred::OGE => (pred::OLE, b, a),
        pred::UGT => (pred::ULT, b, a),
        pred::UGE => (pred::ULE, b, a),
        _ => (p, a, b),
    }
}

fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        pred::SLT => pred::SGE,
        _ => {
            debug_assert!(false, "unexpected icmp predicate {p}");
            pred::SGE
        }
    }
}

struct Facts {
    bits: Vec<u8>,
    bits_undo: Vec<u32>,
    compares: FxHashMap<(u8, V, V), bool>,
    compares_undo: Vec<(u8, V, V)>,
}

impl Facts {
    fn new(num_insts: usize) -> Self {
        Self {
            bits: vec![0; num_insts],
            bits_undo: Vec::new(),
            compares: FxHashMap::default(),
            compares_undo: Vec::new(),
        }
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    Pure,
    Reads,
    Lanes,
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

impl Module {
    fn size_query(&self, i: u32) -> bool {
        matches!(&self.insts[i as usize].op, Op::Call(f, _)
            if self.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or(&self.funcs[*f as usize].name).starts_with("getDimensions"))
    }

    pub(crate) fn optimise(&mut self, passes: u32) {
        self.optimise_with_cache(passes, true);
    }

    fn optimise_with_cache(&mut self, passes: u32, cache_dom_tree: bool) {
        let effects = (passes & (FOLD | REUSE | FACTS | LOADS | FIXED | DEAD | HOIST | GUARDED | DOM_LOADS | BARRIERS) != 0)
            .then(|| self.effects());
        let mut dead_clean = false;
        let mut masked_select_clean = false;
        let mut masked_select_scratch = ElideSelectScratch::default();
        if passes
            & (FOLD
                | REUSE
                | FACTS
                | LOADS
                | FIXED
                | HOIST
                | GUARDED
                | MASKED_SELECT
                | UNIFORM
                | LICM
                | RANGE
                | DOM_LOADS
                | CBUF_ROWS
                | BARRIERS)
            != 0
        {
            let effects = effects.as_deref();
            let merges = passes & (FOLD | REUSE | FACTS | LOADS | FIXED | DOM_LOADS) != 0;
            let mut tree: Option<Tree> = None;
            for _ in 0..4 {
                let mut changed = passes & HOIST != 0 && self.hoist_handles();
                let mut cfg_changed = false;
                if passes & LICM != 0 {
                    changed |= self.hoist_loop_integers();
                }
                if passes & BARRIERS != 0 {
                    let e = effects.expect("barrier passes need effects");
                    changed |= self.dedup_barriers(e);
                    changed |= self.narrow_barrier_modes(e);
                }
                if merges && !self.blocks.is_empty() {
                    let fresh;
                    let dom = if cache_dom_tree {
                        tree.get_or_insert_with(|| self.dominator_tree())
                    } else {
                        fresh = self.dominator_tree();
                        &fresh
                    };
                    changed |= self.merge(passes, effects.expect("merge needs effects"), dom);
                }
                if passes & CBUF_ROWS != 0 {
                    changed |= self.fuse_cbuffer_rows(true);
                }
                let mut reached = None;
                if passes & UNIFORM != 0 {
                    changed |= self.fold_uniform_first_lane();
                }
                if passes & RANGE != 0 {
                    changed |= self.simplify_ranges();
                }
                if passes & FOLD != 0 {
                    changed |= self.retype_float_phis();
                }
                if passes & GUARDED != 0 {
                    changed |= self.simplify_guarded_uses();
                }
                if passes & FOLD != 0 {
                    if self.select_trees {
                        changed |= self.simplify_select_trees();
                    }
                    let pruned = self.prune();
                    changed |= pruned;
                    cfg_changed |= pruned;
                    if crate::emit::lower::branch_on_plain_conditions() {
                        let swapped = self.branch_on_plain_conditions();
                        changed |= swapped;
                        cfg_changed |= swapped;
                    }
                    if changed {
                        dead_clean = false;
                        masked_select_clean = false;
                    }
                    if passes & DEAD != 0 && !dead_clean {
                        reached = Some(self.drop_dead_insts(effects.expect("dead code needs effects")));
                        dead_clean = true;
                    }
                    if passes & MASKED_SELECT != 0 && !masked_select_clean {
                        if self.elide_masked_selects_with_scratch(&mut masked_select_scratch, reached.as_deref()) {
                            changed = true;
                            dead_clean = false;
                            masked_select_clean = false;
                        } else {
                            masked_select_clean = true;
                        }
                    }
                    let simplified = self.simplify_cfg(reached);
                    if simplified {
                        dead_clean = false;
                        masked_select_clean = false;
                    }
                    changed |= simplified;
                    cfg_changed |= simplified;
                } else {
                    if changed {
                        dead_clean = false;
                        masked_select_clean = false;
                    }
                    if passes & MASKED_SELECT != 0 {
                        if passes & DEAD != 0 && !dead_clean {
                            reached = Some(self.drop_dead_insts(effects.expect("effects computed")));
                            dead_clean = true;
                        }
                        if !masked_select_clean {
                            if self.elide_masked_selects_with_scratch(&mut masked_select_scratch, reached.as_deref()) {
                                changed = true;
                                dead_clean = false;
                                masked_select_clean = false;
                            } else {
                                masked_select_clean = true;
                            }
                        }
                    }
                }
                if !cache_dom_tree || cfg_changed {
                    tree = None;
                }
                if !changed {
                    break;
                }
            }
        }
        if passes & PLACE != 0 && self.place_descriptors() {
            dead_clean = false;
        }
        if passes & WIDE != 0 && self.coalesce_raw_loads(&self.effects(), passes & TABLE_WIDE != 0) {
            dead_clean = false;
        }
        if passes & SHIFT_WIDE != 0 && self.coalesce_shifted_loads(&self.effects(), passes & REVERSE_WIDE != 0) {
            dead_clean = false;
        }
        if passes & SHIFT_WIDE != 0 && shift_wide::dom_wide_on() && self.widen_dominating_loads(&self.effects()) {
            dead_clean = false;
        }
        if passes & DEAD != 0 && passes & LOADS != 0 && !self.blocks.is_empty()
            && std::env::var_os("LEILA_SHADER_FORWARD").is_some_and(|v| v == "1")
            && !crate::emit::tuned::off(crate::emit::tuned::FORWARD)
        {
            let effects = effects.as_deref().expect("load effects");
            let late = passes & (REUSE | LOADS | FIXED | DOM_LOADS);
            let tree = self.dominator_tree();
            if self.merge(late, effects, &tree) {
                dead_clean = false;
            }
            if passes & WIDE != 0 && self.forward_lanes(effects, passes & TABLE_WIDE != 0) {
                self.merge(late, effects, &tree);
                dead_clean = false;
            }
        }
        if passes & DEAD != 0 {
            if !dead_clean {
                let effects = effects.as_deref().expect("effects computed");
                self.drop_dead_insts(effects);
            }
            self.drop_unused_functions();
            self.drop_unused_tables();
        }
        if passes & SINK_INPUTS != 0 {
            self.schedule_inputs();
        }
        if passes & DEAD != 0 && std::env::var_os("LEILA_SHADER_SCHEDULE").is_some_and(|v| v == "1") {
            if !crate::emit::tuned::off(crate::emit::tuned::SCHEDULE)
            {
            self.shorten_integer_lifetimes();
            }
        }
    }

    fn shorten_integer_lifetimes(&mut self) {
        let mut uses = vec![(usize::MAX, 0); self.insts.len()];
        let mut order = Vec::new();
        for block in &mut self.blocks {
            if block.body.len() < 8 {
                continue;
            }
            order.clear();
            for (pos, &id) in block.body.iter().enumerate() {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        let (first, last) = &mut uses[i as usize];
                        *first = (*first).min(pos);
                        *last = pos;
                    }
                });
            }
            let mut changed = false;
            for (pos, &id) in block.body.iter().enumerate() {
                let inst = &self.insts[id as usize];
                let first = uses[id as usize].0;
                let mut target = pos;
                if first != usize::MAX && first >= pos + 6
                    && matches!(self.types[inst.ty.0 as usize], TypeDef::Int(1 | 16 | 32))
                    && matches!(inst.op, Op::Bin(Bin::Add | Bin::Sub | Bin::Mul | Bin::And |
                        Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr, ..) | Op::Select(..))
                {
                    let mut fits = true;
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(i) = v {
                            fits &= uses[i as usize].1 >= first;
                        }
                    });
                    if fits {
                        target = first;
                        changed = true;
                    }
                }
                order.push((target, id));
            }
            for &id in &block.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        uses[i as usize] = (usize::MAX, 0);
                    }
                });
            }
            if changed {
                order.sort_by_key(|&(pos, _)| pos);
                block.body.clear();
                block.body.extend(order.iter().map(|&(_, id)| id));
            }
        }
    }

    fn lane_local_use(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name.starts_with("dx.op.storeOutput.") {
                    return true;
                }
                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                self.is_speculatable_pure_call(short, args)
            }
            _ => false,
        }
    }

    fn loop_depths(&self, tree: &Tree) -> Vec<u32> {
        let nb = self.blocks.len();
        let mut depth = vec![0u32; nb];
        let mut headers: Vec<(usize, Vec<usize>)> = Vec::new();
        for &h in &tree.order {
            for &p in &tree.preds[h] {
                if dominates(&tree.idom, h, p) {
                    match headers.iter_mut().find(|e| e.0 == h) {
                        Some(e) => e.1.push(p),
                        None => headers.push((h, vec![p])),
                    }
                }
            }
        }
        let mut in_loop = vec![false; nb];
        let mut work = Vec::new();
        for (h, tails) in headers {
            in_loop.fill(false);
            in_loop[h] = true;
            work.clear();
            for t in tails {
                if !in_loop[t] {
                    in_loop[t] = true;
                    work.push(t);
                }
            }
            while let Some(b) = work.pop() {
                for &p in &tree.preds[b] {
                    if p < nb && !in_loop[p] {
                        in_loop[p] = true;
                        work.push(p);
                    }
                }
            }
            for b in 0..nb {
                if in_loop[b] {
                    depth[b] += 1;
                }
            }
        }
        depth
    }

    fn sink_stage_inputs(&mut self, is_input: &[bool]) -> bool {
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut depth = vec![0usize; n];
        let mut stack = vec![0usize];
        while let Some(b) = stack.pop() {
            for &c in &tree.children[b] {
                depth[c] = depth[b] + 1;
                stack.push(c);
            }
        }
        let common = |mut a: usize, mut b: usize| {
            while depth[a] > depth[b] {
                a = tree.idom[a];
            }
            while depth[b] > depth[a] {
                b = tree.idom[b];
            }
            while a != b {
                a = tree.idom[a];
                b = tree.idom[b];
            }
            a
        };
        let loop_depth = self.loop_depths(&tree);
        let reached = |b: usize| b == 0 || tree.idom[b] != usize::MAX;
        let mut changed = false;
        for round in 0..2 {
            let ni = self.insts.len();
            let input_call = |m: &Self, v: V| {
                matches!(m.op_of(v), Some(Op::Call(f, _)) if is_input[*f as usize])
            };
            let movable = |m: &Self, id: u32| match &m.insts[id as usize].op {
                Op::Call(f, _) => round == 1 && is_input[*f as usize],
                Op::Cast(Cast::Bitcast | Cast::ZExt, V::Inst(src)) => {
                    round == 0 && input_call(m, V::Inst(*src))
                }
                _ => false,
            };
            let mut lca = vec![usize::MAX; ni];
            let mut pinned = vec![false; ni];
            let add_use = |lca: &mut [usize], v: V, at: usize| {
                if let V::Inst(u) = v {
                    let cur = lca[u as usize];
                    lca[u as usize] = if cur == usize::MAX { at } else { common(cur, at) };
                }
            };
            for &b in &tree.order {
                for &p in &self.blocks[b].phis {
                    if let Op::Phi(incoming) = &self.insts[p as usize].op {
                        for &(v, from) in incoming {
                            if reached(from) {
                                add_use(&mut lca, v, from);
                            } else if let V::Inst(u) = v {
                                pinned[u as usize] = true;
                            }
                        }
                    }
                }
                for &id in &self.blocks[b].body {
                    let local = self.lane_local_use(id);
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        add_use(&mut lca, v, b);
                        if !local && let V::Inst(u) = v {
                            pinned[u as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(v, _, _)) = self.blocks[b].term {
                    add_use(&mut lca, v, b);
                }
            }
            for (b, blk) in self.blocks.iter().enumerate() {
                if reached(b) {
                    continue;
                }
                for &id in blk.phis.iter().chain(&blk.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            pinned[u as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), ..)) = blk.term {
                    pinned[u as usize] = true;
                }
            }
            let mut moved = vec![false; ni];
            let mut prefix: Vec<Vec<u32>> = vec![Vec::new(); n];
            for &b in &tree.order {
                for &id in &self.blocks[b].body {
                    if pinned[id as usize] || lca[id as usize] == usize::MAX || !movable(self, id) {
                        continue;
                    }
                    let mut dst = lca[id as usize];
                    while dst != b && loop_depth[dst] > loop_depth[b] {
                        dst = tree.idom[dst];
                    }
                    if dst == b || !dominates(&tree.idom, b, dst) {
                        continue;
                    }
                    moved[id as usize] = true;
                    prefix[dst].push(id);
                }
            }
            if !moved.iter().any(|&m| m) {
                continue;
            }
            for blk in &mut self.blocks {
                blk.body.retain(|&i| !moved[i as usize]);
            }
            for (b, first) in prefix.into_iter().enumerate() {
                if first.is_empty() {
                    continue;
                }
                let body = std::mem::take(&mut self.blocks[b].body);
                self.blocks[b].body = first.into_iter().chain(body).collect();
            }
            changed = true;
        }
        changed
    }

    fn input_delayable(&self, is_input: &[bool], id: u32, depth: u8) -> bool {
        if depth == 0 {
            return false;
        }
        match &self.insts[id as usize].op {
            Op::Call(f, args) => {
                is_input[*f as usize] && args.iter().all(|v| matches!(*v, V::Const(_)))
            }
            Op::Cast(Cast::Bitcast | Cast::ZExt, V::Inst(src)) => {
                self.input_delayable(is_input, *src, depth - 1)
            }
            _ => false,
        }
    }

    fn emit_delayed_input(
        id: u32,
        insts: &[Inst],
        pending: &mut FxHashMap<u32, ()>,
        out: &mut Vec<u32>,
    ) {
        let mut stack = vec![(id, false)];
        while let Some((x, done)) = stack.pop() {
            if done {
                out.push(x);
                continue;
            }
            if pending.remove(&x).is_none() {
                continue;
            }
            stack.push((x, true));
            let mut deps = Vec::new();
            for_each_operand(&insts[x as usize].op, |v| {
                if let V::Inst(d) = v
                    && pending.contains_key(&d)
                {
                    deps.push(d);
                }
            });
            for d in deps.into_iter().rev() {
                stack.push((d, false));
            }
        }
    }

    fn delay_inputs_in_blocks(&mut self, is_input: &[bool]) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let n = self.insts.len();
        let mut delayable = vec![false; n];
        let mut any = false;
        for blk in &self.blocks {
            for &id in &blk.body {
                if self.input_delayable(is_input, id, 8) {
                    delayable[id as usize] = true;
                    any = true;
                }
            }
        }
        if !any {
            return false;
        }
        let effects = self.effects();
        let mut changed = false;
        for b in 0..self.blocks.len() {
            if !self.blocks[b].body.iter().any(|&id| delayable[id as usize]) {
                continue;
            }
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut out = Vec::with_capacity(old.len());
            let mut pending: FxHashMap<u32, ()> = FxHashMap::default();
            let mut delayed_order: Vec<u32> = Vec::new();
            for &id in &old {
                if delayable[id as usize] {
                    pending.insert(id, ());
                    delayed_order.push(id);
                    continue;
                }
                let mut needed: Vec<u32> = Vec::new();
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(d) = v
                        && pending.contains_key(&d)
                    {
                        needed.push(d);
                    }
                });
                for d in needed {
                    Self::emit_delayed_input(d, &self.insts, &mut pending, &mut out);
                }
                if matches!(self.class(&effects, id), Effect::Writes | Effect::Lanes) {
                    for &d in &delayed_order {
                        if pending.contains_key(&d) {
                            Self::emit_delayed_input(d, &self.insts, &mut pending, &mut out);
                        }
                    }
                }
                out.push(id);
            }
            for &d in &delayed_order {
                if pending.contains_key(&d) {
                    Self::emit_delayed_input(d, &self.insts, &mut pending, &mut out);
                }
            }
            if out != old {
                changed = true;
            }
            self.blocks[b].body = out;
        }
        changed
    }

    fn schedule_inputs(&mut self) -> bool {
        if self.blocks.is_empty() || self.funcs.is_empty() {
            return false;
        }
        let is_input: Vec<bool> =
            self.funcs.iter().map(|f| f.name.starts_with("dx.op.loadInput.")).collect();
        if !is_input.iter().any(|&r| r) {
            return false;
        }
        let mut changed = false;
        if self.blocks.len() > 1 {
            changed |= self.sink_stage_inputs(&is_input);
        }
        changed |= self.delay_inputs_in_blocks(&is_input);
        changed
    }

    fn fill_func_pure_kind(&self, out: &mut Vec<u8>) {
        out.clear();
        out.reserve(self.funcs.len());
        for f in &self.funcs {
            let kind = match f.name.as_str() {
                "dx.op.unary.f32" | "dx.op.unary.f16" => 1,
                "dx.op.unaryBits.i32" => 2,
                "dx.op.binary.f32" | "dx.op.binary.f16" | "dx.op.binary.i32" => 3,
                "dx.op.tertiary.f32" | "dx.op.tertiary.f16" | "dx.op.tertiary.i32" => 4,
                "dx.op.legacyF32ToF16" | "dx.op.legacyF16ToF32" => 5,
                _ => 0,
            };
            out.push(kind);
        }
    }

    #[inline]
    fn is_pure_lane_scalar_op(&self, id: u32, func_pure_kind: &[u8]) -> bool {
        let inst = &self.insts[id as usize];
        match &inst.op {
            Op::Bin(op, _, b) => match op {
                Bin::Add | Bin::Sub | Bin::Mul | Bin::And | Bin::Or | Bin::Xor => true,
                Bin::UDiv | Bin::SDiv => {
                    matches!(self.types[inst.ty.0 as usize], TypeDef::Float | TypeDef::Double)
                }
                Bin::URem => false,
                Bin::Shl | Bin::LShr | Bin::AShr => self
                    .int_bits(inst.ty)
                    .is_some_and(|w| self.int_k(*b).is_some_and(|(_, k)| k < u64::from(w))),
            },
            Op::Cast(
                Cast::Bitcast
                | Cast::Trunc
                | Cast::ZExt
                | Cast::SExt
                | Cast::UiToFp
                | Cast::SiToFp,
                _,
            ) => true,
            Op::Cmp(..) | Op::Select(..) => true,
            Op::Call(f, args) => {
                let kind = func_pure_kind[*f as usize];
                if kind == 0 {
                    return false;
                }
                let Some((_, code)) = args.first().and_then(|&a| self.int_k(a)) else {
                    return false;
                };
                match kind {
                    1 => args.len() == 2 && (6..=29).contains(&code),
                    2 => args.len() == 2 && (30..=34).contains(&code),
                    3 => args.len() == 3 && (35..=40).contains(&code),
                    4 => args.len() == 4 && (46..=53).contains(&code),
                    5 => args.len() == 2 && matches!(code, 130 | 131),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    #[cfg(test)]
    fn elide_masked_selects_inner(&mut self) -> ElideSelectStats {
        let mut scratch = ElideSelectScratch::default();
        self.elide_masked_selects_with_scratch_stats(&mut scratch, None)
    }

    fn elide_masked_selects_with_scratch(
        &mut self,
        scratch: &mut ElideSelectScratch,
        known_reached: Option<&[bool]>,
    ) -> bool {
        self.elide_masked_selects_with_scratch_stats(scratch, known_reached)
            .changed
    }

    #[inline(never)]
    fn elide_masked_selects_with_scratch_stats(
        &mut self,
        scratch: &mut ElideSelectScratch,
        known_reached: Option<&[bool]>,
    ) -> ElideSelectStats {
        let mut stats = ElideSelectStats::default();
        if self.blocks.is_empty() || self.insts.is_empty() {
            return stats;
        }
        let single_block = self.blocks.len() == 1;
        let reached_slice: &[bool] = if single_block {
            &[true]
        } else {
            match known_reached {
                Some(r) if r.len() == self.blocks.len() => r,
                _ => {
                    self.fill_reached(&mut scratch.reached, &mut scratch.reach_stack);
                    &scratch.reached
                }
            }
        };

        scratch.cand_blocks.clear();
        scratch.all_sels.clear();
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached_slice[b] || blk.body.len() < 2 {
                continue;
            }
            let sels_start = scratch.all_sels.len();
            let mut first_sel = u32::MAX;
            let mut last_sel = 0u32;
            for (pos, &id) in blk.body.iter().enumerate() {
                if let Op::Select(V::Inst(c), _, _) = self.insts[id as usize].op {
                    let p = pos as u32;
                    if first_sel == u32::MAX {
                        first_sel = p;
                    }
                    last_sel = p;
                    scratch.all_sels.push((c, p, id));
                }
            }
            if scratch.all_sels.len() - sels_start < 2 {
                scratch.all_sels.truncate(sels_start);
                continue;
            }
            let blk_sels = &mut scratch.all_sels[sels_start..];
            blk_sels.sort_unstable_by_key(|&(c, pos, _)| (c, pos));
            let mut has_trigger = false;
            for w in blk_sels.windows(2) {
                if w[0].0 == w[1].0 {
                    has_trigger = true;
                    break;
                }
            }
            if !has_trigger {
                scratch.blk_cond_ids.clear();
                let mut any_and = false;
                for &(c, _, _) in blk_sels.iter() {
                    scratch.blk_cond_ids.push(c);
                    if matches!(self.insts[c as usize].op, Op::Bin(Bin::And, _, _))
                        && self.int_bits(self.insts[c as usize].ty) == Some(1)
                    {
                        any_and = true;
                    }
                }
                if any_and {
                    'probe: for &k_id in &scratch.blk_cond_ids {
                        if !matches!(self.insts[k_id as usize].op, Op::Bin(Bin::And, _, _)) {
                            continue;
                        }
                        let mut anc_q: [(u32, u8); 31] = [(0, 0); 31];
                        anc_q[0] = (k_id, 0);
                        let mut q_head = 0usize;
                        let mut q_len = 1usize;
                        while q_head < q_len {
                            let (cur, depth) = anc_q[q_head];
                            q_head += 1;
                            if depth >= 4 || self.int_bits(self.insts[cur as usize].ty) != Some(1) {
                                continue;
                            }
                            let Op::Bin(Bin::And, a, b_op) = self.insts[cur as usize].op else {
                                continue;
                            };
                            for op in [a, b_op] {
                                let V::Inst(parent) = op else { continue };
                                if scratch.blk_cond_ids.binary_search(&parent).is_ok() {
                                    has_trigger = true;
                                    break 'probe;
                                }
                                if !anc_q[..q_len].iter().any(|&(id, _)| id == parent)
                                    && q_len < anc_q.len()
                                {
                                    anc_q[q_len] = (parent, depth + 1);
                                    q_len += 1;
                                }
                            }
                        }
                    }
                }
            }
            if has_trigger {
                scratch.cand_blocks.push((
                    b,
                    first_sel,
                    last_sel,
                    sels_start as u32,
                    scratch.all_sels.len() as u32,
                    0,
                    0,
                ));
            } else {
                scratch.all_sels.truncate(sels_start);
            }
        }
        if scratch.cand_blocks.is_empty() {
            return stats;
        }

        if scratch.func_pure_kind.len() != self.funcs.len() {
            self.fill_func_pure_kind(&mut scratch.func_pure_kind);
        }
        scratch.sorted_insts.clear();
        let mut next_local = 0u32;
        let mut min_cand_id = u32::MAX;
        let mut max_cand_id = 0u32;
        let mut is_sorted = true;
        let mut prev_id = 0u32;
        for entry in &mut scratch.cand_blocks {
            let (b, first_sel, last_sel, _, _, ref mut local_start, ref mut local_end) = *entry;
            *local_start = next_local;
            for &id in &self.blocks[b].body[first_sel as usize..=last_sel as usize] {
                if self.is_pure_lane_scalar_op(id, &scratch.func_pure_kind) {
                    if next_local > 0 && id < prev_id {
                        is_sorted = false;
                    }
                    prev_id = id;
                    scratch.sorted_insts.push((id, next_local));
                    next_local += 1;
                    min_cand_id = min_cand_id.min(id);
                    max_cand_id = max_cand_id.max(id);
                }
            }
            *local_end = next_local;
        }
        if !is_sorted {
            scratch.sorted_insts.sort_unstable_by_key(|&(id, _)| id);
        }
        scratch.span_lut.build(&scratch.sorted_insts);

        let tracked_len = next_local as usize;
        scratch.total_uses.clear();
        scratch.total_uses.resize(tracked_len, 0);

        let single_acyclic_start = if single_block {
            let blk0 = &self.blocks[0];
            let self_edge = matches!(
                blk0.term,
                Some(Term::Br(0) | Term::CondBr(_, 0, _) | Term::CondBr(_, _, 0))
            );
            if !self_edge && blk0.phis.is_empty() {
                Some(scratch.cand_blocks[0].1 as usize)
            } else {
                None
            }
        } else {
            None
        };
        if let &[(base, end, off)] = scratch.span_lut.runs.as_slice() {
            let lut =
                &scratch.span_lut.lut[off as usize..off as usize + (end - base) as usize + 1];
            let total_uses = &mut scratch.total_uses;
            let mut bump = |v: V| {
                if let V::Inst(id) = v
                    && let Some(&li) = lut.get(id.wrapping_sub(base) as usize)
                    && li != EMPTY_SLOT
                {
                    total_uses[li as usize] = total_uses[li as usize].saturating_add(1);
                }
            };
            if let Some(start_pos) = single_acyclic_start {
                let blk = &self.blocks[0];
                for &id in &blk.body[start_pos..] {
                    for_each_operand(&self.insts[id as usize].op, &mut bump);
                }
                if let Some(Term::CondBr(c, ..)) = blk.term {
                    bump(c);
                }
            } else {
                for (b, blk) in self.blocks.iter().enumerate() {
                    if !reached_slice[b] {
                        continue;
                    }
                    for &p in &blk.phis {
                        for_each_operand(&self.insts[p as usize].op, &mut bump);
                    }
                    for &id in &blk.body {
                        for_each_operand(&self.insts[id as usize].op, &mut bump);
                    }
                    if let Some(Term::CondBr(c, ..)) = blk.term {
                        bump(c);
                    }
                }
            }
        } else {
            let span_lut = &scratch.span_lut;
            let total_uses = &mut scratch.total_uses;
            let mut bump = |v: V| {
                if let V::Inst(id) = v
                    && id >= min_cand_id
                    && id <= max_cand_id
                    && let Some(li) = span_lut.get(id)
                {
                    total_uses[li as usize] = total_uses[li as usize].saturating_add(1);
                }
            };
            if let Some(start_pos) = single_acyclic_start {
                let blk = &self.blocks[0];
                for &id in &blk.body[start_pos..] {
                    for_each_operand(&self.insts[id as usize].op, &mut bump);
                }
                if let Some(Term::CondBr(c, ..)) = blk.term {
                    bump(c);
                }
            } else {
                for (b, blk) in self.blocks.iter().enumerate() {
                    if !reached_slice[b] {
                        continue;
                    }
                    for &p in &blk.phis {
                        for_each_operand(&self.insts[p as usize].op, &mut bump);
                    }
                    for &id in &blk.body {
                        for_each_operand(&self.insts[id as usize].op, &mut bump);
                    }
                    if let Some(Term::CondBr(c, ..)) = blk.term {
                        bump(c);
                    }
                }
            }
        }

        scratch.repl_pairs.clear();
        scratch.modified_cands.clear();
        let mut min_repl_id = u32::MAX;
        let mut max_repl_id = 0u32;

        for cand_i in 0..scratch.cand_blocks.len() {
            let (blk_id, _first_sel, _last_sel, sels_start, sels_end, local_start, local_end) =
                scratch.cand_blocks[cand_i];
            let blk_pure = (local_end - local_start) as usize;
            let blk = &self.blocks[blk_id];

            scratch.blk_cond_ids.clear();
            scratch.blk_cond_order.clear();
            scratch.sel_range.clear();

            let mut sel_pos = sels_start as usize;
            let sel_limit = sels_end as usize;
            while sel_pos < sel_limit {
                let (c, first_pos, _) = scratch.all_sels[sel_pos];
                let start = sel_pos;
                sel_pos += 1;
                while sel_pos < sel_limit && scratch.all_sels[sel_pos].0 == c {
                    sel_pos += 1;
                }
                let ci = scratch.blk_cond_ids.len() as u32;
                scratch.blk_cond_ids.push(c);
                scratch.blk_cond_order.push((first_pos, ci));
                scratch.sel_range.push((start as u32, sel_pos as u32));
            }
            scratch.blk_cond_order.sort_unstable_by_key(|&(pos, _)| pos);

            let cond_len = scratch.blk_cond_ids.len();
            scratch.desc_pairs.clear();
            scratch.desc_range.clear();
            scratch.desc_range.resize(cond_len, (0, 0));

            let mut budget = blk
                .body
                .len()
                .saturating_mul(ELIDE_SELECT_WALK_BUDGET_PER_INST)
                .max(ELIDE_SELECT_MIN_BLOCK_BUDGET);
            let mut consume = || -> bool {
                if budget == 0 {
                    return false;
                }
                budget -= 1;
                stats.walk_steps += 1;
                true
            };

            let mut block_exhausted = false;
            for k_ci in 0..cond_len {
                let k_id = scratch.blk_cond_ids[k_ci];
                let mut anc_q: [(u32, u8); 31] = [(0, 0); 31];
                anc_q[0] = (k_id, 0);
                let mut q_head = 0usize;
                let mut q_len = 1usize;
                while q_head < q_len {
                    let (cur, depth) = anc_q[q_head];
                    q_head += 1;
                    if depth >= 4 {
                        continue;
                    }
                    if self.int_bits(self.insts[cur as usize].ty) != Some(1) {
                        continue;
                    }
                    let Op::Bin(Bin::And, a, b_op) = self.insts[cur as usize].op else {
                        continue;
                    };
                    for op in [a, b_op] {
                        let V::Inst(parent) = op else {
                            continue;
                        };
                        if !consume() {
                            block_exhausted = true;
                            break;
                        }
                        if anc_q[..q_len].iter().any(|&(id, _)| id == parent) {
                            continue;
                        }
                        let next_depth = depth + 1;
                        if q_len < anc_q.len() {
                            anc_q[q_len] = (parent, next_depth);
                            q_len += 1;
                        }
                        if let Ok(anc) = scratch.blk_cond_ids.binary_search(&parent) {
                            scratch.desc_pairs.push((anc as u32, next_depth, k_ci as u32));
                        }
                    }
                    if block_exhausted {
                        break;
                    }
                }
                if block_exhausted {
                    break;
                }
            }
            if block_exhausted {
                stats.budget_exhausted_blocks += 1;
                continue;
            }
            scratch.desc_pairs.sort_unstable();
            let mut dp = 0usize;
            while dp < scratch.desc_pairs.len() {
                let anc = scratch.desc_pairs[dp].0 as usize;
                let start = dp;
                dp += 1;
                while dp < scratch.desc_pairs.len() && scratch.desc_pairs[dp].0 as usize == anc {
                    dp += 1;
                }
                let end = start + (dp - start).min(63);
                scratch.desc_range[anc] = (start as u32, end as u32);
            }

            scratch.in_valid.clear();
            scratch.in_valid.resize(cond_len, 0);
            scratch.rem_gen.clear();
            scratch.rem_gen.resize(blk_pure, 0);
            scratch.rem_val.clear();
            scratch.rem_val.resize(blk_pure, 0);
            scratch.masked_gen.clear();
            scratch.masked_gen.resize(blk_pure, 0);
            scratch.replaced_in_blk.clear();
            scratch.replaced_in_blk.resize(blk_pure, false);
            let mut stamp = 0u32;

            let mut blk_modified = false;
            for order_i in 0..scratch.blk_cond_order.len() {
                let ci = scratch.blk_cond_order[order_i].1 as usize;
                let (sel_start, sel_end) = scratch.sel_range[ci];
                let (desc_start, desc_end) = scratch.desc_range[ci];
                if sel_end - sel_start < 2 && desc_start == desc_end {
                    continue;
                }
                stamp = stamp.wrapping_add(1);
                if stamp == 0 {
                    scratch.in_valid.fill(0);
                    scratch.rem_gen.fill(0);
                    scratch.masked_gen.fill(0);
                    stamp = 1;
                }
                scratch.valid_cs.clear();
                scratch.in_valid[ci] = stamp;
                scratch.valid_cs.push(ci as u32);

                let mut exhausted = false;
                for di in desc_start..desc_end {
                    if !consume() {
                        exhausted = true;
                        break;
                    }
                    let k_ci = scratch.desc_pairs[di as usize].2;
                    if scratch.in_valid[k_ci as usize] != stamp {
                        scratch.in_valid[k_ci as usize] = stamp;
                        scratch.valid_cs.push(k_ci);
                    }
                }
                if exhausted {
                    stats.budget_exhausted_blocks += 1;
                    break;
                }

                scratch.queue.clear();
                let first_sid = scratch.all_sels[sel_start as usize].2;
                let min_local = scratch
                    .span_lut
                    .get(first_sid)
                    .expect("select in candidate span");

                let dec_use = |op_id: u32,
                               span_lut: &SpanLut,
                               total_uses: &[u32],
                               local_start: u32,
                               local_end: u32,
                               min_local: u32,
                               rem_gen: &mut [u32],
                               rem_val: &mut [u32],
                               masked_gen: &mut [u32],
                               queue: &mut Vec<u32>,
                               stamp: u32| {
                    if op_id < min_cand_id || op_id > max_cand_id {
                        return;
                    }
                    let Some(li) = span_lut.get(op_id) else {
                        return;
                    };
                    if li < min_local || li >= local_end {
                        return;
                    }
                    let total = total_uses[li as usize];
                    if total == 0 || total == u32::MAX {
                        return;
                    }
                    let bi = (li - local_start) as usize;
                    if rem_gen[bi] != stamp {
                        rem_gen[bi] = stamp;
                        rem_val[bi] = total;
                    }
                    if rem_val[bi] > 0 {
                        rem_val[bi] -= 1;
                        if rem_val[bi] == 0 && masked_gen[bi] != stamp {
                            masked_gen[bi] = stamp;
                            if li > min_local {
                                queue.push(op_id);
                            }
                        }
                    }
                };

                'seed: for &uci in &scratch.valid_cs {
                    let (u_start, u_end) = scratch.sel_range[uci as usize];
                    for sel_i in u_start..u_end {
                        if !consume() {
                            exhausted = true;
                            break 'seed;
                        }
                        let sid = scratch.all_sels[sel_i as usize].2;
                        if let Op::Select(_, V::Inst(t_id), _) = self.insts[sid as usize].op {
                            dec_use(
                                t_id,
                                &scratch.span_lut,
                                &scratch.total_uses,
                                local_start,
                                local_end,
                                min_local,
                                &mut scratch.rem_gen,
                                &mut scratch.rem_val,
                                &mut scratch.masked_gen,
                                &mut scratch.queue,
                                stamp,
                            );
                        }
                    }
                }
                if exhausted {
                    stats.budget_exhausted_blocks += 1;
                    break;
                }

                while let Some(u) = scratch.queue.pop() {
                    if !consume() {
                        exhausted = true;
                        break;
                    }
                    match &self.insts[u as usize].op {
                        Op::Select(uc, _, uf)
                            if matches!(
                                *uc,
                                V::Inst(k)
                                    if scratch
                                        .blk_cond_ids
                                        .binary_search(&k)
                                        .is_ok_and(|ki| scratch.in_valid[ki] == stamp)
                            ) =>
                        {
                            if let V::Inst(k) = *uc {
                                dec_use(
                                    k,
                                    &scratch.span_lut,
                                    &scratch.total_uses,
                                    local_start,
                                    local_end,
                                    min_local,
                                    &mut scratch.rem_gen,
                                    &mut scratch.rem_val,
                                    &mut scratch.masked_gen,
                                    &mut scratch.queue,
                                    stamp,
                                );
                            }
                            if let V::Inst(fi) = *uf {
                                dec_use(
                                    fi,
                                    &scratch.span_lut,
                                    &scratch.total_uses,
                                    local_start,
                                    local_end,
                                    min_local,
                                    &mut scratch.rem_gen,
                                    &mut scratch.rem_val,
                                    &mut scratch.masked_gen,
                                    &mut scratch.queue,
                                    stamp,
                                );
                            }
                        }
                        op => {
                            for_each_operand(op, |v| {
                                if let V::Inst(op_id) = v {
                                    dec_use(
                                        op_id,
                                        &scratch.span_lut,
                                        &scratch.total_uses,
                                        local_start,
                                        local_end,
                                        min_local,
                                        &mut scratch.rem_gen,
                                        &mut scratch.rem_val,
                                        &mut scratch.masked_gen,
                                        &mut scratch.queue,
                                        stamp,
                                    );
                                }
                            });
                        }
                    }
                }
                if exhausted {
                    stats.budget_exhausted_blocks += 1;
                    break;
                }

                for sel_i in sel_start..sel_end {
                    let sid = scratch.all_sels[sel_i as usize].2;
                    let bi = (scratch
                        .span_lut
                        .get(sid)
                        .expect("select in candidate span")
                        - local_start) as usize;
                    if scratch.masked_gen[bi] == stamp
                        && !scratch.replaced_in_blk[bi]
                        && let Op::Select(_, t, _) = self.insts[sid as usize].op
                    {
                        scratch.replaced_in_blk[bi] = true;
                        scratch.repl_pairs.push((sid, t));
                        min_repl_id = min_repl_id.min(sid);
                        max_repl_id = max_repl_id.max(sid);
                        blk_modified = true;
                    }
                }
            }
            if blk_modified {
                scratch.modified_cands.push(cand_i);
            }
        }

        let r_len = scratch.repl_pairs.len();
        if r_len == 0 {
            return stats;
        }
        scratch.repl_pairs.sort_unstable_by_key(|&(sid, _)| sid);
        scratch.resolved.clear();
        scratch.resolved.resize(r_len, None);
        scratch.resolve_mark.clear();
        scratch.resolve_mark.resize(r_len, 0);
        let mut resolve_stamp = 0u32;
        for start_idx in 0..r_len {
            if scratch.resolved[start_idx].is_some() {
                continue;
            }
            resolve_stamp = resolve_stamp.wrapping_add(1);
            if resolve_stamp == 0 {
                scratch.resolve_mark.fill(0);
                resolve_stamp = 1;
            }
            scratch.chain.clear();
            let mut cur_idx = start_idx;
            let target = loop {
                if let Some(done) = scratch.resolved[cur_idx] {
                    break done;
                }
                if scratch.resolve_mark[cur_idx] == resolve_stamp {
                    break V::Inst(scratch.repl_pairs[cur_idx].0);
                }
                scratch.resolve_mark[cur_idx] = resolve_stamp;
                scratch.chain.push(cur_idx as u32);
                stats.resolve_steps += 1;
                match scratch.repl_pairs[cur_idx].1 {
                    V::Inst(nid) if nid >= min_repl_id && nid <= max_repl_id => {
                        if let Ok(next_idx) =
                            scratch.repl_pairs.binary_search_by_key(&nid, |&(sid, _)| sid)
                        {
                            cur_idx = next_idx;
                        } else {
                            break V::Inst(nid);
                        }
                    }
                    other => break other,
                }
            };
            for &idx in &scratch.chain {
                scratch.resolved[idx as usize] = Some(target);
            }
        }

        scratch.resolved_by_local.clear();
        scratch.resolved_by_local.resize(tracked_len, None);
        for (idx, &(sid, _)) in scratch.repl_pairs.iter().enumerate() {
            if let Some(li) = scratch.span_lut.get(sid) {
                scratch.resolved_by_local[li as usize] = scratch.resolved[idx];
            }
        }
        let span_lut = &scratch.span_lut;
        let resolved_by_local = &scratch.resolved_by_local;
        let resolve = |v: V| match v {
            V::Inst(id) if id >= min_repl_id && id <= max_repl_id => span_lut
                .get(id)
                .and_then(|li| resolved_by_local[li as usize])
                .unwrap_or(v),
            _ => v,
        };
        for &cand_i in &scratch.modified_cands {
            let (blk_id, first_sel, last_sel, ..) = scratch.cand_blocks[cand_i];
            for &id in &self.blocks[blk_id].body[first_sel as usize..=last_sel as usize] {
                map_operands(&mut self.insts[id as usize].op, resolve);
            }
        }
        stats.changed = true;
        stats
    }

    fn fill_reached(&self, seen: &mut Vec<bool>, stack: &mut Vec<usize>) {
        seen.clear();
        seen.resize(self.blocks.len(), false);
        if self.blocks.is_empty() {
            return;
        }
        stack.clear();
        stack.push(0);
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
    }

    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
            idom,
        }
    }

    fn learn(&self, repl: &[Option<V>], v: V, holds: bool, facts: &mut Facts, depth: u32) {
        let v = resolve(repl, v);
        let V::Inst(i) = v else { return };
        if facts.bits[i as usize] != 0 {
            return;
        }
        facts.bits[i as usize] = if holds { 2 } else { 1 };
        facts.bits_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(repl, a, true, facts, depth - 1);
                self.learn(repl, b, true, facts, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(repl, a, false, facts, depth - 1);
                self.learn(repl, b, false, facts, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (a, b) = (resolve(repl, a), resolve(repl, b));
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(repl, x, holds != (k != 0), facts, depth - 1);
            }
            Op::Cmp(p, a, b) => {
                let (a, b) = (resolve(repl, a), resolve(repl, b));
                for (key, val) in [
                    (canonical_cmp(p, a, b), holds),
                    (canonical_cmp(opposite(p), a, b), !holds),
                ] {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        facts.compares.entry(key)
                    {
                        e.insert(val);
                        facts.compares_undo.push(key);
                    }
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    fn can_const_bitcast(&self, v: V, from: Ty, to: Ty) -> bool {
        let V::Const(c) = v else { return false };
        let Some(to_ty) = self.types.get(to.0 as usize) else {
            return false;
        };
        let to_float = matches!(to_ty, TypeDef::Float);
        match self.consts.get(c as usize).map(|(_, k)| k) {
            Some(Const::Int(bits)) if to_float && self.int_bits(from) == Some(32) => {
                let b32 = *bits as u32;
                !((b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0)
            }
            Some(Const::Float(_)) if self.int_bits(to) == Some(32) => true,
            Some(Const::Undef) => true,
            _ => false,
        }
    }

    fn can_free_bitcast(&self, v: V, from: Ty, to: Ty) -> bool {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return true;
        }
        self.can_const_bitcast(v, from, to)
    }

    fn const_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        let V::Const(c) = v else { return None };
        let to_float = matches!(self.types.get(to.0 as usize)?, TypeDef::Float);
        match self.consts.get(c as usize)?.1 {
            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                let b32 = bits as u32;
                if (b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0 {
                    return None;
                }
                Some(self.f32(b32))
            }
            Const::Float(bits) if self.int_bits(to) == Some(32) => {
                Some(self.int_const(to, i64::from(bits as i32)))
            }
            Const::Undef => Some(self.undef(to)),
            _ => None,
        }
    }

    fn free_bitcast(&mut self, v: V, from: Ty, to: Ty) -> Option<V> {
        if let V::Inst(j) = v
            && let Op::Cast(Cast::Bitcast, z) = self.insts[j as usize].op
            && self.type_of(z) == to
        {
            return Some(z);
        }
        self.const_bitcast(v, from, to)
    }

    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    fn umin_limit(&self, func: u32, args: &[V]) -> Option<(V, u32)> {
        let &[op, value, limit] = args else { return None };
        if self.int_value(op) != Some(40) || self.funcs[func as usize].name != "dx.op.binary.i32" {
            return None;
        }
        Some((value, self.int_value(limit)? as u32))
    }

    fn dword_bound(&self, v: V, depth: u8) -> Option<u32> {
        if let Some(k) = self.int_value(v) {
            return Some(k as u32);
        }
        let V::Inst(i) = v else { return None };
        match &self.insts[i as usize].op {
            Op::Call(f, args) => Some(self.umin_limit(*f, args)?.1),
            Op::Bin(Bin::LShr, _, k) => u32::MAX.checked_shr(self.int_value(*k)? as u32),
            Op::Bin(Bin::Shl, x, k) if depth > 0 => {
                let max = u64::from(self.dword_bound(*x, depth - 1)?);
                let shift = self.int_value(*k)? as u32;
                if shift >= 32 { return None; }
                u32::try_from(max << shift).ok()
            }
            _ => None,
        }
    }

    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    _ => self.fold_int_bin(i, op, a, b, bits, changed),
                }
            }
            Op::Call(f, ref args) if self.funcs[f as usize].name == "dx.op.legacyF16ToF32" => {
                let [_, V::Inst(input)] = args.as_slice() else { return None };
                let Op::Bin(Bin::And, a, b) = self.insts[*input as usize].op else { return None };
                let keeps_low_half = |v| self.int_k(v).is_some_and(|(_, value)| value & 0xffff == 0xffff);
                let raw = if keeps_low_half(b) {
                    a
                } else if keeps_low_half(a) {
                    b
                } else {
                    return None;
                };
                let Op::Call(_, args) = &mut self.insts[i as usize].op else { unreachable!() };
                args[1] = raw;
                *changed = true;
                None
            }
            Op::Call(f, ref args) => {
                if let Some((x, limit)) = self.umin_limit(f, args) {
                    if let Some(k) = self.int_value(x) {
                        return Some(if k as u32 <= limit { x } else { args[2] });
                    }
                    if self.dword_bound(x, 1).is_some_and(|b| b <= limit) {
                        return Some(x);
                    }
                }
                self.fold_call(i, changed)
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                self.fold_int_cmp(i, p, a, b, changed)
            }
            Op::Select(mut c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                let mut inner = false;
                while let Some(x) = self.bool_not(c) {
                    (c, t, f, inner) = (x, f, t, true);
                }
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1) {
                    let op = match (self.int_k(t).map(|k| k.1), self.int_k(f).map(|k| k.1)) {
                        (Some(1), Some(0)) => return Some(c),
                        (Some(0), Some(1)) => Some(Op::Bin(Bin::Xor, c, self.bool(true))),
                        (Some(1), _) => Some(Op::Bin(Bin::Or, c, f)),
                        (_, Some(0)) => Some(Op::Bin(Bin::And, c, t)),
                        _ => None,
                    };
                    if let Some(op) = op {
                        return self.rewrite(i, op, changed);
                    }
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        let is_i32_f32_pair = (self.int_bits(from) == Some(32)
                            && self.types[ty.0 as usize] == TypeDef::Float)
                            || (self.types[from.0 as usize] == TypeDef::Float
                                && self.int_bits(ty) == Some(32));
                        if is_i32_f32_pair
                            && let V::Inst(s) = x
                            && let Op::Select(c, a, b) = self.insts[s as usize].op
                            && self.can_free_bitcast(a, from, ty)
                            && self.can_free_bitcast(b, from, ty)
                        {
                            let a2 = self.free_bitcast(a, from, ty).expect("pre-checked a");
                            let b2 = self.free_bitcast(b, from, ty).expect("pre-checked b");
                            self.insts[i as usize].op = Op::Select(c, a2, b2);
                            *changed = true;
                            return None;
                        }
                        self.const_bitcast(x, from, ty)
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        None
                    }
                    _ => None,
                }
            }
            Op::Extract(V::Inst(r), n) => {
                let Op::Call(f, _) = self.insts[r as usize].op else {
                    return None;
                };
                (n >= 1 && self.funcs[f as usize].name == "dx.op.waveActiveBallot" && host_max_wave() == 32)
                    .then(|| self.k(ty, 32, 0))
            }
            _ => None,
        }
    }

    fn rewrite(&mut self, i: u32, op: Op, changed: &mut bool) -> Option<V> {
        self.insts[i as usize].op = op;
        *changed = true;
        None
    }

    fn bool_not(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        match self.insts[i as usize].op {
            Op::Bin(Bin::Xor, x, k) | Op::Bin(Bin::Xor, k, x) if self.int_k(k) == Some((1, 1)) => Some(x),
            _ => None,
        }
    }

    fn u32_upper_bound(&self, v: V, depth: u32) -> u32 {
        if let Some((32, k)) = self.int_k(v) {
            return k as u32;
        }
        let (V::Inst(i), Some(depth)) = (v, depth.checked_sub(1)) else {
            return u32::MAX;
        };
        let of = |v: V| self.u32_upper_bound(v, depth);
        match &self.insts[i as usize].op {
            Op::Bin(Bin::And, a, b) => of(*a).min(of(*b)),
            Op::Bin(Bin::LShr, a, b) => match self.int_k(*b) {
                Some((32, s)) if s < 32 => of(*a) >> s,
                _ => u32::MAX,
            },
            Op::Bin(Bin::Add, a, b) => of(*a).saturating_add(of(*b)),
            Op::Cast(Cast::ZExt, x) => match self.int_bits(self.type_of(*x)) {
                Some(bits) if bits < 32 => mask(bits) as u32,
                _ => u32::MAX,
            },
            Op::Select(_, t, f) => match self.mbcnt_excess(v) {
                Some(x) if of(x) < u32::MAX => of(x).saturating_sub(32),
                _ => of(*t).max(of(*f)),
            },
            Op::Call(f, args) => match (self.funcs[*f as usize].name.as_str(), &args[..]) {
                ("dx.op.binary.i32", [op, a, b]) if self.int_k(*op) == Some((32, 40)) => of(*a).min(of(*b)),
                ("dx.op.waveGetLaneIndex", _) if host_max_wave() == 32 => 31,
                _ => u32::MAX,
            },
            _ => u32::MAX,
        }
    }

    fn low_zero_bits(&self, v: V) -> u32 {
        let zeros = |k: V| self.int_k(k).map_or(0, |(_, k)| (k as u32).trailing_zeros());
        if self.int_k(v).is_some() {
            return zeros(v);
        }
        let V::Inst(i) = v else { return 0 };
        match self.insts[i as usize].op {
            Op::Bin(Bin::Shl, _, s) => match self.int_k(s) {
                Some((_, s)) if s < 32 => s as u32,
                _ => 0,
            },
            Op::Bin(Bin::Mul | Bin::And, a, b) => zeros(a).max(zeros(b)),
            _ => 0,
        }
    }

    fn split_add_sub_k(&self, bits: u32, v: V) -> Option<(V, u64)> {
        let V::Inst(i) = v else { return None };
        let k = |v: V| self.int_k(v).filter(|k| k.0 == bits).map(|k| k.1);
        match self.insts[i as usize].op {
            Op::Bin(Bin::Add, x, y) => match (k(x), k(y)) {
                (_, Some(k)) => Some((x, k)),
                (Some(k), _) => Some((y, k)),
                _ => None,
            },
            Op::Bin(Bin::Sub, x, y) => Some((x, k(y)?.wrapping_neg())),
            _ => None,
        }
    }

    fn mbcnt_clamped(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let k32 = |v: V| self.int_k(v) == Some((32, 32));
        match &self.insts[i as usize].op {
            Op::Select(c, t, f) => {
                let V::Inst(c) = *c else { return None };
                let Op::Cmp(p, x, k) = self.insts[c as usize].op else {
                    return None;
                };
                let clamped = k32(k)
                    && match p {
                        pred::IUGE => k32(*t) && *f == x,
                        pred::IULT => k32(*f) && *t == x,
                        _ => false,
                    };
                clamped.then_some(x)
            }
            Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.binary.i32" => match &args[..] {
                [op, a, b] if self.int_k(*op) == Some((32, 40)) && k32(*b) => Some(*a),
                [op, a, b] if self.int_k(*op) == Some((32, 40)) && k32(*a) => Some(*b),
                _ => None,
            },
            _ => None,
        }
    }

    fn mbcnt_excess(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let Op::Select(V::Inst(c), t, f) = self.insts[i as usize].op else {
            return None;
        };
        let Op::Cmp(p, x, k) = self.insts[c as usize].op else {
            return None;
        };
        let less = |v: V| {
            let V::Inst(s) = v else { return false };
            matches!(self.insts[s as usize].op,
                Op::Bin(Bin::Sub, a, b) if a == x && self.int_k(b) == Some((32, 32)))
        };
        let zero = |v: V| self.int_k(v) == Some((32, 0));
        let excess = self.int_k(k) == Some((32, 32))
            && match p {
                pred::IULT => zero(t) && less(f),
                pred::IUGE => zero(f) && less(t),
                _ => false,
            };
        excess.then_some(x)
    }

    fn low_mask_of(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        let Op::Bin(Bin::Sub, shl, one) = self.insts[i as usize].op else {
            return None;
        };
        let V::Inst(shl) = shl else { return None };
        let Op::Bin(Bin::Shl, one2, s) = self.insts[shl as usize].op else {
            return None;
        };
        (self.int_k(one) == Some((32, 1)) && self.int_k(one2) == Some((32, 1))).then_some(s)
    }

    fn is_m31_of(&self, s: V, x: V) -> bool {
        let V::Inst(s) = s else { return false };
        matches!(self.insts[s as usize].op,
            Op::Bin(Bin::And, a, k) if a == x && self.int_k(k) == Some((32, 31)))
    }

    fn fold_int_bin(&mut self, i: u32, op: Bin, a: V, b: V, bits: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
        match (op, ka, kb) {
            (Bin::Sub | Bin::Xor, _, _) if a == b => Some(self.k(ty, bits, 0)),
            (Bin::And | Bin::Or, _, _)
                if bits == 1 && (self.bool_not(a) == Some(b) || self.bool_not(b) == Some(a)) =>
            {
                Some(self.bool(op == Bin::Or))
            }
            (Bin::Add | Bin::Sub, _, Some(k)) | (Bin::Add, Some(k), _) => {
                let (x, k) = match (op, kb) {
                    (Bin::Sub, _) => (a, k.wrapping_neg()),
                    (_, Some(_)) => (a, k),
                    _ => (b, k),
                };
                let (y, inner) = self.split_add_sub_k(bits, x)?;
                let net = inner.wrapping_add(k) & mask(bits);
                if net == 0 {
                    return Some(y);
                }
                let net = self.k(ty, bits, net);
                self.rewrite(i, Op::Bin(Bin::Add, y, net), changed)
            }
            (Bin::UDiv, _, Some(k)) if k.is_power_of_two() => {
                let s = self.k(ty, bits, u64::from(k.trailing_zeros()));
                self.rewrite(i, Op::Bin(Bin::LShr, a, s), changed)
            }
            (Bin::URem, _, Some(k)) if k.is_power_of_two() => {
                let m = self.k(ty, bits, k - 1);
                self.rewrite(i, Op::Bin(Bin::And, a, m), changed)
            }
            (Bin::And, _, Some(m)) | (Bin::And, Some(m), _) if bits == 32 => {
                let (x, m_v) = if kb.is_some() { (a, b) } else { (b, a) };
                self.fold_and_mask(i, x, m_v, m as u32, changed)
            }
            (Bin::LShr, _, Some(s)) if bits == 32 && s < 32 => {
                let V::Inst(l) = a else { return None };
                let Op::Bin(Bin::Shl, x, s1) = self.insts[l as usize].op else {
                    return None;
                };
                let Some((32, s1)) = self.int_k(s1) else {
                    return None;
                };
                if s1 == 0 || s1 > s || self.u32_upper_bound(x, 4) > u32::MAX >> s1 {
                    return None;
                }
                if s1 == s {
                    return Some(x);
                }
                let s = self.k(ty, 32, s - s1);
                self.rewrite(i, Op::Bin(Bin::LShr, x, s), changed)
            }
            (Bin::Add, None, None) => {
                for (lo, hi) in [(a, b), (b, a)] {
                    if let (Some(x), Some(y)) = (self.mbcnt_clamped(lo), self.mbcnt_excess(hi))
                        && x == y
                    {
                        return Some(x);
                    }
                }
                let count_of_select = |v: V| -> Option<(u32, V, V, V, bool)> {
                    let V::Inst(n) = v else { return None };
                    let Op::Call(f, args) = &self.insts[n as usize].op else {
                        return None;
                    };
                    let &[op, V::Inst(s)] = &args[..] else {
                        return None;
                    };
                    if self.funcs[*f as usize].name != "dx.op.unaryBits.i32" || self.int_k(op) != Some((32, 31)) {
                        return None;
                    }
                    let Op::Select(c, t, e) = self.insts[s as usize].op else {
                        return None;
                    };
                    if self.int_k(t) == Some((32, 0)) {
                        Some((*f, op, c, e, false))
                    } else if self.int_k(e) == Some((32, 0)) {
                        Some((*f, op, c, t, true))
                    } else {
                        None
                    }
                };
                let (Some((f, op, c, x, on)), Some((_, _, c2, x2, on2))) = (count_of_select(a), count_of_select(b))
                else {
                    return None;
                };
                if c != c2 || x != x2 || on == on2 {
                    return None;
                }
                self.rewrite(i, Op::Call(f, vec![op, x]), changed)
            }
            _ => None,
        }
    }

    fn fold_and_mask(&mut self, i: u32, x: V, m_v: V, m: u32, changed: &mut bool) -> Option<V> {
        if let V::Inst(l) = x
            && let Op::Bin(Bin::LShr, shl, s) = self.insts[l as usize].op
            && let Some((32, s)) = self.int_k(s)
            && (1..32).contains(&s)
            && let V::Inst(shl) = shl
            && let Op::Bin(Bin::Shl, y, s2) = self.insts[shl as usize].op
            && self.int_k(s2) == Some((32, s))
            && m >> (32 - s) == 0
        {
            return self.rewrite(i, Op::Bin(Bin::And, y, m_v), changed);
        }
        if !m.wrapping_add(1).is_power_of_two() {
            return None;
        }
        if self.u32_upper_bound(x, 4) <= m {
            return Some(x);
        }
        let V::Inst(s) = x else { return None };
        let Op::Bin(Bin::Add, y, z) = self.insts[s as usize].op else {
            return None;
        };
        let low = (m + 1).trailing_zeros();
        let rest = if self.low_zero_bits(y) >= low {
            z
        } else if self.low_zero_bits(z) >= low {
            y
        } else {
            return None;
        };
        if self.u32_upper_bound(rest, 4) <= m {
            return Some(rest);
        }
        self.rewrite(i, Op::Bin(Bin::And, rest, m_v), changed)
    }

    fn fold_int_cmp(&mut self, i: u32, p: u8, a: V, b: V, changed: &mut bool) -> Option<V> {
        if let Some((32, k)) = self.int_k(b)
            && self.u32_upper_bound(a, 4) < k as u32
        {
            match p {
                pred::IULT | pred::IULE | pred::NE => return Some(self.bool(true)),
                pred::IUGE | pred::IUGT | pred::EQ => return Some(self.bool(false)),
                _ => {}
            }
        }
        if !matches!(p, pred::EQ | pred::NE) {
            return None;
        }
        for (x, k_v) in [(a, b), (b, a)] {
            let (Some((_, k)), V::Inst(xi)) = (self.int_k(k_v), x) else {
                continue;
            };
            if k == 0
                && let Op::Call(f, args) = &self.insts[xi as usize].op
            {
                let name = self.funcs[*f as usize].name.as_str();
                let nonzero = |v: V| self.int_k(v).is_some_and(|k| k.1 != 0);
                let y = match (name, &args[..]) {
                    ("dx.op.unaryBits.i32", &[op, y]) if self.int_k(op) == Some((32, 31)) => Some(y),
                    ("dx.op.binary.i32", &[op, y, n]) if self.int_k(op) == Some((32, 40)) => {
                        if nonzero(n) {
                            Some(y)
                        } else {
                            nonzero(y).then_some(n)
                        }
                    }
                    _ => None,
                };
                if let Some(y) = y {
                    return self.rewrite(i, Op::Cmp(p, y, k_v), changed);
                }
            }
            if let Op::Select(c, t, f) = self.insts[xi as usize].op
                && let (Some((_, kt)), Some((_, kf))) = (self.int_k(t), self.int_k(f))
                && self.int_bits(self.type_of(c)) == Some(1)
            {
                let eq = p == pred::EQ;
                return match (k == kt, k == kf) {
                    (true, false) | (false, true) if eq == (k == kt) => Some(c),
                    (true, false) | (false, true) => {
                        let yes = self.bool(true);
                        self.rewrite(i, Op::Bin(Bin::Xor, c, yes), changed)
                    }
                    (false, false) => Some(self.bool(!eq)),
                    (true, true) => None,
                };
            }
        }
        None
    }

    fn fold_call(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let name = self.funcs[*f as usize].name.as_str();
        let k = |v: V| self.int_k(v).filter(|k| k.0 == 32).map(|k| k.1 as u32);
        let r = match (name, &args[..]) {
            ("dx.op.unaryBits.i32", &[op, x]) => match (k(op), k(x)) {
                (Some(31), Some(x)) => Some(x.count_ones()),
                (Some(32), Some(0)) => Some(u32::MAX),
                (Some(32), Some(x)) => Some(x.trailing_zeros()),
                (Some(31), None) => return self.fold_count_of_mask(i, x, changed),
                _ => None,
            },
            ("dx.op.unary.i32", &[op, x]) if k(op) == Some(30) => k(x).map(u32::reverse_bits),
            ("dx.op.binary.i32", &[op, a, b]) => match (k(op), k(a), k(b)) {
                (Some(37), Some(a), Some(b)) => Some((a as i32).max(b as i32) as u32),
                (Some(38), Some(a), Some(b)) => Some((a as i32).min(b as i32) as u32),
                (Some(39), Some(a), Some(b)) => Some(a.max(b)),
                (Some(40), Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            },
            _ => None,
        };
        r.map(|r| self.k(ty, 32, u64::from(r)))
    }

    fn fold_count_of_mask(&mut self, i: u32, x: V, changed: &mut bool) -> Option<V> {
        if let Some(s) = self.low_mask_of(x) {
            let below_32 = match s {
                V::Inst(m) => matches!(self.insts[m as usize].op,
                    Op::Bin(Bin::And, _, k) if self.int_k(k) == Some((32, 31))),
                _ => false,
            };
            return (below_32 || self.u32_upper_bound(s, 4) < 32).then_some(s);
        }
        let V::Inst(sel) = x else { return None };
        let Op::Select(c, t, f) = self.insts[sel as usize].op else {
            return None;
        };
        let V::Inst(cmp) = c else { return None };
        let Op::Cmp(p, s, k32) = self.insts[cmp as usize].op else {
            return None;
        };
        if self.int_k(k32) != Some((32, 32)) {
            return None;
        }
        let ones = |v: V| self.int_k(v) == Some((32, 0xffff_ffff));
        let mask_of_s = |v: V| self.low_mask_of(v).is_some_and(|m| m == s || self.is_m31_of(m, s));
        let op = match p {
            pred::IUGE if ones(t) && mask_of_s(f) => Op::Select(c, k32, s),
            pred::IULT if ones(f) && mask_of_s(t) => Op::Select(c, s, k32),
            _ => return None,
        };
        self.rewrite(i, op, changed)
    }

    pub(super) fn is_speculatable_pure_call(&self, name: &str, args: &[V]) -> bool {
        let base = name.split('.').next().unwrap_or(name);
        let const_opcode = || match args.first() {
            Some(&V::Const(c)) => match self.consts.get(c as usize) {
                Some((_, Const::Int(op))) => Some(*op),
                _ => None,
            },
            _ => None,
        };
        match base {
            "unary" => matches!(const_opcode(), Some(6..=30)),
            "binary" => matches!(const_opcode(), Some(35..=40)),
            "unaryBits"
            | "tertiary"
            | "quaternary"
            | "isSpecialFloat"
            | "legacyF16ToF32"
            | "legacyF32ToF16"
            | "bitcastI16toF16"
            | "bitcastF16toI16"
            | "makeDouble"
            | "splitDouble"
            | "dot2AddHalf"
            | "dot2"
            | "dot3"
            | "dot4" => true,
            _ => false,
        }
    }

    pub(super) fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g)
                        if self.globals[g as usize].init.is_some() && !self.globals[g as usize].mutable =>
                    {
                        Effect::Pure
                    }
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    fn hoistable_index(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, _, _) => false,
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, amount) => self
                .int_k(*amount)
                .zip(self.int_bits(self.insts[i as usize].ty))
                .is_some_and(|((_, k), bits)| k < u64::from(bits)),
            Op::Bin(..) | Op::Cast(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                let full = self.funcs[*f as usize].name.as_str();
                let name = full.strip_prefix("dx.op.").unwrap_or(full);
                match name {
                    name if name.starts_with("cbufferLoadLegacy") => false,
                    name if name.starts_with("createHandleForLib")
                        || name == "createHandleFromBinding" =>
                    {
                        true
                    }
                    "binary.i32" => args
                        .first()
                        .and_then(|&op| self.int_k(op))
                        .is_some_and(|(_, op)| matches!(op, 37..=40)),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub(crate) fn defined_anywhere(&self, i: u32) -> bool {
        let inst = &self.insts[i as usize];
        match (&inst.op, self.int_bits(inst.ty)) {
            (Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..), Some(_)) => false,
            (Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, by), Some(bits)) => self.shift_below(*by, bits),
            (Op::Load(_), _) => false,
            _ => true,
        }
    }

    fn handle_sig(
        &self,
        v: V,
        rem_depth: u8,
        memo: &mut FxHashMap<u32, HandleSig>,
        remaining: &mut usize,
    ) -> Option<HandleSig> {
        if let V::Inst(op) = v
            && rem_depth > 0
            && self.hoistable_index(op)
        {
            if let Some(cached) = memo.get(&op) {
                *remaining = remaining.checked_sub(cached.nodes())?;
                return Some(cached.clone());
            }
            let sig = self.inst_handle_sig_bounded(op, rem_depth - 1, memo, remaining)?;
            memo.insert(op, sig.clone());
            return Some(sig);
        }
        *remaining = remaining.checked_sub(1)?;
        Some(match v {
            V::Global(g) => HandleSig::Global(g),
            V::Func(f) => HandleSig::Func(f),
            V::Const(c) => match self.int_k(v) {
                Some((bits, k)) => HandleSig::Int(bits, k),
                None => HandleSig::Const(c),
            },
            V::Inst(op) => HandleSig::Inst(op),
        })
    }

    fn inst_handle_sig(
        &self,
        i: u32,
        rem_depth: u8,
        memo: &mut FxHashMap<u32, HandleSig>,
    ) -> Option<HandleSig> {
        self.inst_handle_sig_bounded(i, rem_depth, memo, &mut 256)
    }

    fn inst_handle_sig_bounded(
        &self,
        i: u32,
        rem_depth: u8,
        memo: &mut FxHashMap<u32, HandleSig>,
        remaining: &mut usize,
    ) -> Option<HandleSig> {
        *remaining = remaining.checked_sub(1)?;
        let inst = &self.insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                let mut sa = self.handle_sig(*a, rem_depth, memo, remaining)?;
                let mut sb = self.handle_sig(*b, rem_depth, memo, remaining)?;
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                if commutes && sb < sa {
                    std::mem::swap(&mut sa, &mut sb);
                }
                HandleSig::Bin(*op as u8, inst.ty, Box::new(sa), Box::new(sb))
            }
            Op::Cast(op, a) => {
                let sa = self.handle_sig(*a, rem_depth, memo, remaining)?;
                HandleSig::Cast(*op as u8, inst.ty, Box::new(sa))
            }
            Op::Extract(a, n) => {
                let sa = self.handle_sig(*a, rem_depth, memo, remaining)?;
                HandleSig::Extract(Box::new(sa), *n)
            }
            Op::Call(f, args) => {
                let mut sargs = Vec::with_capacity(args.len());
                for &a in args {
                    sargs.push(self.handle_sig(a, rem_depth, memo, remaining)?);
                }
                HandleSig::Call(*f, sargs)
            }
            _ => return None,
        })
    }

    fn min_handle_depth(
        &self,
        v: V,
        rem_depth: u8,
        def_block: &[usize],
        depth: &[usize],
        memo: &mut FxHashMap<u32, Option<usize>>,
    ) -> Option<usize> {
        let V::Inst(op) = v else {
            return Some(0);
        };
        let b = def_block[op as usize];
        if b == usize::MAX {
            return None;
        }
        if rem_depth == 0 || !self.hoistable_index(op) {
            return Some(depth[b]);
        }
        if let Some(&cached) = memo.get(&op) {
            return cached;
        }
        let mut need = Some(0usize);
        for_each_operand(&self.insts[op as usize].op, |child| {
            let Some(cur) = need else { return };
            need = self
                .min_handle_depth(child, rem_depth - 1, def_block, depth, memo)
                .map(|d| cur.max(d));
        });
        memo.insert(op, need);
        need
    }

    fn hoist_handles(&mut self) -> bool {
        if self.blocks.len() <= 1 {
            return false;
        }
        let Some(heap) = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.createHandleFromHeap")
        else {
            return false;
        };
        let heap = heap as u32;
        let annotate = self.funcs.iter().position(|f| f.name == "dx.op.annotateHandle");
        let uniform = |m: &Self, i: u32| {
            matches!(&m.insts[i as usize].op, Op::Call(f, args)
                if *f == heap && args.len() >= 4 && m.int_k(args[3]).is_some_and(|(_, k)| k == 0))
        };
        if !self
            .blocks
            .iter()
            .any(|b| b.body.iter().any(|&i| uniform(self, i)))
        {
            return false;
        }
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut depth = vec![0usize; n];
        let mut stack = vec![0usize];
        while let Some(b) = stack.pop() {
            for &c in &tree.children[b] {
                depth[c] = depth[b] + 1;
                stack.push(c);
            }
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
        }
        let words = (n + 63) / 64;
        let mut loops: Vec<(usize, Vec<u64>)> = Vec::new();
        for &b in &tree.order {
            for &h in successors(self.blocks[b].term).iter() {
                if !dominates(&tree.idom, h, b) {
                    continue;
                }
                let at = match loops.iter().position(|l| l.0 == h) {
                    Some(at) => at,
                    None => {
                        let mut blocks = vec![0u64; words];
                        blocks[h / 64] |= 1u64 << (h % 64);
                        loops.push((h, blocks));
                        loops.len() - 1
                    }
                };
                let mut lstack = vec![b];
                while let Some(x) = lstack.pop() {
                    let bit = 1u64 << (x % 64);
                    if loops[at].1[x / 64] & bit == 0 {
                        loops[at].1[x / 64] |= bit;
                        lstack.extend(tree.preds[x].iter().copied());
                    }
                }
            }
        }
        let common = |mut a: usize, mut b: usize| {
            while depth[a] > depth[b] {
                a = tree.idom[a];
            }
            while depth[b] > depth[a] {
                b = tree.idom[b];
            }
            while a != b {
                a = tree.idom[a];
                b = tree.idom[b];
            }
            a
        };

        let mut handles: Vec<(u32, usize, HandleSig)> = Vec::new();
        let mut groups: FxHashMap<HandleSig, usize> = FxHashMap::default();
        let mut sig_memo: FxHashMap<u32, HandleSig> = FxHashMap::default();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if uniform(self, i)
                    && let Some(sig) = self.inst_handle_sig(i, 16, &mut sig_memo)
                {
                    groups
                        .entry(sig.clone())
                        .and_modify(|dom| *dom = common(*dom, b))
                        .or_insert(b);
                    handles.push((i, b, sig));
                }
            }
        }
        if handles.is_empty() {
            return false;
        }

        let cap_handle_hoist = self.cap_heap_handle_hoist && handles.len() > 10;
        let mut handles_in_blk = vec![0usize; n];
        if cap_handle_hoist {
            for &b in &tree.order {
                handles_in_blk[b] = self.blocks[b]
                    .body
                    .iter()
                    .filter(|&&i| matches!(&self.insts[i as usize].op, Op::Call(f, _) if *f == heap))
                    .count();
            }
        }

        let mut depth_memo: FxHashMap<u32, Option<usize>> = FxHashMap::default();
        let handle_min_depth = |h: u32, memo: &mut FxHashMap<u32, Option<usize>>| -> Option<usize> {
            let mut need = Some(0usize);
            for_each_operand(&self.insts[h as usize].op, |child| {
                let Some(cur) = need else { return };
                need = self
                    .min_handle_depth(child, 16, &def_block, &depth, memo)
                    .map(|d| cur.max(d));
            });
            need
        };

        let mut goals: Vec<Option<usize>> = vec![None; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let tighten = |goals: &mut [Option<usize>], inst: u32, cand: usize| -> bool {
            match goals[inst as usize] {
                Some(old) if depth[cand] >= depth[old] => false,
                _ => {
                    goals[inst as usize] = Some(cand);
                    true
                }
            }
        };

        for (h, b, sig) in handles {
            let Some(min_d) = handle_min_depth(h, &mut depth_memo) else {
                continue;
            };
            let mut goal: Option<usize> = None;
            if let Some(&lca) = groups.get(&sig)
                && min_d <= depth[lca]
                && depth[lca] < depth[b]
            {
                goal = Some(lca);
            }
            for (header, in_loop) in &loops {
                if in_loop[b / 64] & (1u64 << (b % 64)) == 0 || *header == 0 {
                    continue;
                }
                let exit_dom = tree.idom[*header];
                if exit_dom != usize::MAX
                    && min_d <= depth[exit_dom]
                    && depth[exit_dom] < depth[b]
                    && goal.is_none_or(|g| depth[exit_dom] < depth[g])
                {
                    goal = Some(exit_dom);
                }
            }
            if let Some(g) = goal {
                if cap_handle_hoist {
                    let delta = depth[b].saturating_sub(depth[g]);
                    if g == 0 || delta > 2 || handles_in_blk[g] >= 6 {
                        continue;
                    }
                }
                if tighten(&mut goals, h, g) {
                    if cap_handle_hoist {
                        handles_in_blk[g] += 1;
                    }
                    work.push(h);
                }
            }
        }
        if work.is_empty() {
            return false;
        }
        if let Some(annotate) = annotate {
            for &b in &tree.order {
                for &i in &self.blocks[b].body {
                    if let Op::Call(f, args) = &self.insts[i as usize].op
                        && *f as usize == annotate
                        && let Some(&V::Inst(h)) = args.get(1)
                        && let Some(g) = goals[h as usize]
                    {
                        tighten(&mut goals, i, g);
                    }
                }
            }
        }
        while let Some(i) = work.pop() {
            let Some(g) = goals[i as usize] else { continue };
            for_each_operand(&self.insts[i as usize].op, |v| {
                let V::Inst(op) = v else { return };
                if def_block[op as usize] == usize::MAX || !self.hoistable_index(op) {
                    return;
                }
                if tighten(&mut goals, op, g) {
                    work.push(op);
                }
            });
        }
        let mut moved = false;
        for &b in &tree.order {
            if b == 0 {
                continue;
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                let Some(mut target) = goals[i as usize] else {
                    kept.push(i);
                    continue;
                };
                let mut ok = true;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    let V::Inst(op) = v else { return };
                    match def_block[op as usize] {
                        usize::MAX => ok = false,
                        ob if depth[ob] > depth[target] => target = ob,
                        _ => {}
                    }
                });
                if !ok
                    || target == b
                    || depth[target] >= depth[b]
                    || !dominates(&tree.idom, target, b)
                {
                    kept.push(i);
                    continue;
                }
                self.blocks[target].body.push(i);
                def_block[i as usize] = target;
                moved = true;
            }
            self.blocks[b].body = kept;
        }
        moved
    }
    fn stores_to_buffers(&self) -> bool {
        let is_store: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        if !is_store.iter().any(|&s| s) {
            return false;
        }
        self.blocks.iter().flat_map(|blk| &blk.body).any(|&i| {
            matches!(self.insts[i as usize].op, Op::Call(f, _) if is_store[f as usize])
        })
    }

    fn fixed_funcs(&self) -> FixedFuncs {
        let mut buf_load = Vec::with_capacity(self.funcs.len());
        let mut annotate = None;
        let mut binding = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let name = f.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            buf_load.push(short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"));
            if name == "dx.op.annotateHandle" {
                annotate = Some(idx as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                binding = Some(idx as u32);
            }
        }
        FixedFuncs { buf_load, annotate, binding }
    }

    fn fixed_read(&self, i: u32, every: bool, ff: &FixedFuncs) -> bool {
        let call = |v: V, expected_fn: Option<u32>| -> Option<&[V]> {
            let target = expected_fn?;
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (*f == target).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if !ff.buf_load[*f as usize] {
            return false;
        }
        if every {
            return true;
        }
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, ff.annotate)?;
            let made = call(*annotated.get(1)?, ff.binding)?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            Some(tables.contains(&field(0)?) && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    fn heap_index_kinds(&self) -> Vec<u8> {
        if !self.funcs.iter().any(|f| f.name.starts_with("dx.op.createHandleFromHeap")) {
            return Vec::new();
        }
        let mut kinds = vec![0u8; self.insts.len()];
        for inst in &self.insts {
            let Op::Call(f, args) = &inst.op else { continue };
            if !self.funcs[*f as usize].name.starts_with("dx.op.createHandleFromHeap") {
                continue;
            }
            let (Some(&V::Inst(index)), Some(&flag)) = (args.get(1), args.get(3)) else {
                continue;
            };
            kinds[index as usize] |= match self.int_k(flag) {
                Some((_, 0)) => UNIFORM_INDEX,
                _ => NON_UNIFORM_INDEX,
            };
        }
        kinds
    }

    fn raw_srv_load(&self, i: u32) -> Option<(u32, &[V], V)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad.") {
            return None;
        }
        let V::Inst(handle) = *args.get(1)? else {
            return None;
        };
        let Op::Call(annotate, a) = &self.insts[handle as usize].op else {
            return None;
        };
        if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
            return None;
        }
        let V::Const(props) = *a.get(2)? else {
            return None;
        };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else {
            return None;
        };
        let src = *a.get(1)?;
        (self.int_k(V::Const(*words.first()?)) == Some((32, 11))).then_some((*f, args.as_slice(), src))
    }

    fn raw_srv_key(&self, i: u32, region: usize) -> Option<DomLoadKey> {
        let (f, args, src) = self.raw_srv_load(i)?;
        let mut parts = Vec::with_capacity(args.len());
        for (k, &v) in args.iter().enumerate() {
            parts.push(if k == 1 { src } else { v });
        }
        Some(DomLoadKey {
            region,
            f,
            args: parts,
        })
    }

    fn memory_regions(&self, tree: &Tree, effects: &[Effect]) -> Vec<usize> {
        let n = self.blocks.len();
        let mut entry: Vec<_> = (0..n).collect();
        let mut exit = vec![None; n];
        for &b in &tree.order {
            if let Some((&p, rest)) = tree.preds[b].split_first()
                && let Some(region) = exit[p]
                && rest.iter().all(|&p| exit[p] == Some(region))
            {
                entry[b] = region;
            }
            exit[b] = Some(
                self.blocks[b]
                    .body
                    .iter()
                    .rev()
                    .find(|&&i| self.class(effects, i) == Effect::Writes)
                    .map_or(entry[b], |&i| n + i as usize),
            );
        }
        entry
    }

    fn barrier_mode(&self, inst_idx: u32) -> Option<u32> {
        let Op::Call(f, args) = &self.insts[inst_idx as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.barrier"
            && let Some(&mode) = args.get(1)
            && let Some((_, bits)) = self.int_k(mode)
        {
            return Some(bits as u32);
        }
        None
    }

    fn dedup_barriers(&mut self, effects: &[Effect]) -> bool {
        let mut any = false;
        for b in 0..self.blocks.len() {
            if self.blocks[b].body.len() < 2 {
                continue;
            }
            let mut body = std::mem::take(&mut self.blocks[b].body);
            let mut keep = vec![true; body.len()];
            let mut last: Option<(usize, u32)> = None;
            let mut changed = false;
            for (pos, &inst_idx) in body.iter().enumerate() {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if let Some((prev_pos, prev_mode)) = last {
                        if (prev_mode & mode) == mode {
                            keep[pos] = false;
                            changed = true;
                        } else if (prev_mode & mode) == prev_mode {
                            keep[prev_pos] = false;
                            last = Some((pos, mode));
                            changed = true;
                        } else {
                            last = Some((pos, mode));
                        }
                    } else {
                        last = Some((pos, mode));
                    }
                } else if matches!(self.class(effects, inst_idx), Effect::Reads | Effect::Writes) {
                    last = None;
                }
            }
            if changed {
                let mut k = 0;
                body.retain(|_| {
                    let r = keep[k];
                    k += 1;
                    r
                });
                any = true;
            }
            self.blocks[b].body = body;
        }
        any
    }

    fn narrow_barrier_modes(&mut self, effects: &[Effect]) -> bool {
        let nb = self.blocks.len();
        if nb == 0 {
            return false;
        }
        let is_uav_write = |inst_idx: u32| -> bool {
            let Op::Call(f, _) = self.insts[inst_idx as usize].op else {
                return false;
            };
            self.funcs[f as usize].name != "dx.op.barrier"
                && self.class(effects, inst_idx) == Effect::Writes
        };
        let mut has_any_uav_barrier = false;
        let mut block_writes = vec![false; nb];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &inst_idx in &blk.body {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if mode & 6 != 0 {
                        has_any_uav_barrier = true;
                    }
                } else if is_uav_write(inst_idx) {
                    block_writes[b] = true;
                }
            }
        }
        if !has_any_uav_barrier {
            return false;
        }
        let mut in_dirty = vec![false; nb];
        let mut out_dirty = block_writes.clone();
        let mut queue: Vec<usize> = (0..nb).filter(|&b| out_dirty[b]).collect();
        while let Some(b) = queue.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if s < nb && !in_dirty[s] {
                    in_dirty[s] = true;
                    if !out_dirty[s] {
                        out_dirty[s] = true;
                        queue.push(s);
                    }
                }
            }
        }
        let mut to_narrow: Vec<(u32, u32)> = Vec::new();
        for (b, blk) in self.blocks.iter().enumerate() {
            let mut dirty = in_dirty[b];
            for &inst_idx in &blk.body {
                if let Some(mode) = self.barrier_mode(inst_idx) {
                    if !dirty && (mode & 6) != 0 {
                        let narrowed = mode & !6;
                        if narrowed != 0 {
                            to_narrow.push((inst_idx, narrowed));
                        }
                    }
                } else if is_uav_write(inst_idx) {
                    dirty = true;
                }
            }
        }
        if to_narrow.is_empty() {
            return false;
        }
        for (inst_idx, narrowed) in to_narrow {
            let mode_v = self.i32(narrowed);
            if let Op::Call(_, ref mut args) = self.insts[inst_idx as usize].op
                && args.len() > 1
            {
                args[1] = mode_v;
            }
        }
        true
    }

    fn cbuf_low_bits_zero(&self, v: V, count: u32, depth: u32) -> bool {
        if count == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k.trailing_zeros() >= count;
        }
        if depth == 0 {
            return false;
        }
        let aligned = |x| self.cbuf_low_bits_zero(x, count, depth - 1);
        let mul_aligned = |a: V, b: V| -> bool {
            let tz = |x: V| -> u32 {
                if let Some((_, k)) = self.int_k(x) {
                    k.trailing_zeros()
                } else if let Some(&Op::Bin(Bin::Shl, _, s)) = self.op_of(x)
                    && let Some((bits, sv)) = self.int_k(s)
                    && sv < u64::from(bits)
                {
                    sv as u32
                } else {
                    0
                }
            };
            let ca = tz(a);
            if ca >= count {
                return true;
            }
            let cb = tz(b);
            if cb >= count || ca.saturating_add(cb) >= count {
                return true;
            }
            if ca > 0 && self.cbuf_low_bits_zero(b, count - ca, depth - 1) {
                return true;
            }
            if cb > 0 && self.cbuf_low_bits_zero(a, count - cb, depth - 1) {
                return true;
            }
            aligned(a) || aligned(b)
        };
        match self.op_of(v) {
            Some(&Op::Bin(Bin::Shl, x, s)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits) && self.cbuf_low_bits_zero(x, count.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::Mul, a, b)) => mul_aligned(a, b),
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b))
            | Some(&Op::Select(_, a, b)) => aligned(a) && aligned(b),
            Some(&Op::Bin(Bin::And, a, b)) => aligned(a) || aligned(b),
            Some(Op::Call(f, args)) => {
                let name = self.funcs[*f as usize].name.as_str();
                if name == "dx.op.tertiary.i32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_value(opcode) == Some(49)
                {
                    mul_aligned(a, b) && aligned(c)
                } else if name == "dx.op.waveReadLaneFirst.i32"
                    && let Some(&x) = args.get(1)
                {
                    aligned(x)
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn split_wrapping_sum(&self, at: V, depth: u32, terms: &mut Vec<V>, offset: &mut u32) {
        if let Some((32, k)) = self.int_k(at) {
            *offset = offset.wrapping_add(k as u32);
            return;
        }
        if depth != 0 {
            match self.op_of(at) {
                Some(&Op::Bin(Bin::Add, a, b)) => {
                    self.split_wrapping_sum(a, depth - 1, terms, offset);
                    return self.split_wrapping_sum(b, depth - 1, terms, offset);
                }
                Some(&Op::Bin(Bin::Or, a, b)) => {
                    for (base, literal) in [(a, b), (b, a)] {
                        if let Some((32, k)) = self.int_k(literal)
                            && self.cbuf_low_bits_zero(base, u64::BITS - k.leading_zeros(), 6)
                        {
                            *offset = offset.wrapping_add(k as u32);
                            return self.split_wrapping_sum(base, depth - 1, terms, offset);
                        }
                    }
                }
                _ => {}
            }
        }
        terms.push(at);
    }

    fn row_aligned_address(&self, at: V) -> Option<(Vec<V>, u32)> {
        if self.int_bits(self.type_of(at)) != Some(32) {
            return None;
        }
        let mut terms = Vec::new();
        let mut offset = 0u32;
        self.split_wrapping_sum(at, 6, &mut terms, &mut offset);
        if terms.is_empty() || !terms.iter().all(|&t| self.cbuf_low_bits_zero(t, 4, 6)) {
            return None;
        }
        terms.sort_unstable();
        Some((terms, offset))
    }

    fn fuse_cbuffer_rows(&mut self, cross_block: bool) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let is_row_read: Vec<bool> =
            self.funcs.iter().map(|f| f.name.starts_with("dx.op.cbufferLoadLegacy.")).collect();
        if !is_row_read.iter().any(|&r| r) {
            return false;
        }
        let tree = self.dominator_tree();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut seen: FxHashMap<(u32, V, Vec<V>, u32), Vec<(u32, usize)>> = FxHashMap::default();
        let mut dwords: Vec<(u32, u32)> = Vec::new();
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                match &self.insts[i as usize].op {
                    Op::Call(f, args) if self.funcs[*f as usize].name == "dx.op.tertiary.i32" => {
                        if let &[opcode, width, by, at] = args.as_slice()
                            && self.int_k(opcode) == Some((32, 52))
                            && self.int_k(width) == Some((32, 2))
                            && self.int_k(by) == Some((32, 2))
                            && let Some((_, offset)) = self.row_aligned_address(at)
                        {
                            dwords.push((i, (offset >> 2) & 3));
                        }
                    }
                    Op::Call(f, args) if is_row_read[*f as usize] => {
                        let &[_, handle, row] = args.as_slice() else {
                            continue;
                        };
                        let at = match self.op_of(row) {
                            Some(&Op::Bin(Bin::LShr, at, by)) if self.int_k(by) == Some((32, 4)) => at,
                            Some(Op::Call(g, a))
                                if self.funcs[*g as usize].name == "dx.op.tertiary.i32"
                                    && a.len() == 4
                                    && self.int_k(a[0]) == Some((32, 52))
                                    && self.int_k(a[1]) == Some((32, 28))
                                    && self.int_k(a[2]) == Some((32, 4)) =>
                            {
                                a[3]
                            }
                            _ => continue,
                        };
                        let Some((terms, offset)) = self.row_aligned_address(at) else {
                            continue;
                        };
                        let reads = seen.entry((*f, handle, terms, offset >> 4)).or_default();
                        let earlier = reads
                            .iter()
                            .find(|&&(_, at)| at == b || (cross_block && dominates(&tree.idom, at, b)));
                        match earlier {
                            Some(&(first, _)) => repl[i as usize] = Some(V::Inst(first)),
                            None => reads.push((i, b)),
                        }
                    }
                    &Op::Bin(Bin::And, x, y) => {
                        let (shifted, mask) = if self.int_k(y).is_some() { (x, y) } else { (y, x) };
                        if self.int_k(mask) != Some((32, 3)) {
                            continue;
                        }
                        let Some(&Op::Bin(Bin::LShr, at, by)) = self.op_of(shifted) else {
                            continue;
                        };
                        if self.int_k(by) != Some((32, 2)) {
                            continue;
                        }
                        if let Some((_, offset)) = self.row_aligned_address(at) {
                            dwords.push((i, (offset >> 2) & 3));
                        }
                    }
                    _ => {}
                }
            }
        }
        for (i, dword) in dwords {
            if repl[i as usize].is_none() {
                repl[i as usize] = Some(self.i32(dword));
            }
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        true
    }

    fn rewrite_values(&mut self, repl: &[Option<V>]) {
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(repl, v));
            }
        }
    }

    fn merge(&mut self, passes: u32, effects: &[Effect], tree: &Tree) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut index_kinds = self.heap_index_kinds();
        let kinds_apart = |kinds: &[u8], i: u32, first: V| {
            if kinds.is_empty() {
                return false;
            }
            let V::Inst(f) = first else { return false };
            let (a, b) = (kinds[i as usize], kinds[f as usize]);
            a != 0 && b != 0 && a | b != a && a | b != b
        };
        let mut alt_known: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_known_undo: Vec<(u32, u8)> = Vec::new();
        let mut alt_read: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let mut alt_joins: FxHashMap<(u32, u8), u32> = FxHashMap::default();
        let fixed = (passes & FIXED != 0).then(|| (!self.stores_to_buffers(), self.fixed_funcs()));
        let regions = (passes & DOM_LOADS != 0).then(|| self.memory_regions(&tree, effects));
        let mut known_dom_loads: FxHashMap<DomLoadKey, V> = FxHashMap::default();
        let mut dom_loads_undo: Vec<DomLoadKey> = Vec::new();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            if kinds_apart(&index_kinds, p, v) {
                                continue;
                            }
                            if let V::Inst(i) = v
                                && !index_kinds.is_empty()
                            {
                                index_kinds[i as usize] |= index_kinds[p as usize];
                            }
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        let mut known = InstSet::default();
        let mut known_undo: Vec<(u64, u32)> = Vec::new();
        let mut read = InstSet::default();
        let mut facts = Facts::new(self.insts.len());
        let mut joins: FxHashMap<Vec<(usize, V)>, V> = FxHashMap::default();
        let mut key: Vec<(usize, V)> = Vec::new();
        let mut spare_keys: Vec<Vec<(usize, V)>> = Vec::new();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, usize, usize, usize, usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(known_mark, dom_mark, bits_mark, cmp_mark, alt_mark) => {
                    for (hash, idx) in known_undo.drain(known_mark..) {
                        known.remove(hash, idx);
                    }
                    for key in dom_loads_undo.drain(dom_mark..) {
                        known_dom_loads.remove(&key);
                    }
                    for key in alt_known_undo.drain(alt_mark..) {
                        alt_known.remove(&key);
                    }
                    for idx in facts.bits_undo.drain(bits_mark..) {
                        facts.bits[idx as usize] = 0;
                    }
                    for k in facts.compares_undo.drain(cmp_mark..) {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            let known_mark = known_undo.len();
            let dom_mark = dom_loads_undo.len();
            let bits_mark = facts.bits_undo.len();
            let cmp_mark = facts.compares_undo.len();
            let alt_mark = alt_known_undo.len();
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(&repl, c, b == t, &mut facts, 8);
            }
            let has_bits = !facts.bits_undo.is_empty();
            let known_bit = |facts_bits: &[u8], v: V| match v {
                V::Inst(idx) => match facts_bits[idx as usize] {
                    2 => yes,
                    1 => no,
                    _ => v,
                },
                _ => v,
            };
            let mut region = regions.as_ref().map_or(0, |r| r[b]);
            read.clear();
            alt_read.clear();
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                spare_keys.extend(joins.drain().map(|(k, _)| k));
                alt_joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    key.clear();
                    for &(v, from) in incoming {
                        key.push((from, resolve(&repl, v)));
                    }
                    key.sort_unstable();
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&key) {
                        Some(&first) if !kinds_apart(&index_kinds, p, first) => {
                            if let V::Inst(f) = first
                                && !index_kinds.is_empty()
                            {
                                index_kinds[f as usize] |= index_kinds[p as usize];
                            }
                            repl[p as usize] = Some(first);
                            changed = true;
                        }
                        Some(&first) => {
                            let V::Inst(f) = first else { unreachable!() };
                            let slot = (f, index_kinds[p as usize]);
                            match alt_joins.get(&slot) {
                                Some(&r) => {
                                    repl[p as usize] = Some(V::Inst(r));
                                    changed = true;
                                }
                                None => {
                                    alt_joins.insert(slot, p);
                                }
                            }
                        }
                        None => {
                            let next = spare_keys.pop().unwrap_or_default();
                            joins.insert(std::mem::replace(&mut key, next), V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    if !has_bits {
                        return v;
                    }
                    let bit = known_bit(&facts.bits, v);
                    changed |= bit != v;
                    bit
                });
                if !facts.compares.is_empty()
                    && let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&canonical_cmp(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0 && (crate::emit::host_nvidia() || !self.size_query(i)),
                    Effect::Reads => fixed
                        .as_ref()
                        .is_some_and(|(every, ff)| self.fixed_read(i, *every, ff)),
                    _ => false,
                };
                if unchanging {
                    match known.get_or_insert(&self.insts, &self.types, i) {
                        Lookup::Hit(first) if !kinds_apart(&index_kinds, i, first) => {
                            if let V::Inst(f) = first
                                && !index_kinds.is_empty()
                            {
                                index_kinds[f as usize] |= index_kinds[i as usize];
                            }
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                        Lookup::Hit(first) => {
                            let V::Inst(f) = first else { unreachable!() };
                            let slot = (f, index_kinds[i as usize]);
                            if let Some(&r) = alt_known.get(&slot) {
                                repl[i as usize] = Some(V::Inst(r));
                                changed = true;
                                continue;
                            }
                            alt_known.insert(slot, i);
                            alt_known_undo.push(slot);
                        }
                        Lookup::Inserted(hash) => known_undo.push((hash, i)),
                        Lookup::Unkeyable => {}
                    }
                } else if regions.is_some()
                    && class == Effect::Reads
                    && let Some(key) = self.raw_srv_key(i, region)
                {
                    if let Some(&first) = known_dom_loads.get(&key) {
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    known_dom_loads.insert(key.clone(), V::Inst(i));
                    dom_loads_undo.push(key);
                }
                if passes & LOADS != 0
                    && matches!(class, Effect::Reads | Effect::Lanes)
                    && let Lookup::Hit(first) = read.get_or_insert(&self.insts, &self.types, i)
                {
                    if !kinds_apart(&index_kinds, i, first) {
                        if let V::Inst(f) = first
                            && !index_kinds.is_empty()
                        {
                            index_kinds[f as usize] |= index_kinds[i as usize];
                        }
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                    let V::Inst(f) = first else { unreachable!() };
                    let slot = (f, index_kinds[i as usize]);
                    if let Some(&r) = alt_read.get(&slot) {
                        repl[i as usize] = Some(V::Inst(r));
                        changed = true;
                        continue;
                    }
                    alt_read.insert(slot, i);
                }
                if class == Effect::Writes {
                    region = self.blocks.len() + i as usize;
                    read.clear();
                    alt_read.clear();
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = resolve(&repl, c);
                let c = if has_bits { known_bit(&facts.bits, c) } else { c };
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(known_mark, dom_mark, bits_mark, cmp_mark, alt_mark));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    fn branch_on_plain_conditions(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(mut c, mut t, mut f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            let mut plain = false;
            while let Some(x) = self.bool_not(c) {
                c = x;
                std::mem::swap(&mut t, &mut f);
                plain = true;
            }
            if plain {
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
                changed = true;
            }
        }
        changed
    }

    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    fn simplify_cfg(&mut self, reached: Option<Vec<bool>>) -> bool {
        let n = self.blocks.len();
        if n <= 1 {
            return false;
        }
        let mut reached = reached.unwrap_or_else(|| self.reached());
        let mut pred_count = vec![0usize; n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                pred_count[s] += 1;
            }
        }
        let resolve_opt = |repl: &[Option<V>], v: V| -> V {
            if repl.is_empty() { v } else { resolve(repl, v) }
        };
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut phi_marks: Vec<u32> = Vec::new();
        let mut phi_gen = 0u32;
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &p in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut vals = incoming
                        .iter()
                        .filter(|&&(_, from)| from == b)
                        .map(|&(v, _)| resolve_opt(&repl, v));
                    if let Some(first) = vals.next()
                        && !vals.all(|v| v == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, from)| {
                            if from == b {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            for a in 0..n {
                if !reached[a] {
                    continue;
                }
                while let Some(Term::Br(b)) = self.blocks[a].term {
                    if b == 0 || b == a || pred_count[b] != 1 {
                        break;
                    }
                    let mut phi_vals: Vec<(u32, V)> = Vec::new();
                    let mut ok = true;
                    if !self.blocks[b].phis.is_empty() {
                        if phi_marks.is_empty() {
                            phi_marks.resize(self.insts.len(), 0);
                        }
                        phi_gen += 1;
                        for &pid in &self.blocks[b].phis {
                            phi_marks[pid as usize] = phi_gen;
                        }
                    }
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            ok = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, from)| from == a)
                            .map(|&(v, _)| resolve_opt(&repl, v));
                        let Some(first) = from_a.next() else {
                            ok = false;
                            break;
                        };
                        if !from_a.all(|v| v == first) {
                            ok = false;
                            break;
                        }
                        if let V::Inst(id) = first {
                            if phi_marks[id as usize] == phi_gen {
                                ok = false;
                                break;
                            }
                            #[cfg(debug_assertions)]
                            debug_assert!(
                                !self.blocks[b].body.contains(&id),
                                "coalesced block {b} phi references instruction {id} in its own body"
                            );
                        }
                        phi_vals.push((p, first));
                    }
                    if !ok {
                        break;
                    }
                    if !phi_vals.is_empty() && repl.is_empty() {
                        repl.resize(self.insts.len(), None);
                    }
                    for (p, v) in phi_vals {
                        repl[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = std::mem::take(&mut self.blocks[b].body);
                    let b_term = self.blocks[b].term.take();
                    self.blocks[b].phis.clear();
                    self.blocks[a].body.extend(b_body);
                    self.blocks[a].term = b_term;
                    reached[b] = false;
                    pred_count[b] = 0;

                    let succs = successors(b_term);
                    for (idx, &s) in succs.iter().enumerate() {
                        if succs[..idx].contains(&s) {
                            continue;
                        }
                        for &q in &self.blocks[s].phis {
                            if let Op::Phi(incoming) = &mut self.insts[q as usize].op {
                                for (_, from) in incoming.iter_mut() {
                                    if *from == b {
                                        *from = a;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            let mut thread_next = vec![None; n];
            for e in 1..n {
                if reached[e]
                    && self.blocks[e].phis.is_empty()
                    && self.blocks[e].body.is_empty()
                    && let Some(Term::Br(t)) = self.blocks[e].term
                    && t != 0
                    && t != e
                    && self.blocks[t].phis.is_empty()
                {
                    thread_next[e] = Some(t);
                }
            }
            let mut state = vec![0u8; n];
            state[0] = 2;
            let mut dest: Vec<usize> = (0..n).collect();
            let mut stack: Vec<usize> = Vec::new();
            for start in 1..n {
                if state[start] != 0 || thread_next[start].is_none() {
                    state[start] = 2;
                    continue;
                }
                stack.clear();
                let mut cur = start;
                let final_dest = loop {
                    if state[cur] == 2 {
                        break dest[cur];
                    }
                    if state[cur] == 1 {
                        let cyc_start =
                            stack.iter().position(|&b| b == cur).expect("cycle node on stack");
                        let rep = stack[cyc_start..]
                            .iter()
                            .copied()
                            .min_by_key(|&b| (pred_count[b] <= 1, b))
                            .expect("non-empty cycle");
                        if let Some(old_next) = thread_next[rep].take() {
                            self.blocks[rep].term = Some(Term::Br(rep));
                            pred_count[old_next] -= 1;
                            pred_count[rep] += 1;
                            round = true;
                            any_changed = true;
                        }
                        break rep;
                    }
                    if let Some(nxt) = thread_next[cur] {
                        state[cur] = 1;
                        stack.push(cur);
                        cur = nxt;
                    } else {
                        state[cur] = 2;
                        dest[cur] = cur;
                        break cur;
                    }
                };
                for b in stack.drain(..) {
                    state[b] = 2;
                    dest[b] = final_dest;
                }
            }

            let can_single_thread = |arm: usize, target: usize, pred_count: &[usize]| -> bool {
                if arm == target || !reached[target] || pred_count[target] != 1 {
                    return false;
                }
                let mut cur = arm;
                let mut steps = 0usize;
                while cur != target {
                    if pred_count[cur] != 1 || steps >= n {
                        return false;
                    }
                    let Some(nxt) = thread_next[cur] else {
                        return false;
                    };
                    cur = nxt;
                    steps += 1;
                }
                true
            };

            for p in 0..n {
                if !reached[p] || thread_next[p].is_some() {
                    continue;
                }
                match self.blocks[p].term {
                    Some(Term::Br(dst)) => {
                        let ta = dest[dst];
                        if ta != dst {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[dst] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        }
                    }
                    Some(Term::CondBr(c, a, b)) => {
                        let (ta, tb) = (dest[a], dest[b]);
                        if ta == tb && self.blocks[ta].phis.is_empty() {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[a] -= 1;
                            pred_count[b] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        } else if ta != tb {
                            let mut na = a;
                            let mut nb = b;
                            let mut term_changed = false;
                            if a != ta && can_single_thread(a, ta, &pred_count) {
                                na = ta;
                                pred_count[a] -= 1;
                                pred_count[ta] += 1;
                                term_changed = true;
                            }
                            if b != tb && can_single_thread(b, tb, &pred_count) {
                                nb = tb;
                                pred_count[b] -= 1;
                                pred_count[tb] += 1;
                                term_changed = true;
                            }
                            if term_changed {
                                self.blocks[p].term = Some(Term::CondBr(c, na, nb));
                                round = true;
                                any_changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let reap_dead_trampolines = |blocks: &mut [super::Block],
                                         reached: &mut [bool],
                                         pred_count: &mut [usize],
                                         thread_next: &[Option<usize>],
                                         round: &mut bool,
                                         any_changed: &mut bool| {
                let mut dead_q = Vec::new();
                for e in 1..n {
                    if reached[e] && pred_count[e] == 0 && thread_next[e].is_some() {
                        dead_q.push(e);
                    }
                }
                let mut qi = 0;
                while qi < dead_q.len() {
                    let e = dead_q[qi];
                    qi += 1;
                    if !reached[e] {
                        continue;
                    }
                    if let Some(Term::Br(nxt)) = blocks[e].term {
                        reached[e] = false;
                        blocks[e].term = None;
                        pred_count[nxt] -= 1;
                        if reached[nxt] && pred_count[nxt] == 0 && thread_next[nxt].is_some() {
                            dead_q.push(nxt);
                        }
                        *round = true;
                        *any_changed = true;
                    }
                }
            };

            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            for e in 1..n {
                if !reached[e] || thread_next[e].is_none() {
                    continue;
                }
                if let Some(Term::Br(dst)) = self.blocks[e].term {
                    let ta = dest[dst];
                    if ta != dst {
                        self.blocks[e].term = Some(Term::Br(ta));
                        pred_count[dst] -= 1;
                        pred_count[ta] += 1;
                        round = true;
                        any_changed = true;
                    }
                }
            }

            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                    self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for (b, blk) in blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }

        any_changed
    }

    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    pub(super) fn drop_dead_insts(&mut self, effects: &[Effect]) -> Vec<bool> {
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        reached
    }

    fn retype_float_phis(&mut self) -> bool {
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| Ty(i as u32))
        else {
            return false;
        };
        let Some(f32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Float)
            .map(|i| Ty(i as u32))
        else {
            return false;
        };

        let n_insts = self.insts.len();
        let mut is_cand = vec![false; n_insts];
        let mut init_cands: Vec<u32> = Vec::new();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if self.insts[p as usize].ty == i32t
                    && matches!(&self.insts[p as usize].op, Op::Phi(inc) if !inc.is_empty())
                {
                    is_cand[p as usize] = true;
                    init_cands.push(p);
                }
            }
        }
        if init_cands.is_empty() {
            return false;
        }
        if !self
            .insts
            .iter()
            .any(|inst| inst.ty == f32t && matches!(&inst.op, Op::Cast(Cast::Bitcast, V::Inst(_))))
        {
            return false;
        }

        let mut non_phi_users: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_consumers: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        let mut phi_inputs: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                if let Op::Phi(inc) = &self.insts[p as usize].op {
                    for &(v, _) in inc {
                        if let V::Inst(src) = v
                            && is_cand[src as usize]
                        {
                            phi_consumers.entry(src).or_default().push(p);
                            if is_cand[p as usize] {
                                phi_inputs.entry(p).or_default().push(src);
                            }
                        }
                    }
                }
            }
            for &id in &blk.body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(src) = v
                        && is_cand[src as usize]
                    {
                        non_phi_users.entry(src).or_default().push(id);
                    }
                });
            }
        }

        let is_bitcast_f32_to_i32 = |m: &Self, v: V| -> Option<V> {
            let V::Inst(src) = v else { return None };
            match m.insts[src as usize].op {
                Op::Cast(Cast::Bitcast, f_val) if m.type_of(f_val) == f32t => Some(f_val),
                _ => None,
            }
        };
        let is_bitcast_i32_to_f32 = |m: &Self, uid: u32, pid: u32| -> bool {
            matches!(
                m.insts[uid as usize].op,
                Op::Cast(Cast::Bitcast, V::Inst(src)) if src == pid && m.insts[uid as usize].ty == f32t
            )
        };

        for &p in &init_cands {
            let ok = non_phi_users
                .get(&p)
                .is_none_or(|us| us.iter().all(|&u| is_bitcast_i32_to_f32(self, u, p)));
            if !ok {
                is_cand[p as usize] = false;
            }
        }

        let prune = |m: &Self, is_cand: &mut [bool]| {
            let mut work = std::collections::VecDeque::new();
            let mut in_q = vec![false; n_insts];
            for &p in &init_cands {
                if is_cand[p as usize] {
                    work.push_back(p);
                    in_q[p as usize] = true;
                }
            }
            while let Some(p) = work.pop_front() {
                in_q[p as usize] = false;
                if !is_cand[p as usize] {
                    continue;
                }
                let consumers_ok = phi_consumers
                    .get(&p)
                    .is_none_or(|qs| qs.iter().all(|&q| is_cand[q as usize]));
                let inputs_ok = consumers_ok
                    && match &m.insts[p as usize].op {
                        Op::Phi(inc) => inc.iter().all(|&(v, _)| match v {
                            V::Inst(src) => is_cand[src as usize] || is_bitcast_f32_to_i32(m, v).is_some(),
                            V::Const(c) => match m.consts[c as usize].1 {
                                Const::Int(bits) => {
                                    let b32 = bits as u32;
                                    !((b32 & 0x7fc0_0000) == 0x7f80_0000 && (b32 & 0x003f_ffff) != 0)
                                }
                                Const::Undef => true,
                                _ => false,
                            },
                            _ => false,
                        }),
                        _ => false,
                    };
                if !inputs_ok {
                    is_cand[p as usize] = false;
                    for &q in phi_consumers.get(&p).into_iter().flatten() {
                        if is_cand[q as usize] && !in_q[q as usize] {
                            in_q[q as usize] = true;
                            work.push_back(q);
                        }
                    }
                    for &src in phi_inputs.get(&p).into_iter().flatten() {
                        if is_cand[src as usize] && !in_q[src as usize] {
                            in_q[src as usize] = true;
                            work.push_back(src);
                        }
                    }
                }
            }
        };
        prune(self, &mut is_cand);

        let mut reaches_bitcast = vec![false; n_insts];
        let mut rq = std::collections::VecDeque::new();
        for &p in &init_cands {
            if is_cand[p as usize] && !non_phi_users.get(&p).is_none_or(Vec::is_empty) {
                reaches_bitcast[p as usize] = true;
                rq.push_back(p);
            }
        }
        while let Some(q) = rq.pop_front() {
            for &src in phi_inputs.get(&q).into_iter().flatten() {
                if is_cand[src as usize] && !reaches_bitcast[src as usize] {
                    reaches_bitcast[src as usize] = true;
                    rq.push_back(src);
                }
            }
        }
        for &p in &init_cands {
            is_cand[p as usize] &= reaches_bitcast[p as usize];
        }
        prune(self, &mut is_cand);

        let mut cand_list: Vec<u32> = init_cands
            .iter()
            .copied()
            .filter(|&p| is_cand[p as usize])
            .collect();
        if cand_list.is_empty() {
            return false;
        }
        cand_list.sort_unstable();

        let mut repl: Vec<Option<V>> = vec![None; n_insts];
        for &p in &cand_list {
            if let Some(users) = non_phi_users.get(&p) {
                for &u in users {
                    repl[u as usize] = Some(V::Inst(p));
                }
            }
        }
        let mut new_phis: Vec<(u32, Vec<(V, usize)>)> = Vec::with_capacity(cand_list.len());
        for &p in &cand_list {
            let Op::Phi(inc) = self.insts[p as usize].op.clone() else {
                continue;
            };
            let mut next_inc = Vec::with_capacity(inc.len());
            for (v, pred_blk) in inc {
                let mapped = match v {
                    V::Inst(src) if is_cand[src as usize] => V::Inst(src),
                    V::Inst(src) => match self.insts[src as usize].op {
                        Op::Cast(Cast::Bitcast, f_val) => resolve(&repl, f_val),
                        _ => unreachable!(),
                    },
                    V::Const(c) => match self.consts[c as usize].1 {
                        Const::Int(bits) => self.f32(bits as u32),
                        Const::Undef => self.undef(f32t),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                next_inc.push((mapped, pred_blk));
            }
            new_phis.push((p, next_inc));
        }
        for (p, next_inc) in new_phis {
            self.insts[p as usize].ty = f32t;
            self.insts[p as usize].op = Op::Phi(next_inc);
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&id| repl[id as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        let mut call_kind = Vec::with_capacity(self.funcs.len());
        let mut annotate_id = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let full = f.name.as_str();
            if full == "dx.op.annotateHandle" {
                annotate_id = Some(idx as u32);
            }
            let name = full.strip_prefix("dx.op.").unwrap_or(full);
            let kind = if name.starts_with("wave") || name.starts_with("quad") {
                UsageCall::Wave
            } else if name == "createHandleFromHeap" {
                UsageCall::Heap
            } else if name == "annotateHandle" {
                UsageCall::Annotate
            } else if name == "discard" {
                UsageCall::Discard
            } else if name.starts_with("atomic") && name.ends_with(".i64") {
                UsageCall::Atomic64
            } else if name.starts_with("rawBufferStore")
                || name.starts_with("bufferStore")
                || name.starts_with("textureStore")
                || name.starts_with("atomic")
                || name == "bufferUpdateCounter"
            {
                UsageCall::UavWrite
            } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                UsageCall::TypedLoad
            } else {
                UsageCall::Other
            };
            call_kind.push(kind);
        }
        let annotation = |h: V| -> Option<(i64, i64)> {
            let target = annotate_id?;
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if *f != target {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                for_each_operand(&inst.op, |v| u.int64 |= wide(self.type_of(v)));
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match call_kind[*f as usize] {
                    UsageCall::Wave => u.wave_ops = true,
                    UsageCall::Heap => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    UsageCall::Annotate => {
                        u.rovs |= annotation(V::Inst(i))
                            .is_some_and(|(kind, _)| kind & 0x2000 != 0);
                    }
                    UsageCall::Discard => u.discard = true,
                    UsageCall::UavWrite => u.uav_writes = true,
                    UsageCall::Atomic64 => {
                        u.atomic64 = true;
                        u.uav_writes = true;
                    }
                    UsageCall::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    UsageCall::Other => {}
                }
            }
        }
        u
    }

    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    pub(crate) fn value_columns(&self, codes: &[i64], n: usize) -> Option<Vec<u8>> {
        let mut out = vec![0u8; n];
        for &i in self.blocks.iter().flat_map(|b| &b.body) {
            let Op::Call(_, args) = &self.insts[i as usize].op else { continue };
            if !args.first().and_then(|&a| self.int_value(a)).is_some_and(|c| codes.contains(&c)) || args.len() < 4 {
                continue;
            }
            let (id, col) = (self.int_value(args[1])?, self.int_value(args[3])?);
            *out.get_mut(usize::try_from(id).ok()?)? |= 1u8.checked_shl(u32::try_from(col).ok()?)?;
        }
        Some(out)
    }

    pub(crate) fn renumber_values(&mut self, codes: &[i64], map: &[super::super::lean::Kept]) {
        for b in 0..self.blocks.len() {
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                if let Op::Call(_, args) = &self.insts[i as usize].op
                    && args.len() >= 4
                    && self.int_value(args[0]).is_some_and(|c| codes.contains(&c))
                    && let (Some(id), Some(col)) = (self.int_value(args[1]), self.int_value(args[3]))
                {
                    let place = map.get(id as usize).copied().flatten();
                    let Some((id, from, _)) = place.filter(|&(_, from, to)| (i64::from(from)..i64::from(to)).contains(&col))
                    else {
                        continue;
                    };
                    let (id, col) = (self.i32(id), self.i8(col as u8 - from));
                    if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                        (args[1], args[3]) = (id, col);
                    }
                }
                kept.push(i);
            }
            self.blocks[b].body = kept;
        }
    }

    pub(crate) fn drop_dead(&mut self) {
        let effects = self.effects();
        self.drop_dead_insts(&effects);
        self.drop_unused_functions();
        self.drop_unused_tables();
    }

    pub(crate) fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub(crate) fn take_block(&mut self, b: usize) -> Vec<u32> {
        std::mem::take(&mut self.blocks[b].body)
    }

    pub(crate) fn keep(&mut self, b: usize, inst: u32) {
        self.blocks[b].body.push(inst);
    }

    pub(crate) fn call_of(&self, inst: V, code: i64) -> Option<&[V]> {
        let V::Inst(i) = inst else { return None };
        match &self.insts[i as usize].op {
            Op::Call(_, args) if args.first().and_then(|&a| self.int_value(a)) == Some(code) => Some(args),
            _ => None,
        }
    }

    pub(crate) fn read_instead(&mut self, swaps: &[(u32, V)]) {
        let mut repl = vec![None; self.insts.len()];
        for &(i, v) in swaps {
            repl[i as usize] = Some(v);
        }
        self.rewrite_values(&repl);
    }

    pub(crate) fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && used[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    enum RefKey {
        Bin(u8, V, V),
        Cast(u8, Ty, V),
        Cmp(u8, V, V),
        Select(V, V, V),
        Extract(V, u32),
        Call(u32, Vec<V>),
        Gep(Ty, V, Vec<V>),
        Load(V),
    }

    fn ref_key(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<RefKey> {
        let inst = &insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
                let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                RefKey::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => {
                let (p, a, b) = canonical_cmp(*p, *a, *b);
                RefKey::Cmp(p, a, b)
            }
            Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
            Op::Extract(a, n) => RefKey::Extract(*a, *n),
            Op::Call(f, args) => RefKey::Call(*f, args.clone()),
            Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => RefKey::Load(*p),
            _ => return None,
        })
    }

    #[test]
    fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
        let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
        let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));

        let mut insts = Vec::new();
        let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
        for round in 0..3 {
            for &a in &vals {
                for &b in &vals {
                    let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y) });
                    insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y) });
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y) });
                }
            }
            for k in 0..16u32 {
                insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
                let a = vals[(k % 6) as usize];
                let b = vals[((k + 1) % 6) as usize];
                let (pred, x, y) = match k % 4 {
                    0 => (pred::EQ, b, a),
                    1 => (pred::IUGT, b, a),
                    2 => (pred::OGT, b, a),
                    _ => (pred::IULT, a, b),
                };
                insts.push(Inst { ty: i1t, op: Op::Cmp(pred, x, y) });
                insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
                insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
            }
            insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
            insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
        }

        let mut set = InstSet::default();
        let mut ref_map: HashMap<RefKey, V> = HashMap::new();
        let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..2_000 {
            let action = next() % 10;
            if action == 0 && !active.is_empty() && step % 37 == 0 {
                set.clear();
                ref_map.clear();
                active.clear();
                assert_eq!(set.len, 0);
            } else if action < 4 && !active.is_empty() {
                let pos = (next() as usize) % active.len();
                let (hash, idx, key) = active.swap_remove(pos);
                set.remove(hash, idx);
                let removed = ref_map.remove(&key);
                assert_eq!(removed, Some(V::Inst(idx)));
                assert_eq!(set.len, ref_map.len());
            } else {
                let idx = (next() as usize % insts.len()) as u32;
                let rk = ref_key(&insts, &types, idx);
                match (set.get_or_insert(&insts, &types, idx), rk) {
                    (Lookup::Unkeyable, None) => {}
                    (Lookup::Hit(got), Some(key)) => {
                        assert_eq!(ref_map.get(&key).copied(), Some(got));
                    }
                    (Lookup::Inserted(hash), Some(key)) => {
                        assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                        active.push((hash, idx, key));
                    }
                    other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
                }
                assert_eq!(set.len, ref_map.len());
            }
        }
        while let Some((hash, idx, key)) = active.pop() {
            set.remove(hash, idx);
            assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
        }
        assert_eq!(set.len, 0);
        assert!(ref_map.is_empty());
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn optimise_usage_and_write_are_deterministic_across_random_modules() {
        for seed in 0..50u64 {
            let mut m1 = build_random_module(seed);
            let mut m2 = build_random_module(seed);
            m1.optimise(ALL);
            m2.optimise(ALL);
            assert_eq!(m1.usage(), m2.usage());
            m1.single_latches();
            m2.single_latches();
            let b1 = m1.write();
            let b2 = m2.write();
            assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
            assert!(b1.starts_with(b"BC\xC0\xDE"));
            assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
            assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
        }
    }

    #[test]
    fn elide_masked_selects_and_strict_purity_guards() {
        use crate::emit::shader::Shader;

        let run_case = |passes: u32, case: u8| -> usize {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k2 = s.m.i32(2);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let h_in = s.root_srv_handle(0);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let m15 = s.m.i8(15);
            let r = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let x = s.m.extract(b, r, 0);
            let y = s.m.extract(b, r, 1);
            let old1 = s.m.extract(b, r, 2);
            let old2 = s.m.extract(b, r, 3);
            let xi = s.m.cast(b, Cast::Bitcast, x, i32t);
            let yi = s.m.cast(b, Cast::Bitcast, y, i32t);
            let old1i = s.m.cast(b, Cast::Bitcast, old1, i32t);
            let c = s.m.cmp(b, pred::NE, xi, k0);
            let p = s.m.cmp(b, pred::NE, yi, k1);
            let c2 = s.m.bin(b, Bin::And, c, p);
            let u = s.root_uav_handle(0);

            if case == 4 {
                let s1 = s.m.select(b, c, x, old1);
                let b_then = s.m.new_block();
                let b_else = s.m.new_block();
                let b_join = s.m.new_block();
                s.m.terminate(b, Term::CondBr(p, b_then, b_else));
                s.m.terminate(b_then, Term::Br(b_join));
                s.m.terminate(b_else, Term::Br(b_join));
                let ph = s.m.phi(b_join, f32t);
                s.m.set_phi(ph, vec![(s1, b_then), (y, b_else)]);
                let out = s.m.select(b_join, c, ph, old2);
                let _ = s.op(
                    b_join,
                    "rawBufferStore.f32",
                    Attr::NoUnwind,
                    s.t.void,
                    140,
                    &[u, k0, iu, out, fu, fu, fu, m1, k4],
                );
                s.m.terminate(b_join, Term::Ret);
                s.m.optimise(passes);
                return s
                    .m
                    .blocks
                    .iter()
                    .flat_map(|blk| &blk.body)
                    .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(..)))
                    .count();
            }

            let out = match case {
                0 => {
                    let prod = s.m.bin(b, Bin::Mul, x, y);
                    let s1 = s.m.select(b, c, prod, old1);
                    let sum = s.m.bin(b, Bin::Add, s1, y);
                    let s2 = s.m.select(b, c, sum, old2);
                    let mad = s.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[s2, s1, x]);
                    s.m.select(b, c, mad, old1)
                }
                1 => {
                    let prod = s.m.bin(b, Bin::Mul, x, y);
                    let s1 = s.m.select(b, c, prod, old1);
                    let sum = s.m.bin(b, Bin::Add, s1, x);
                    s.m.select(b, c2, sum, old2)
                }
                2 => {
                    let prod = s.m.bin(b, Bin::Mul, x, y);
                    let s1 = s.m.select(b, c, prod, old1);
                    let cmp = s.m.cmp(b, pred::OGT, s1, y);
                    let masked_cmp = s.m.bin(b, Bin::And, c, cmp);
                    s.m.select(b, masked_cmp, x, old2)
                }
                3 => {
                    let s1 = s.m.select(b, c, x, old1);
                    let ddx = s.op(b, "unary.f32", Attr::ReadNone, f32t, 83, &[s1]);
                    s.m.select(b, c, ddx, old2)
                }
                5 => {
                    let s1 = s.m.select(b, c, xi, old1i);
                    let w1 = s.op(b, "waveReadLaneFirst.i32", Attr::ReadNone, i32t, 118, &[s1]);
                    let wf = s.m.cast(b, Cast::Bitcast, w1, f32t);
                    s.m.select(b, c, wf, old2)
                }
                6 => {
                    let s1 = s.m.select(b, c, xi, old1i);
                    let ld = s.op(
                        b,
                        "rawBufferLoad.f32",
                        Attr::ReadOnly,
                        s.t.res_ret,
                        139,
                        &[h_in, s1, iu, m1, k4],
                    );
                    let lv = s.m.extract(b, ld, 0);
                    s.m.select(b, c, lv, old2)
                }
                7 => {
                    let prod = s.m.bin(b, Bin::Mul, x, y);
                    let s1 = s.m.select(b, c, prod, old1);
                    let sum = s.m.bin(b, Bin::Add, s1, y);
                    s.m.select(b, p, sum, s1)
                }
                8 => {
                    let nz = s.m.bin(b, Bin::Or, old1i, k2);
                    let s1 = s.m.select(b, c, xi, nz);
                    let q = s.m.bin(b, Bin::UDiv, yi, s1);
                    let qf = s.m.cast(b, Cast::Bitcast, q, f32t);
                    s.m.select(b, c, qf, old2)
                }
                9 => {
                    let s1 = s.m.select(b, c, xi, k1);
                    let sh = s.m.bin(b, Bin::Shl, yi, s1);
                    let sf = s.m.cast(b, Cast::Bitcast, sh, f32t);
                    s.m.select(b, c, sf, old2)
                }
                10 => {
                    let s1 = s.m.select(b, c, x, old1);
                    let ci = s.m.cast(b, Cast::FpToSi, s1, i32t);
                    let cf = s.m.cast(b, Cast::Bitcast, ci, f32t);
                    s.m.select(b, c, cf, old2)
                }
                _ => {
                    let inner = s.m.select(b, c2, x, old1);
                    s.m.select(b, c, inner, old2)
                }
            };
            let _ = s.op(
                b,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, out, fu, fu, fu, m1, k4],
            );
            s.m.terminate(b, Term::Ret);
            s.m.optimise(passes);
            s.m
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(..)))
                .count()
        };

        let p = FOLD | MASKED_SELECT | DEAD;
        assert_eq!(run_case(p, 0), 1, "3-step chain must drop 2 inner masked selects");
        assert_eq!(run_case(p, 1), 1, "conjunction sub-condition c2 = c & p must drop inner select");
        assert_eq!(run_case(p, 2), 2, "boolean and(c, cmp(s1)) is not a poison barrier and must preserve inner select");
        assert_eq!(run_case(p, 3), 2, "DerivCoarseX (quad cross-lane) must preserve inner select");
        assert_eq!(run_case(p, 4), 2, "Phi across blocks must preserve inner select");
        assert_eq!(run_case(p, 5), 2, "WaveReadLaneFirst must preserve inner select");
        assert_eq!(run_case(p, 6), 2, "rawBufferLoad address must preserve inner select");
        assert_eq!(run_case(p, 7), 2, "false-arm escape must preserve inner select");
        assert_eq!(run_case(p, 8), 2, "integer UDiv must preserve inner select");
        assert_eq!(run_case(p, 9), 2, "dynamic shift must preserve inner select");
        assert_eq!(run_case(p, 10), 2, "FpToSi must preserve inner select");
        assert_eq!(
            run_case(p, 11),
            2,
            "stronger inner select(c & p, x, old1) under weaker outer select(c, inner, old2) must be preserved"
        );
        assert_eq!(run_case(FOLD | DEAD, 0), 3, "optimise without MASKED_SELECT must leave masked selects untouched");
        assert_eq!(run_case(DEAD, 0), 3, "optimise without MASKED_SELECT/FOLD must leave masked selects untouched");
    }

    #[test]
    fn masked_select_gate_disables_pass_on_wave64_hosts() {
        use crate::emit::lower::TEST_HOST_WAVE32;
        use crate::emit::shader::effective_module_passes;

        let prev = TEST_HOST_WAVE32.replace(Some(false));
        let parse = |mask| crate::emit::parse_shader_opt(Some(mask)) & MODULE;
        assert_eq!(parse("128"), HOIST);
        assert_eq!(parse("1024"), MASKED_SELECT);
        assert_eq!(parse("256"), 0);
        assert_eq!(parse("127") & MASKED_SELECT, 0);
        assert_eq!(effective_module_passes(parse("128")), HOIST);
        assert_eq!(effective_module_passes(parse("1024")), 0);
        assert_eq!(effective_module_passes(parse("1664")), HOIST | GUARDED);
        let wave64_passes = effective_module_passes(MODULE);
        assert_eq!(
            wave64_passes & MASKED_SELECT,
            0,
            "Wave64 host must mask out MASKED_SELECT until Wave64 runtime A/B is verified"
        );
        assert_eq!(wave64_passes, MODULE & !MASKED_SELECT);

        TEST_HOST_WAVE32.set(Some(true));
        assert_eq!(effective_module_passes(parse("128")), HOIST);
        assert_eq!(effective_module_passes(parse("1024")), MASKED_SELECT);
        assert_eq!(effective_module_passes(parse("1664")), HOIST | GUARDED | MASKED_SELECT);
        let wave32_passes = effective_module_passes(MODULE);
        assert_ne!(
            wave32_passes & MASKED_SELECT,
            0,
            "Wave32 host must keep MASKED_SELECT enabled"
        );
        TEST_HOST_WAVE32.set(prev);
    }

    #[test]
    fn elide_masked_selects_linear_work_on_long_chains() {
        use crate::emit::shader::Shader;

        let run_interleaved = |n: usize| -> (ElideSelectStats, usize, Vec<u8>) {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let m15 = s.m.i8(15);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let h_in = s.root_srv_handle(0);
            let u = s.root_uav_handle(0);
            let r = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let mut cur = s.m.extract(b, r, 0);
            let fallback = s.m.extract(b, r, 1);
            let xf = s.m.extract(b, r, 2);
            let xi = s.m.cast(b, Cast::Bitcast, xf, i32t);

            let mut conds = Vec::with_capacity(n);
            for i in 0..n {
                let ki = s.m.i32(i as u32);
                conds.push(s.m.cmp(b, pred::NE, xi, ki));
            }
            let mut first_half = Vec::with_capacity(n);
            for &c in &conds {
                cur = s.m.select(b, c, cur, fallback);
                first_half.push(cur);
            }
            let mut second_half = Vec::with_capacity(n);
            for &c in &conds {
                cur = s.m.select(b, c, cur, fallback);
                second_half.push(cur);
            }
            let _ = s.op(
                b,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, cur, fu, fu, fu, m1, k4],
            );
            s.m.terminate(b, Term::Ret);

            let select_args = |m: &Module, id: usize| -> (V, V, V) {
                match m.insts[id].op {
                    Op::Select(c, t, f) => (c, t, f),
                    _ => unreachable!(),
                }
            };
            let first_ids: Vec<usize> = first_half
                .iter()
                .map(|&v| match v {
                    V::Inst(id) => id as usize,
                    _ => unreachable!(),
                })
                .collect();
            let orig_first: Vec<(V, V, V)> = first_ids
                .iter()
                .map(|&id| select_args(&s.m, id))
                .collect();
            let tail_snapshot: Vec<(usize, (V, V, V))> = second_half[n - 8..]
                .iter()
                .map(|&v| {
                    let V::Inst(id) = v else { unreachable!() };
                    (id as usize, select_args(&s.m, id as usize))
                })
                .collect();

            let stats = s.m.elide_masked_selects_inner();
            let mut saw_unreplaced = false;
            for idx in 0..n - 1 {
                let next_id = first_ids[idx + 1];
                let expected_t = first_half[idx];
                let next_still_uses_cur = select_args(&s.m, next_id).1 == expected_t;
                if next_still_uses_cur {
                    saw_unreplaced = true;
                } else {
                    assert!(
                        !saw_unreplaced,
                        "predicate {idx} after budget exhaustion must not be rewritten"
                    );
                }
            }
            assert!(saw_unreplaced, "exhausted chain must leave a suffix of selects unreplaced");
            for idx in (n - 8)..n {
                assert_eq!(
                    select_args(&s.m, first_ids[idx]), orig_first[idx],
                    "budget-exhausted first-half select {idx} must keep original operands"
                );
            }
            for &(id, orig_args) in &tail_snapshot {
                assert_eq!(
                    select_args(&s.m, id), orig_args,
                    "budget-exhausted second-half select must keep original operands"
                );
            }
            s.m.optimise(DEAD);
            let remaining_selects = s
                .m
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(..)))
                .count();
            s.m.optimise(ALL);
            s.m.single_latches();
            let bc = s.m.write();
            (stats, remaining_selects, bc)
        };

        let (st_i128, rem_i128, _) = run_interleaved(128);
        let (st_i256, rem_i256, _) = run_interleaved(256);
        let (st_i512, rem_i512, bc_i512) = run_interleaved(512);
        assert_eq!(st_i128.budget_exhausted_blocks, 1, "N=128 interleaved chain must hit per-block walk budget");
        assert_eq!(st_i256.budget_exhausted_blocks, 1, "N=256 interleaved chain must hit per-block walk budget");
        assert_eq!(st_i512.budget_exhausted_blocks, 1, "N=512 interleaved chain must hit per-block walk budget");
        assert!(
            st_i256.walk_steps * 10 <= st_i128.walk_steps * 22,
            "interleaved walk_steps grew super-linearly from 128 to 256: {} -> {}",
            st_i128.walk_steps,
            st_i256.walk_steps,
        );
        assert!(
            st_i512.walk_steps * 10 <= st_i256.walk_steps * 22,
            "interleaved walk_steps grew super-linearly from 256 to 512: {} -> {}",
            st_i256.walk_steps,
            st_i512.walk_steps,
        );
        assert!(rem_i128 > 128 && rem_i256 > 256 && rem_i512 > 512);
        assert!(bc_i512.starts_with(b"BC\xC0\xDE"));

        let run_strengthening = |n: usize| -> (ElideSelectStats, usize, Vec<u8>) {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let m15 = s.m.i8(15);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let h_in = s.root_srv_handle(0);
            let u = s.root_uav_handle(0);
            let r = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let init = s.m.extract(b, r, 0);
            let fallback = s.m.extract(b, r, 1);
            let xf = s.m.extract(b, r, 2);
            let xi = s.m.cast(b, Cast::Bitcast, xf, i32t);

            let mut cond = s.m.cmp(b, pred::NE, xi, k0);
            let mut cur = s.m.select(b, cond, init, fallback);
            for i in 1..n {
                let ki = s.m.i32(i as u32);
                let p = s.m.cmp(b, pred::NE, xi, ki);
                cond = s.m.bin(b, Bin::And, cond, p);
                cur = s.m.select(b, cond, cur, fallback);
            }
            let _ = s.op(
                b,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, cur, fu, fu, fu, m1, k4],
            );
            s.m.terminate(b, Term::Ret);

            let stats = s.m.elide_masked_selects_inner();
            s.m.optimise(DEAD);
            let remaining_selects = s
                .m
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(..)))
                .count();
            let sink = s
                .m
                .blocks
                .iter()
                .rev()
                .flat_map(|blk| blk.body.iter().rev())
                .find_map(|&id| match s.m.insts[id as usize].op {
                    Op::Select(_, t, _) => Some(t),
                    _ => None,
                })
                .expect("final sink select must remain");
            assert_eq!(sink, init, "flattened replacement chain must point directly to initial value");
            s.m.single_latches();
            let bc = s.m.write();
            (stats, remaining_selects, bc)
        };

        let (st_s128, rem_s128, _) = run_strengthening(128);
        let (st_s256, rem_s256, _) = run_strengthening(256);
        let (st_s512, rem_s512, bc_s512) = run_strengthening(512);
        assert_eq!(rem_s128, 1);
        assert_eq!(rem_s256, 1);
        assert_eq!(rem_s512, 1);
        assert_eq!(st_s128.budget_exhausted_blocks, 0);
        assert_eq!(st_s256.budget_exhausted_blocks, 0);
        assert_eq!(st_s512.budget_exhausted_blocks, 0);
        assert_eq!(st_s128.resolve_steps, 127);
        assert_eq!(st_s256.resolve_steps, 255);
        assert_eq!(st_s512.resolve_steps, 511);
        assert!(
            st_s256.walk_steps * 10 <= st_s128.walk_steps * 22,
            "strengthening walk_steps grew super-linearly from 128 to 256: {} -> {}",
            st_s128.walk_steps,
            st_s256.walk_steps,
        );
        assert!(
            st_s512.walk_steps * 10 <= st_s256.walk_steps * 22,
            "strengthening walk_steps grew super-linearly from 256 to 512: {} -> {}",
            st_s256.walk_steps,
            st_s512.walk_steps,
        );
        assert!(bc_s512.starts_with(b"BC\xC0\xDE"));

        let run_multi_block = |n: usize| -> ElideSelectStats {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let entry = s.entry;
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let m15 = s.m.i8(15);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let h_in = s.root_srv_handle(0);
            let u = s.root_uav_handle(0);
            let r = s.op(
                entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let mut cur = s.m.extract(entry, r, 0);
            let fallback = s.m.extract(entry, r, 1);
            let xf = s.m.extract(entry, r, 2);
            let xi = s.m.cast(entry, Cast::Bitcast, xf, i32t);
            let mut conds = Vec::with_capacity(n);
            for i in 0..n {
                let ki = s.m.i32(i as u32);
                conds.push(s.m.cmp(entry, pred::NE, xi, ki));
            }
            let mut prev_blk = entry;
            for &c in &conds {
                let blk = s.m.new_block();
                s.m.terminate(prev_blk, Term::Br(blk));
                cur = s.m.select(blk, c, cur, fallback);
                prev_blk = blk;
            }
            let _ = s.op(
                prev_blk,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, cur, fu, fu, fu, m1, k4],
            );
            s.m.terminate(prev_blk, Term::Ret);
            s.m.elide_masked_selects_inner()
        };
        let st_mb512 = run_multi_block(512);
        assert!(!st_mb512.changed);
        assert_eq!(st_mb512.walk_steps, 0);
        assert_eq!(st_mb512.resolve_steps, 0);
        assert_eq!(st_mb512.budget_exhausted_blocks, 0);
    }

    #[test]
    fn elide_masked_selects_unlocked_by_dce() {
        use crate::emit::shader::Shader;
        for passes in [ALL, MASKED_SELECT | DEAD] {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let m15 = s.m.i8(15);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let h_in = s.root_srv_handle(0);
            let u = s.root_uav_handle(0);
            let r = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let xf = s.m.extract(b, r, 0);
            let yf = s.m.extract(b, r, 1);
            let zf = s.m.extract(b, r, 2);
            let x = s.m.cast(b, Cast::Bitcast, xf, i32t);
            let y = s.m.cast(b, Cast::Bitcast, yf, i32t);
            let z = s.m.cast(b, Cast::Bitcast, zf, i32t);
            let c = s.m.cmp(b, pred::NE, x, k0);
            let sel = s.m.select(b, c, x, y);
            let _dead = s.m.bin(b, Bin::Xor, sel, z);
            let add = s.m.bin(b, Bin::Add, sel, z);
            let out_i = s.m.select(b, c, add, y);
            let out_f = s.m.cast(b, Cast::Bitcast, out_i, f32t);
            let _ = s.op(
                b,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, out_f, fu, fu, fu, m1, k4],
            );
            s.m.terminate(b, Term::Ret);

            s.m.optimise(passes);
            let selects = s.m.blocks[0]
                .body
                .iter()
                .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(..)))
                .count();
            assert_eq!(
                selects, 1,
                "DCE-unlocked inner select must be elided under passes={passes:#x}"
            );
        }

        for passes in [ALL, MASKED_SELECT | DEAD] {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let b = s.entry;
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let m3 = s.m.i8(3);
            let m15 = s.m.i8(15);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let h_in = s.root_srv_handle(0);
            let u = s.root_uav_handle(0);
            let r = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let xf = s.m.extract(b, r, 0);
            let yf = s.m.extract(b, r, 1);
            let zf = s.m.extract(b, r, 2);
            let x = s.m.cast(b, Cast::Bitcast, xf, i32t);
            let y = s.m.cast(b, Cast::Bitcast, yf, i32t);
            let z = s.m.cast(b, Cast::Bitcast, zf, i32t);
            let c = s.m.cmp(b, pred::NE, x, k0);
            let d = s.m.cmp(b, pred::NE, y, k0);
            let sel_s = s.m.select(b, c, x, y);
            let sel_t = s.m.select(b, d, x, sel_s);
            let add = s.m.bin(b, Bin::Add, sel_s, z);
            let xor = s.m.bin(b, Bin::Xor, sel_t, z);
            let out1_i = s.m.select(b, c, add, y);
            let out2_i = s.m.select(b, d, xor, y);
            let out1 = s.m.cast(b, Cast::Bitcast, out1_i, f32t);
            let out2 = s.m.cast(b, Cast::Bitcast, out2_i, f32t);
            let _ = s.op(
                b,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, out1, out2, fu, fu, m3, k4],
            );
            s.m.terminate(b, Term::Ret);

            s.m.optimise(passes);
            let selects = s.m.blocks[0]
                .body
                .iter()
                .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(..)))
                .count();
            assert_eq!(
                selects, 2,
                "two-round DCE cascade must elide both inner selects under passes={passes:#x}"
            );
        }
    }

    mod test_alloc {
        use std::alloc::{GlobalAlloc, Layout, System};
        use std::cell::Cell;

        struct CountingAlloc;

        thread_local! {
            static TRACKING: Cell<bool> = const { Cell::new(false) };
            static NET_BYTES: Cell<isize> = const { Cell::new(0) };
            static PEAK_NET_BYTES: Cell<isize> = const { Cell::new(0) };
            static GROSS_ALLOC_BYTES: Cell<usize> = const { Cell::new(0) };
            static TOTAL_ALLOCS: Cell<usize> = const { Cell::new(0) };
        }

        #[global_allocator]
        static ALLOC: CountingAlloc = CountingAlloc;

        #[inline]
        fn record_alloc(size: usize) {
            let _ = TRACKING.try_with(|t| {
                if t.get() {
                    TOTAL_ALLOCS.with(|c| c.set(c.get().saturating_add(1)));
                    GROSS_ALLOC_BYTES.with(|g| g.set(g.get().saturating_add(size)));
                    NET_BYTES.with(|net| {
                        let next = net.get().saturating_add(size as isize);
                        net.set(next);
                        PEAK_NET_BYTES.with(|peak| {
                            if next > peak.get() {
                                peak.set(next);
                            }
                        });
                    });
                }
            });
        }

        unsafe impl GlobalAlloc for CountingAlloc {
            unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
                let ptr = unsafe { System.alloc(layout) };
                if !ptr.is_null() {
                    record_alloc(layout.size());
                }
                ptr
            }

            unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
                let ptr = unsafe { System.alloc_zeroed(layout) };
                if !ptr.is_null() {
                    record_alloc(layout.size());
                }
                ptr
            }

            unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
                let out = unsafe { System.realloc(ptr, layout, new_size) };
                if !out.is_null() {
                    let _ = TRACKING.try_with(|t| {
                        if t.get() {
                            TOTAL_ALLOCS.with(|c| c.set(c.get().saturating_add(1)));
                            let old_size = layout.size();
                            if out == ptr {
                                GROSS_ALLOC_BYTES.with(|g| {
                                    g.set(g.get().saturating_add(new_size.saturating_sub(old_size)))
                                });
                                NET_BYTES.with(|net| {
                                    let next = net
                                        .get()
                                        .saturating_add(new_size as isize - old_size as isize);
                                    net.set(next);
                                    PEAK_NET_BYTES.with(|peak| {
                                        if next > peak.get() {
                                            peak.set(next);
                                        }
                                    });
                                });
                            } else {
                                GROSS_ALLOC_BYTES
                                    .with(|g| g.set(g.get().saturating_add(new_size)));
                                NET_BYTES.with(|net| {
                                    let transient = net.get().saturating_add(new_size as isize);
                                    let next = net
                                        .get()
                                        .saturating_add(new_size as isize - old_size as isize);
                                    net.set(next);
                                    PEAK_NET_BYTES.with(|peak| {
                                        let hi = transient.max(next);
                                        if hi > peak.get() {
                                            peak.set(hi);
                                        }
                                    });
                                });
                            }
                        }
                    });
                }
                out
            }

            unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
                let _ = TRACKING.try_with(|t| {
                    if t.get() {
                        NET_BYTES.with(|net| {
                            net.set(net.get().saturating_sub(layout.size() as isize));
                        });
                    }
                });
                unsafe { System.dealloc(ptr, layout) };
            }
        }

        pub(super) struct AllocReport {
            pub peak_live_bytes: usize,
            pub gross_alloc_bytes: usize,
            pub total_allocs: usize,
        }

        pub(super) fn measure<R>(f: impl FnOnce() -> R) -> (R, AllocReport) {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    TRACKING.with(|t| t.set(false));
                }
            }
            NET_BYTES.with(|n| n.set(0));
            PEAK_NET_BYTES.with(|p| p.set(0));
            GROSS_ALLOC_BYTES.with(|g| g.set(0));
            TOTAL_ALLOCS.with(|c| c.set(0));
            TRACKING.with(|t| t.set(true));
            let _reset = Reset;
            let out = f();
            TRACKING.with(|t| t.set(false));
            let report = AllocReport {
                peak_live_bytes: PEAK_NET_BYTES.with(|p| p.get().max(0) as usize),
                gross_alloc_bytes: GROSS_ALLOC_BYTES.with(|g| g.get()),
                total_allocs: TOTAL_ALLOCS.with(|c| c.get()),
            };
            (out, report)
        }
    }

    #[test]
    fn elide_masked_selects_large_module_peak_allocation() {
        use crate::emit::shader::Shader;

        let build_large = |filler_blocks: usize, insts_per_block: usize| -> Shader {
            let mut s = Shader::new(true);
            let i32t = s.t.i32;
            let f32t = s.t.f32;
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k4 = s.m.i32(4);
            let m1 = s.m.i8(1);
            let m15 = s.m.i8(15);
            let iu = s.m.undef(i32t);
            let fu = s.m.undef(f32t);
            let h_in = s.root_srv_handle(0);
            let u = s.root_uav_handle(0);
            let r = s.op(
                s.entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h_in, k0, iu, m15, k4],
            );
            let seed_f = s.m.extract(s.entry, r, 0);
            let mut acc = s.m.cast(s.entry, Cast::Bitcast, seed_f, i32t);
            let fallback = s.m.extract(s.entry, r, 1);
            let c = s.m.cmp(s.entry, pred::NE, acc, k0);

            let mut cur_blk = s.entry;
            for blk_idx in 0..filler_blocks {
                if blk_idx > 0 {
                    let next = s.m.new_block();
                    s.m.terminate(cur_blk, Term::Br(next));
                    cur_blk = next;
                }
                for _ in 0..insts_per_block {
                    acc = s.m.bin(cur_blk, Bin::Add, acc, k1);
                }
            }

            let cand = if filler_blocks > 1 {
                let b = s.m.new_block();
                s.m.terminate(cur_blk, Term::Br(b));
                b
            } else {
                cur_blk
            };
            let val_f = s.m.cast(cand, Cast::Bitcast, acc, f32t);
            let one_f = s.m.f32(1.0f32.to_bits());
            let inner = s.m.select(cand, c, val_f, fallback);
            let stepped = s.m.bin(cand, Bin::Add, inner, one_f);
            let outer = s.m.select(cand, c, stepped, fallback);
            let _ = s.op(
                cand,
                "rawBufferStore.f32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[u, k0, iu, outer, fu, fu, fu, m1, k4],
            );
            s.m.terminate(cand, Term::Ret);
            s
        };

        let mut s16 = build_large(8, 2_048);
        let mut s64 = build_large(8, 8_192);
        assert!(s16.m.insts.len() >= 16_384);
        assert!(s64.m.insts.len() >= 65_536);

        let ((), rep16) = test_alloc::measure(|| s16.m.optimise(MASKED_SELECT));
        let ((), rep64) = test_alloc::measure(|| s64.m.optimise(MASKED_SELECT));
        assert_eq!(
            rep16.peak_live_bytes, rep64.peak_live_bytes,
            "optimise(MASKED_SELECT) peak live heap must not scale with unrelated module size: 16k={} B vs 64k={} B",
            rep16.peak_live_bytes, rep64.peak_live_bytes,
        );
        assert_eq!(
            rep16.gross_alloc_bytes, rep64.gross_alloc_bytes,
            "optimise(MASKED_SELECT) gross allocs must not scale with unrelated module size: 16k={} B vs 64k={} B",
            rep16.gross_alloc_bytes, rep64.gross_alloc_bytes,
        );
        assert!(
            rep64.peak_live_bytes <= 4 * 1024 && rep64.gross_alloc_bytes <= 8 * 1024,
            "optimise(MASKED_SELECT) heap usage for 64k-inst module too large: peak={} B gross={} B",
            rep64.peak_live_bytes, rep64.gross_alloc_bytes,
        );
        s64.m.optimise(DEAD);
        let remaining_s64 = s64
            .m
            .blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&id| matches!(s64.m.insts[id as usize].op, Op::Select(..)))
            .count();
        assert_eq!(remaining_s64, 1, "inner masked select must be eliminated");

        let mut s_all_off = build_large(8, 8_192);
        let mut s_all_on = build_large(8, 8_192);
        let ((), rep_all_off) = test_alloc::measure(|| s_all_off.m.optimise(ALL & !MASKED_SELECT));
        let ((), rep_all_on) = test_alloc::measure(|| s_all_on.m.optimise(ALL));
        let delta_peak = rep_all_on
            .peak_live_bytes
            .saturating_sub(rep_all_off.peak_live_bytes);
        assert!(
            delta_peak <= 8 * 1024,
            "combined ALL peak live heap overhead from MASKED_SELECT too large: peak {}->{} (+{} B)",
            rep_all_off.peak_live_bytes,
            rep_all_on.peak_live_bytes,
            delta_peak,
        );

        let mut s_single = build_large(1, 32_768);
        assert!(s_single.m.insts.len() >= 32_768);
        let mut scratch = ElideSelectScratch::default();
        let (st_r1, rep_r1) = test_alloc::measure(|| {
            s_single
                .m
                .elide_masked_selects_with_scratch_stats(&mut scratch, None)
        });
        assert!(st_r1.changed);
        assert!(
            rep_r1.peak_live_bytes <= 4 * 1024 && rep_r1.gross_alloc_bytes <= 8 * 1024,
            "single-block 32k-inst heap usage too large: peak={} B gross={} B",
            rep_r1.peak_live_bytes, rep_r1.gross_alloc_bytes,
        );
        let (st_r2, rep_r2) = test_alloc::measure(|| {
            s_single
                .m
                .elide_masked_selects_with_scratch_stats(&mut scratch, None)
        });
        assert!(!st_r2.changed);
        assert_eq!(
            rep_r2.total_allocs, 0,
            "reused scratch arena must perform zero heap allocations on fixpoint round 2 (got {} allocs / peak={} B / gross={} B)",
            rep_r2.total_allocs, rep_r2.peak_live_bytes, rep_r2.gross_alloc_bytes,
        );
        assert_eq!(rep_r2.peak_live_bytes, 0);
        assert_eq!(rep_r2.gross_alloc_bytes, 0);

        let mut s_cap = Shader::new(true);
        let i32t = s_cap.t.i32;
        let f32t = s_cap.t.f32;
        let b = s_cap.entry;
        let k0 = s_cap.m.i32(0);
        let k4 = s_cap.m.i32(4);
        let m1 = s_cap.m.i8(1);
        let m15 = s_cap.m.i8(15);
        let iu = s_cap.m.undef(i32t);
        let fu = s_cap.m.undef(f32t);
        let h_in = s_cap.root_srv_handle(0);
        let u = s_cap.root_uav_handle(0);
        let r = s_cap.op(
            b,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s_cap.t.res_ret,
            139,
            &[h_in, k0, iu, m15, k4],
        );
        let val = s_cap.m.extract(b, r, 0);
        let fallback = s_cap.m.extract(b, r, 1);
        let xf = s_cap.m.extract(b, r, 2);
        let xi = s_cap.m.cast(b, Cast::Bitcast, xf, i32t);
        let c = s_cap.m.cmp(b, pred::NE, xi, k0);
        let k999 = s_cap.m.i32(999);
        let p_mid = s_cap.m.cmp(b, pred::NE, xi, k999);
        let mid = s_cap.m.bin(b, Bin::And, c, p_mid);
        let mut sink_acc = fallback;
        for i in 1..=63u32 {
            let ki = s_cap.m.i32(i);
            let pi = s_cap.m.cmp(b, pred::NE, xi, ki);
            let d2 = s_cap.m.bin(b, Bin::And, mid, pi);
            sink_acc = s_cap.m.select(b, d2, sink_acc, fallback);
        }
        let k1000 = s_cap.m.i32(1000);
        let p_dir = s_cap.m.cmp(b, pred::NE, xi, k1000);
        let c_direct = s_cap.m.bin(b, Bin::And, c, p_dir);
        let inner = s_cap.m.select(b, c, val, fallback);
        let outer = s_cap.m.select(b, c_direct, inner, sink_acc);
        let _ = s_cap.op(
            b,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s_cap.t.void,
            140,
            &[u, k0, iu, outer, fu, fu, fu, m1, k4],
        );
        s_cap.m.terminate(b, Term::Ret);
        let st_cap = s_cap.m.elide_masked_selects_inner();
        assert!(st_cap.changed, "depth-1 child must not be evicted by 63 depth-2 descendants");
        let V::Inst(outer_id) = outer else { unreachable!() };
        assert!(
            matches!(s_cap.m.insts[outer_id as usize].op, Op::Select(_, t, _) if t == val),
            "outer select must read `val` directly after inner select elision",
        );
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn benchmark_bitcode_opt_and_write() {
        use std::hint::black_box;
        use std::time::Instant;

        let mut digest = blake3::Hasher::new();
        for seed in 0..50u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let u = m.usage();
            m.single_latches();
            let bytes = m.write();
            digest.update(&[
                u8::from(u.wave_ops),
                u8::from(u.int64),
                u8::from(u.typed_uav_loads),
                u8::from(u.heap_views),
                u8::from(u.heap_samplers),
                u8::from(u.atomic64),
            ]);
            digest.update(&(bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
        }
        println!("50-module blake3={}", digest.finalize().to_hex());

        let t0 = Instant::now();
        let mut total_bytes = 0usize;
        for seed in 0..2_000u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let _ = black_box(m.usage());
            m.single_latches();
            total_bytes += black_box(m.write()).len();
        }
        let elapsed_mod = t0.elapsed();

        let mut big_digest = blake3::Hasher::new();
        let t1 = Instant::now();
        let mut big_bytes = 0usize;
        for k in 0..200u32 {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let h_srv = s.root_srv_handle(0);
            let h_uav = s.root_uav_handle(1);
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let four = s.m.i32(4);
            let mut acc = s.m.i32(k);
            for step in 0..400u32 {
                let off = s.m.i32((step % 32) * 4);
                let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
                let v0 = s.m.extract(b, r, 0);
                let v1 = s.m.extract(b, r, 1);
                let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let sum = s.m.bin(b, Bin::Add, m0, m1);
                acc = s.m.bin(b, Bin::Xor, acc, sum);
            }
            let out_off = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
            s.m.terminate(b, Term::Ret);
            let dxil = black_box(s.finish());
            if k < 4 {
                big_digest.update(&dxil);
            }
            big_bytes += dxil.len();
        }
        let elapsed_big = t1.elapsed();
        println!("large-shader blake3={}", big_digest.finalize().to_hex());

        println!(
            "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
            elapsed_mod.as_secs_f64() * 1e3
        );
        println!(
            "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
            elapsed_big.as_secs_f64() * 1e3
        );
    }

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    struct Diamond {
        k: Kit,
        x: V,
        y: V,
        then: usize,
        other: usize,
    }

    fn diamond() -> Diamond {
        let mut k = kit();
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, one]);
        let y = k.m.call(k.b, k.reads, vec![two, two]);
        let c = k.m.cmp(k.b, pred::IULT, x, y);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, other));
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        Diamond {
            k,
            x,
            y,
            then,
            other,
        }
    }

    fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn home(m: &Module, v: V) -> Option<usize> {
        let V::Inst(i) = v else { return None };
        (0..m.blocks.len()).find(|&b| m.blocks[b].body.contains(&i))
    }

    fn written(m: &Module) -> usize {
        m.blocks.iter().map(|b| b.body.len() + b.phis.len()).sum()
    }

    fn counted(m: &mut Module, b: usize) -> (usize, V) {
        let i32t = m.int(32);
        let (zero, one, eight) = (m.i32(0), m.i32(1), m.i32(8));
        let (head, exit) = (m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        let count = m.phi(head, i32t);
        let next = m.bin(head, Bin::Add, count, one);
        let more = m.cmp(head, pred::IULT, next, eight);
        m.terminate(head, Term::CondBr(more, head, exit));
        m.set_phi(count, vec![(zero, b), (next, head)]);
        m.terminate(exit, Term::Ret);
        (head, count)
    }

    struct Heap {
        cb: V,
        clamp: V,
        heap: V,
        ann: V,
        op_cb: V,
        op_umin: V,
        op_heap: V,
        op_ann: V,
        props: V,
        no: V,
        yes: V,
    }

    fn heap_fns(m: &mut Module) -> Heap {
        let (i32t, i1t) = (m.int(32), m.int(1));
        let f3 = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f3);
        let fh = m.func_ty(i32t, vec![i32t, i32t, i1t, i1t]);
        m.ptr(fh);
        Heap {
            cb: m.function("dx.op.cbufferLoadLegacy.i32", f3, Some(Attr::ReadOnly), false),
            clamp: m.function("dx.op.binary.i32", f3, Some(Attr::ReadNone), false),
            heap: m.function("dx.op.createHandleFromHeap", fh, Some(Attr::ReadNone), false),
            ann: m.function("dx.op.annotateHandle", f3, Some(Attr::ReadNone), false),
            op_cb: m.i32(59),
            op_umin: m.i32(40),
            op_heap: m.i32(218),
            op_ann: m.i32(216),
            props: m.i32(1),
            no: m.bool(false),
            yes: m.bool(true),
        }
    }

    fn heap_handle(m: &mut Module, h: &Heap, b: usize, row: V, writes: V) -> [V; 5] {
        let (slot, off, limit) = (m.i32(0), m.i32(4), m.i32(63));
        let r = m.call(0, h.cb, vec![h.op_cb, slot, row]);
        let sum = m.bin(b, Bin::Add, r, off);
        let idx = m.call(b, h.clamp, vec![h.op_umin, sum, limit]);
        let handle = m.call(b, h.heap, vec![h.op_heap, idx, h.no, h.no]);
        let ann = m.call(b, h.ann, vec![h.op_ann, handle, h.props]);
        m.call(b, writes, vec![ann, off]);
        [r, sum, idx, handle, ann]
    }

    #[test]
    fn simplify_cfg_coalesces_chains_dead_diamonds_and_unlocks_cross_block_loads() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let arr = k.m.array(4, i32t);
        let lds = k.m.global("lds", arr, 3);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let (b1, b2) = (k.m.new_block(), k.m.new_block());

        let ptr0 = k.m.element(k.b, lds, k0);
        let ld0 = k.m.load(k.b, ptr0);
        k.m.store(k.b, ptr0, ld0);
        k.m.terminate(k.b, Term::Br(b1));

        let p1 = k.m.phi(b1, i32t);
        k.m.set_phi(p1, vec![(ld0, k.b)]);
        let ld1 = k.m.load(b1, ptr0);
        k.m.terminate(b1, Term::Br(b2));

        let p2 = k.m.phi(b2, i32t);
        k.m.set_phi(p2, vec![(p1, b1)]);
        let ld2 = k.m.load(b2, ptr0);
        let sum = k.m.bin(b2, Bin::Add, p2, ld1);
        let sum2 = k.m.bin(b2, Bin::Add, sum, ld2);
        k.m.call(b2, k.writes, vec![sum2, k1]);
        k.m.terminate(b2, Term::Ret);

        k.m.optimise(FOLD | REUSE | LOADS | DEAD);
        let reached = k.m.reached();
        assert_eq!(reached.iter().filter(|&&r| r).count(), 1);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        let load_count = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&id| matches!(k.m.insts[id as usize].op, Op::Load(_)))
            .count();
        assert_eq!(load_count, 2, "cross-block duplicate LDS load after store must reuse");
        k.m.write();

        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let c = m.cmp(b, pred::IULT, x, y);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(c, then, other));
        let _dead_then = m.bin(then, Bin::Add, x, y);
        let _dead_other = m.bin(other, Bin::Xor, x, y);
        m.terminate(then, Term::Br(join));
        m.terminate(other, Term::Br(join));
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, then), (x, other)]);
        m.call(join, writes, vec![p, y]);
        m.terminate(join, Term::Ret);
        m.optimise(ALL);
        assert_eq!(m.reached().iter().filter(|&&r| r).count(), 1);
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
        assert_eq!(stores(&m, b), [[x, y]]);
        m.write();

        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let (head, pre, dead_cyc, exit) =
            (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::Br(head));
        let iv = k.m.phi(head, i32t);
        let next = k.m.bin(head, Bin::Add, iv, k1);
        let more = k.m.cmp(head, pred::IULT, next, k4);
        k.m.terminate(head, Term::CondBr(more, head, pre));
        k.m.set_phi(iv, vec![(k0, k.b), (next, head)]);
        k.m.call(pre, k.writes, vec![next, k0]);
        k.m.terminate(pre, Term::Br(dead_cyc));
        let ca = k.m.phi(dead_cyc, i32t);
        let cb = k.m.phi(dead_cyc, i32t);
        k.m.set_phi(ca, vec![(cb, pre)]);
        k.m.set_phi(cb, vec![(ca, pre)]);
        k.m.call(dead_cyc, k.writes, vec![next, k1]);
        k.m.terminate(dead_cyc, Term::Br(exit));
        k.m.terminate(exit, Term::Ret);
        k.m.optimise(FOLD);
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Br(t)) if t == dead_cyc));
        assert!(!k.m.blocks[dead_cyc].phis.is_empty());
        k.m.write();
        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, pre), [[next, k0], [next, k1]]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_resolves_descending_block_phi_chain() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x_val = k.m.call(k.b, k.reads, vec![one, one]);
        let y_val = k.m.call(k.b, k.reads, vec![two, two]);
        let cond = k.m.cmp(k.b, pred::IULT, x_val, y_val);
        let a = k.m.new_block();
        let b = k.m.new_block();
        let x = k.m.new_block();
        let alt = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, x, alt));
        k.m.call(alt, k.writes, vec![y_val, one]);
        k.m.terminate(alt, Term::Ret);

        let p_b = k.m.phi(b, i32t);
        let p_a = k.m.phi(a, i32t);
        k.m.set_phi(p_a, vec![(x_val, x)]);
        k.m.set_phi(p_b, vec![(p_a, a)]);

        k.m.terminate(x, Term::Br(a));
        k.m.terminate(a, Term::Br(b));
        k.m.call(b, k.writes, vec![p_b, two]);
        k.m.terminate(b, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let reached = k.m.reached();
        assert!(!reached[a] && !reached[b], "a and b must coalesce into x");
        assert!(reached[x]);
        assert!(matches!(k.m.blocks[x].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, x), [[x_val, two]]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_prune_then_coalesce_resolves_phi_via_repl() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let true_k = k.m.bool(true);
        let j = k.m.new_block();
        let alt = k.m.new_block();
        let exit = k.m.new_block();
        let o = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(true_k, j, o));
        k.m.terminate(o, Term::Br(j));

        let phi = k.m.phi(j, i32t);
        k.m.set_phi(phi, vec![(v1, k.b), (v2, o)]);
        let cond_in = k.m.call(k.b, k.reads, vec![k2, k2]);
        let c = k.m.cmp(j, pred::IULT, phi, cond_in);
        k.m.terminate(j, Term::CondBr(c, exit, alt));

        k.m.call(alt, k.writes, vec![phi, k2]);
        k.m.terminate(alt, Term::Br(exit));
        let succ_phi = k.m.phi(exit, i32t);
        k.m.set_phi(succ_phi, vec![(phi, j), (k0, alt)]);
        k.m.call(exit, k.writes, vec![succ_phi, k1]);
        k.m.terminate(exit, Term::Ret);

        assert!(k.m.prune());
        assert!(k.m.simplify_cfg(None));
        let reached = k.m.reached();
        assert!(!reached[j] && !reached[o], "j must coalesce into entry after prune");
        let Some(Term::CondBr(term_c, _, _)) = k.m.blocks[k.b].term else {
            panic!("expected CondBr in entry");
        };
        let &Op::Cmp(_, ca, _) = &k.m.insts[match term_c {
            V::Inst(id) => id as usize,
            _ => panic!("expected cmp inst as condition"),
        }]
        .op
        else {
            panic!("expected cmp op");
        };
        assert_eq!(ca, v1, "cmp operand must resolve through repl to v1");
        assert_eq!(stores(&k.m, alt), [[v1, k2]], "store operand must resolve to v1");
        let Op::Phi(inc) = &k.m.insts[match succ_phi {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi inst"),
        }]
        .op
        else {
            panic!("expected phi");
        };
        assert_eq!(inc, &[(v1, k.b), (k0, alt)], "successor phi must rewrite operand and block");
        k.m.write();
    }

    #[test]
    fn a_branch_on_a_negation_takes_the_condition_with_its_ways_exchanged() {
        for on in [true, false] {
            let mut m = Module::default();
            let (entry, from_a, from_b, join, left, right) =
                (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
            let i32t = m.int(32);
            let ptr = m.global("varying", i32t, 3);
            let x = m.load(entry, ptr);
            let (zero, one, two) = (m.i32(0), m.i32(1), m.i32(2));
            let which = m.cmp(entry, pred::IUGT, x, two);
            m.terminate(entry, Term::CondBr(which, from_a, from_b));
            let a = m.bin(from_a, Bin::Add, x, one);
            m.terminate(from_a, Term::Br(join));
            let b = m.bin(from_b, Bin::Sub, x, one);
            m.terminate(from_b, Term::Br(join));
            let joined = m.phi(join, i32t);
            m.set_phi(joined, vec![(a, from_a), (b, from_b)]);
            let set = m.cmp(join, pred::NE, zero, joined);
            let yes = m.bool(true);
            let unset = m.bin(join, Bin::Xor, set, yes);
            let kept = m.select(join, set, one, two);
            m.store(join, ptr, kept);
            m.terminate(join, Term::CondBr(unset, left, right));
            for (block, value) in [(left, one), (right, two)] {
                m.store(block, ptr, value);
                m.terminate(block, Term::Ret);
            }
            crate::emit::lower::TEST_BRANCH_PLAIN.set(Some(on));
            m.optimise(FOLD | DEAD);
            crate::emit::lower::TEST_BRANCH_PLAIN.set(None);
            if on {
                assert!(
                    matches!(m.blocks[join].term, Some(Term::CondBr(c, t, f)) if c == set && t == right && f == left),
                    "{:?}",
                    m.blocks[join].term
                );
                assert!(matches!(unset, V::Inst(i) if !m.blocks[join].body.contains(&i)), "the negation is gone");
            } else {
                assert!(
                    matches!(m.blocks[join].term, Some(Term::CondBr(c, t, f)) if c == unset && t == left && f == right),
                    "{:?}",
                    m.blocks[join].term
                );
            }
        }
    }

    #[test]
    fn simplify_cfg_condbr_same_target_agreeing_phis_folds() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let b = k.m.new_block();
        let z = k.m.new_block();
        let t = k.m.new_block();
        let br_c = k.m.cmp(b, pred::IULT, y, k2);
        k.m.terminate(k.b, Term::CondBr(cond, b, z));
        k.m.terminate(b, Term::CondBr(br_c, t, t));
        k.m.terminate(z, Term::Br(t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(x, b), (x, b), (y, z)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        assert!(k.m.simplify_cfg(None));
        assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(x, b), (y, z)]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_condbr_same_target_disagreeing_phis_kept() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let b = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        k.m.terminate(b, Term::CondBr(cond, t, t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(x, b), (y, b)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, c)) if a == t && c == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc.len(), 2);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_condbr_self_loop_same_target() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::IULT, x, k1);
        let b = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        k.m.call(b, k.writes, vec![x, k0]);
        k.m.terminate(b, Term::CondBr(cond, b, b));

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[k.b] && reached[b], "loop entry k.b and self-loop b remain distinct");
        assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == b));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_thread_into_existing_pred_target_phi_free() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let e = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e, t));
        k.m.terminate(e, Term::Br(t));
        k.m.call(t, k.writes, vec![x, k1]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(!reached[e] && !reached[t]);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, k.b), [[x, k1]]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_no_thread_into_phi_target() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, v1, v2);
        let e = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e, t));
        k.m.terminate(e, Term::Br(t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(v1, e), (v2, k.b)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[e] && reached[t], "empty edge block e must stay for t's phi");
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, b)) if a == e && b == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(v1, e), (v2, k.b)]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_trampoline_cycle_terminates() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::IULT, x, k1);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e1, exit));
        k.m.terminate(e1, Term::Br(e2));
        k.m.terminate(e2, Term::Br(e1));
        k.m.call(exit, k.writes, vec![x, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        let live_empty: Vec<usize> = [e1, e2].into_iter().filter(|&b| reached[b]).collect();
        assert_eq!(live_empty.len(), 1, "cycle collapses to a single self-loop block");
        let rep = live_empty[0];
        assert!(matches!(k.m.blocks[rep].term, Some(Term::Br(dst)) if dst == rep));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_trampoline_chain_descending_indices() {
        let mut k = kit();
        let (k0, k1, k2, k3, k4, k5) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(2),
            k.m.i32(3),
            k.m.i32(4),
            k.m.i32(5),
        );
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c0 = k.m.cmp(k.b, pred::IULT, x, k1);
        let c1 = k.m.cmp(k.b, pred::IULT, x, k2);
        let c2 = k.m.cmp(k.b, pred::IULT, x, k3);
        let c3 = k.m.cmp(k.b, pred::IULT, x, k4);
        let c4 = k.m.cmp(k.b, pred::IULT, x, k5);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let e3 = k.m.new_block();
        let t = k.m.new_block();
        let p0 = k.m.new_block();
        let p1 = k.m.new_block();
        let p2 = k.m.new_block();
        let p3 = k.m.new_block();
        let p4 = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(c0, p0, p1));
        k.m.call(p0, k.writes, vec![x, k0]);
        k.m.terminate(p0, Term::CondBr(c1, e3, e2));
        k.m.call(p1, k.writes, vec![x, k1]);
        k.m.terminate(p1, Term::CondBr(c2, p2, p3));
        k.m.call(p2, k.writes, vec![x, k2]);
        k.m.terminate(p2, Term::CondBr(c3, e3, e1));
        k.m.call(p3, k.writes, vec![x, k3]);
        k.m.terminate(p3, Term::CondBr(c4, p4, t));
        k.m.call(p4, k.writes, vec![x, k4]);
        k.m.terminate(p4, Term::Br(e3));
        k.m.terminate(e3, Term::Br(e2));
        k.m.terminate(e2, Term::Br(e1));
        k.m.terminate(e1, Term::Br(t));
        k.m.call(t, k.writes, vec![x, k0]);
        k.m.terminate(t, Term::Ret);

        assert!(k.m.simplify_cfg(None));
        let reached = k.m.reached();
        assert!(!reached[e3] && !reached[e2] && !reached[e1] && reached[t]);
        assert!(matches!(k.m.blocks[p0].term, Some(Term::Br(dst)) if dst == t));
        assert!(matches!(k.m.blocks[p2].term, Some(Term::Br(dst)) if dst == t));
        assert!(matches!(k.m.blocks[p4].term, Some(Term::Br(dst)) if dst == t));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_coalesces_latch_into_header_self_loop() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let h = k.m.new_block();
        let l = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h));
        let iv = k.m.phi(h, i32t);
        k.m.terminate(h, Term::Br(l));
        let next = k.m.bin(l, Bin::Add, iv, k1);
        let c = k.m.cmp(l, pred::IULT, next, k4);
        k.m.terminate(l, Term::CondBr(c, h, exit));
        k.m.set_phi(iv, vec![(k0, k.b), (next, l)]);
        k.m.call(exit, k.writes, vec![next, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[h] && !reached[l], "latch l must coalesce into h");
        let Op::Phi(inc) = &k.m.insts[match iv {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(k0, k.b), (next, h)]);
        k.m.single_latches();
        k.m.write();
    }

    #[test]
    fn simplify_cfg_ignores_unreachable_preds_fold_only_and_dead() {
        for passes in [FOLD, ALL] {
            let mut k = kit();
            let i32t = k.m.int(32);
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let x = k.m.call(k.b, k.reads, vec![k0, k0]);
            let c = k.m.cmp(k.b, pred::IULT, x, k1);
            let b = k.m.new_block();
            let u1 = k.m.new_block();
            let u2 = k.m.new_block();
            k.m.terminate(k.b, Term::Br(b));
            let p = k.m.phi(b, i32t);
            k.m.set_phi(p, vec![(x, k.b)]);
            k.m.call(b, k.writes, vec![p, k0]);
            k.m.terminate(b, Term::Ret);
            let bt = k.m.bool(true);
            let uc = k.m.bin(u1, Bin::Xor, c, bt);
            let _ = k.m.bin(u1, Bin::Add, p, k1);
            k.m.terminate(u1, Term::CondBr(uc, u2, b));
            k.m.terminate(u2, Term::Br(u1));

            k.m.optimise(passes);
            k.m.write();
        }
    }

    #[test]
    fn simplify_cfg_preserves_dedicated_loop_exit() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let init_v = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_c = k.m.cmp(k.b, pred::IULT, init_v, k4);
        let h = k.m.new_block();
        let exit_edge = k.m.new_block();
        let other_arm = k.m.new_block();
        let multi_exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(init_c, h, other_arm));
        let iv = k.m.phi(h, i32t);
        let next = k.m.bin(h, Bin::Add, iv, k1);
        let cont = k.m.cmp(h, pred::IULT, next, k4);
        k.m.terminate(h, Term::CondBr(cont, h, exit_edge));
        k.m.set_phi(iv, vec![(k0, k.b), (next, h)]);
        k.m.terminate(exit_edge, Term::Br(multi_exit));
        k.m.call(other_arm, k.writes, vec![init_v, k1]);
        k.m.terminate(other_arm, Term::Br(multi_exit));
        k.m.call(multi_exit, k.writes, vec![init_v, k0]);
        k.m.terminate(multi_exit, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[exit_edge], "dedicated loop exit edge must be preserved");
        assert!(matches!(k.m.blocks[h].term, Some(Term::CondBr(_, back, ex)) if back == h && ex == exit_edge));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_no_shared_latch_created() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let h_out = k.m.new_block();
        let h_in = k.m.new_block();
        let l_out = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h_out));

        let iv_out = k.m.phi(h_out, i32t);
        let next_out = k.m.bin(h_out, Bin::Add, iv_out, k1);
        let cond_out = k.m.cmp(h_out, pred::IULT, next_out, k4);
        k.m.terminate(h_out, Term::CondBr(cond_out, h_in, exit));
        k.m.set_phi(iv_out, vec![(k0, k.b), (next_out, l_out)]);

        let iv_in = k.m.phi(h_in, i32t);
        let next_in = k.m.bin(h_in, Bin::Add, iv_in, k1);
        let cond_in = k.m.cmp(h_in, pred::IULT, next_in, k4);
        k.m.call(h_in, k.writes, vec![iv_in, iv_out]);
        k.m.terminate(h_in, Term::CondBr(cond_in, h_in, l_out));
        k.m.set_phi(iv_in, vec![(k0, h_out), (next_in, h_in)]);

        k.m.terminate(l_out, Term::Br(h_out));
        k.m.call(exit, k.writes, vec![next_out, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        k.m.single_latches();
        let reached = k.m.reached();
        for (b, blk) in k.m.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            if let Some(Term::CondBr(_, t, f)) = blk.term {
                assert!(
                    !((t == h_in && f == h_out) || (t == h_out && f == h_in)),
                    "block {b} must not share a latch for both loops"
                );
            }
        }
        k.m.write();
    }

    #[test]
    fn optimise_final_dce_runs_after_last_cfg_change() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let dead_arg = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cmp = k.m.cmp(k.b, pred::IULT, dead_arg, k1);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cmp, e1, e2));
        k.m.terminate(e1, Term::Br(exit));
        k.m.terminate(e2, Term::Br(exit));
        k.m.call(exit, k.writes, vec![k0, k1]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, k.b), [[k0, k1]]);
        assert!(
            !k.m.funcs.iter().any(|f| f.name == "dx.op.bufferLoad.i32"),
            "now-unused ReadOnly declaration must be dropped after final DCE"
        );
        k.m.write();
    }

    #[test]
    fn optimise_single_pass_flags_do_not_panic() {
        for flag in [DEAD, FOLD, FIRST, HOIST, 0] {
            let mut m = build_random_module(7);
            m.optimise(flag);
            m.write();
        }
    }

    #[test]
    fn optimise_is_idempotent_with_cfg_simplification() {
        for seed in 0..30u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let b1 = m.write();
            m.optimise(ALL);
            let b2 = m.write();
            assert_eq!(b1, b2, "optimise(ALL) not idempotent on seed {seed}");
        }
    }

    #[test]
    fn loads_lanes_reuse_after_coalesce_but_not_across_join() {
        let build_wave_kit = || {
            let mut k = kit();
            let i1 = k.m.int(1);
            let i32t = k.m.int(32);
            let wty = k.m.func_ty(i1, vec![i32t, i1]);
            k.m.ptr(wty);
            let wave = k.m.function("waveAnyTrue.i1", wty, Some(Attr::ReadOnly), false);
            (k, wave)
        };
        let wave_calls = |m: &Module| -> usize {
            let reached = m.reached();
            m.blocks
                .iter()
                .enumerate()
                .filter(|&(b, _)| reached[b])
                .flat_map(|(_, blk)| blk.body.iter())
                .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "waveAnyTrue.i1"))
                .count()
        };

        let (mut k, wave) = build_wave_kit();
        let (k0, k1, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(101));
        let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
        let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
        let w1 = k.m.call(k.b, wave, vec![op101, bcond]);
        let b1 = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b1));
        let w2 = k.m.call(b1, wave, vec![op101, bcond]);
        let s1 = k.m.select(b1, w1, k1, k0);
        let s2 = k.m.select(b1, w2, k1, k0);
        let sum = k.m.bin(b1, Bin::Add, s1, s2);
        k.m.call(b1, k.writes, vec![sum, k0]);
        k.m.terminate(b1, Term::Ret);
        k.m.optimise(ALL);
        assert_eq!(wave_calls(&k.m), 1, "wave ops must reuse once b -> b1 coalesces");
        k.m.write();

        let (mut k, wave) = build_wave_kit();
        let (k0, k1, k2, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(101));
        let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
        let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
        let w_pre = k.m.call(k.b, wave, vec![op101, bcond]);
        let (bt, bf, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(bcond, bt, bf));
        k.m.call(bt, k.writes, vec![k1, k0]);
        k.m.terminate(bt, Term::Br(join));
        k.m.call(bf, k.writes, vec![k2, k0]);
        k.m.terminate(bf, Term::Br(join));
        let w_join = k.m.call(join, wave, vec![op101, bcond]);
        let s_pre = k.m.select(join, w_pre, k1, k0);
        let s_join = k.m.select(join, w_join, k1, k0);
        let sum = k.m.bin(join, Bin::Add, s_pre, s_join);
        k.m.call(join, k.writes, vec![sum, k1]);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(ALL);
        assert_eq!(wave_calls(&k.m), 2, "wave op in join must not reuse pre-branch wave op");
        k.m.write();
    }

    #[test]
    fn retype_float_phis_eliminates_loop_bitcasts_preserves_bits_and_validates() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_nzero, k_denorm, k_nan) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x8000_0000),
            k.m.i32(0x0000_0001),
            k.m.i32(0x7fc0_0001),
        );
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let pick_nan = k.m.cmp(k.b, pred::EQ, init_bits, k0);
        let pick_denorm = k.m.cmp(k.b, pred::EQ, init_bits, k1);
        let br_nan = k.m.new_block();
        let br_other = k.m.new_block();
        let br_denorm = k.m.new_block();
        let br_nzero = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(pick_nan, br_nan, br_other));
        k.m.terminate(br_other, Term::CondBr(pick_denorm, br_denorm, br_nzero));
        k.m.terminate(br_nan, Term::Br(head));
        k.m.terminate(br_denorm, Term::Br(head));
        k.m.terminate(br_nzero, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let f_phi = k.m.phi(head, i32t);
        let f_val = k.m.cast(head, Cast::Bitcast, f_phi, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let f_next = k.m.bin(head, Bin::Add, f_val, one_f);
        let f_next_i = k.m.cast(head, Cast::Bitcast, f_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(
            idx,
            vec![(k0, br_nan), (k0, br_denorm), (k0, br_nzero), (next_idx, head)],
        );
        k.m.set_phi(
            f_phi,
            vec![
                (k_nan, br_nan),
                (k_denorm, br_denorm),
                (k_nzero, br_nzero),
                (f_next_i, head),
            ],
        );

        let f_exit = k.m.cast(exit, Cast::Bitcast, f_phi, f32t);
        let f_exit_scaled = k.m.bin(exit, Bin::Add, f_exit, one_f);
        let f_exit_int = k.m.cast(exit, Cast::FpToSi, f_exit_scaled, i32t);
        let out_mix = k.m.bin(exit, Bin::Add, f_exit_int, idx);
        k.m.call(exit, k.writes, vec![k0, out_mix]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let V::Inst(idx_id) = idx else { unreachable!() };
        let V::Inst(f_phi_id) = f_phi else { unreachable!() };
        assert_eq!(k.m.insts[idx_id as usize].ty, i32t, "integer induction phi stays i32");
        assert_eq!(k.m.insts[f_phi_id as usize].ty, f32t, "float loop phi must retype to f32");
        let Op::Phi(inc) = &k.m.insts[f_phi_id as usize].op else {
            panic!()
        };
        let has_bits = |bits: u32| {
            inc.iter().any(|&(v, _)| match v {
                V::Const(c) => matches!(k.m.consts[c as usize].1, Const::Float(b) if b == bits),
                _ => false,
            })
        };
        assert!(has_bits(0x7fc0_0001), "qNaN payload bit pattern must be preserved");
        assert!(has_bits(0x0000_0001), "denormal bit pattern must be preserved");
        assert!(has_bits(0x8000_0000), "-0.0 bit pattern must be preserved");
        assert!(inc.iter().any(|&(v, _)| v == f_next), "backedge must take f_next directly");

        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 1;
        let ud = s.user_data_handle();
        let (e, si32, sf32) = (s.entry, s.t.i32, s.t.f32);
        let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![sf32; 4]);
        let (sk0, sk1, sk4) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let seed_cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, sk0]);
        let seed_f = s.m.extract(e, seed_cb, 0);
        let seed_f_i = s.m.cast(e, Cast::Bitcast, seed_f, si32);
        let head_b = s.m.new_block();
        let exit_b = s.m.new_block();
        s.m.terminate(e, Term::Br(head_b));
        let i_phi = s.m.phi(head_b, si32);
        let acc_i_phi = s.m.phi(head_b, si32);
        let acc_f = s.m.cast(head_b, Cast::Bitcast, acc_i_phi, sf32);
        let half_f = s.m.f32(0.5f32.to_bits());
        let acc_next_f = s.m.bin(head_b, Bin::Add, acc_f, half_f);
        let acc_next_i = s.m.cast(head_b, Cast::Bitcast, acc_next_f, si32);
        let i_next = s.m.bin(head_b, Bin::Add, i_phi, sk1);
        let cont = s.m.cmp(head_b, pred::IULT, i_next, sk4);
        s.m.terminate(head_b, Term::CondBr(cont, head_b, exit_b));
        s.m.set_phi(i_phi, vec![(sk0, e), (i_next, head_b)]);
        s.m.set_phi(acc_i_phi, vec![(seed_f_i, e), (acc_next_i, head_b)]);
        let final_f = s.m.cast(exit_b, Cast::Bitcast, acc_i_phi, sf32);
        let uav = s.heap_handle(exit_b, sk0, false, false, (11 | 0x1000, 0));
        let undef_f = s.m.undef(sf32);
        let undef = s.m.undef(si32);
        let mask1 = k_mask(&mut s.m);
        s.op(
            exit_b,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, sk0, undef, final_f, undef_f, undef_f, undef_f, mask1, sk4],
        );
        s.m.terminate(exit_b, Term::Ret);

        let V::Inst(acc_phi_id) = acc_i_phi else { unreachable!() };
        s.m.optimise(ALL);
        assert_eq!(s.m.insts[acc_phi_id as usize].ty, sf32);
        let mut dxil = s.finish();
        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path() {
            let mut v = crate::emit::validator::Validator::load(Some(&path))
                .expect("Windows SDK dxil.dll validator should load");
            v.validate(&mut dxil).unwrap();
        }
    }

    fn k_mask(m: &mut Module) -> V {
        m.i8(1)
    }

    #[test]
    fn retype_float_phis_rejects_signaling_nan_bits() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, k_snan, k_inf) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(0x7f80_0001),
            k.m.i32(0x7f80_0000),
        );
        let sel_in = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::EQ, sel_in, k0);
        let (br_a, br_b, head, exit) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(k.b, Term::CondBr(cond, br_a, br_b));
        k.m.terminate(br_a, Term::Br(head));
        k.m.terminate(br_b, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let snan_phi = k.m.phi(head, i32t);
        let inf_phi = k.m.phi(head, i32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let snan_f = k.m.cast(head, Cast::Bitcast, snan_phi, f32t);
        let snan_next = k.m.bin(head, Bin::Add, snan_f, one_f);
        let snan_next_i = k.m.cast(head, Cast::Bitcast, snan_next, i32t);
        let inf_f = k.m.cast(head, Cast::Bitcast, inf_phi, f32t);
        let inf_next = k.m.bin(head, Bin::Add, inf_f, one_f);
        let inf_next_i = k.m.cast(head, Cast::Bitcast, inf_next, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.terminate(head, Term::CondBr(more, head, exit));
        k.m.set_phi(idx, vec![(k0, br_a), (k0, br_b), (next_idx, head)]);
        k.m.set_phi(
            snan_phi,
            vec![(k_snan, br_a), (k_inf, br_b), (snan_next_i, head)],
        );
        k.m.set_phi(
            inf_phi,
            vec![(k_inf, br_a), (k_inf, br_b), (inf_next_i, head)],
        );

        let snan_out = k.m.cast(exit, Cast::Bitcast, snan_phi, f32t);
        let inf_out = k.m.cast(exit, Cast::Bitcast, inf_phi, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, snan_out, inf_out);
        let sum_i = k.m.cast(exit, Cast::FpToUi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let V::Inst(snan_id) = snan_phi else { unreachable!() };
        let V::Inst(inf_id) = inf_phi else { unreachable!() };
        assert_eq!(k.m.insts[snan_id as usize].ty, i32t, "sNaN incoming phi must remain i32");
        assert_eq!(k.m.insts[inf_id as usize].ty, f32t, "Inf incoming phi may retype to f32");
        k.m.write();
    }

    #[test]
    fn retype_float_phis_prunes_candidates_feeding_unretyped_cyclic_i32_phi() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
        let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);

        let loop1 = k.m.new_block();
        let loop2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(loop1));

        let idx = k.m.phi(loop1, i32t);
        let p = k.m.phi(loop1, i32t);
        let s = k.m.phi(loop1, i32t);
        let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
        let one_f = k.m.f32(1.0f32.to_bits());
        let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
        let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
        let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
        let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
        k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
        k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
        k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
        k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);

        let q = k.m.phi(loop2, i32t);
        let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
        k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
        k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));

        let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
        let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
        let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
        let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(!k.m.retype_float_phis());
        for phi_v in [p, s, q] {
            let V::Inst(id) = phi_v else { unreachable!() };
            let phi_ty = k.m.insts[id as usize].ty;
            assert_eq!(phi_ty, i32t, "PHI {id} must stay i32");
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            for &(v, _) in inc {
                assert_eq!(
                    k.m.type_of(v),
                    phi_ty,
                    "PHI {id} incoming {v:?} must match PHI type"
                );
            }
        }
        k.m.write();
    }

    #[test]
    fn retype_float_phis_rejects_negative_and_max_payload_snan() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1, one_f) = (k.m.i32(0), k.m.i32(1), k.m.f32(1.0f32.to_bits()));
        let (k_nsnan, k_msnan, k_qnan, k_ninf, k_ndenorm) = (
            k.m.i32(0xff80_0001),
            k.m.i32(0x7fbf_ffff),
            k.m.i32(0xffc0_0001),
            k.m.i32(0xff80_0000),
            k.m.i32(0x8000_0001),
        );
        let sel = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c1 = k.m.cmp(k.b, pred::EQ, sel, k0);
        let b1 = k.m.new_block();
        let b2 = k.m.new_block();
        let head = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(c1, b1, b2));
        k.m.terminate(b1, Term::Br(head));
        k.m.terminate(b2, Term::Br(head));

        let idx = k.m.phi(head, i32t);
        let next_idx = k.m.bin(head, Bin::Add, idx, k1);
        let more = k.m.cmp(head, pred::IULT, next_idx, k1);
        k.m.set_phi(idx, vec![(k0, b1), (k0, b2), (next_idx, head)]);

        let make_loop_phi = |m: &mut Module, init_a: V, init_b: V| {
            let p = m.phi(head, i32t);
            let pf = m.cast(head, Cast::Bitcast, p, f32t);
            let next_f = m.bin(head, Bin::Add, pf, one_f);
            let next_i = m.cast(head, Cast::Bitcast, next_f, i32t);
            m.set_phi(p, vec![(init_a, b1), (init_b, b2), (next_i, head)]);
            (p, m.cast(exit, Cast::Bitcast, p, f32t))
        };

        let (p_nsnan, u_nsnan) = make_loop_phi(&mut k.m, k_nsnan, k_ninf);
        let (p_msnan, u_msnan) = make_loop_phi(&mut k.m, k_msnan, k_ninf);
        let (p_ok, u_ok) = make_loop_phi(&mut k.m, k_qnan, k_ninf);
        let (p_nd, u_nd) = make_loop_phi(&mut k.m, k_ndenorm, k_qnan);
        k.m.terminate(head, Term::CondBr(more, head, exit));

        let s1 = k.m.bin(exit, Bin::Add, u_nsnan, u_msnan);
        let s2 = k.m.bin(exit, Bin::Add, u_ok, u_nd);
        let sum = k.m.bin(exit, Bin::Add, s1, s2);
        let out_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
        k.m.call(exit, k.writes, vec![k0, out_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(k.m.retype_float_phis());
        let ty_of = |v: V| -> Ty { k.m.type_of(v) };
        assert_eq!(ty_of(p_nsnan), i32t, "negative sNaN 0xff80_0001 must stay i32");
        assert_eq!(ty_of(p_msnan), i32t, "max-payload sNaN 0x7fbf_ffff must stay i32");
        assert_eq!(ty_of(p_ok), f32t, "0xffc0_0001 / 0xff80_0000 must retype to f32");
        assert_eq!(ty_of(p_nd), f32t, "0x8000_0001 / 0xffc0_0001 must retype to f32");

        let float_bits_in_phi = |phi: V| -> Vec<u32> {
            let V::Inst(id) = phi else { unreachable!() };
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            inc.iter()
                .filter_map(|&(v, _)| match v {
                    V::Const(c) => match k.m.consts[c as usize].1 {
                        Const::Float(b) => Some(b),
                        _ => None,
                    },
                    _ => None,
                })
                .collect()
        };
        assert_eq!(float_bits_in_phi(p_ok), vec![0xffc0_0001, 0xff80_0000]);
        assert_eq!(float_bits_in_phi(p_nd), vec![0x8000_0001, 0xffc0_0001]);
        k.m.write();
    }

    #[test]
    fn retype_float_phis_swapped_header_phis() {
        let mut results: Vec<[bool; 2]> = Vec::new();
        for p_first in [true, false] {
            let mut k = kit();
            let (i32t, f32t) = (k.m.int(32), k.m.float());
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
            let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
            let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
            let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
            let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
            let bb = k.m.cast(k.b, Cast::Bitcast, fb, i32t);
            let l = k.m.new_block();
            let exit = k.m.new_block();
            k.m.terminate(k.b, Term::Br(l));

            let (p, q) = if p_first {
                (k.m.phi(l, i32t), k.m.phi(l, i32t))
            } else {
                let q = k.m.phi(l, i32t);
                let p = k.m.phi(l, i32t);
                (p, q)
            };
            k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
            k.m.set_phi(q, vec![(bb, k.b), (p, l)]);
            let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
            let qf = k.m.cast(l, Cast::Bitcast, q, f32t);
            let cnt = k.m.call(l, k.reads, vec![k1, k0]);
            let cont = k.m.cmp(l, pred::NE, cnt, k0);
            k.m.terminate(l, Term::CondBr(cont, l, exit));
            let sum = k.m.bin(exit, Bin::Add, pf, qf);
            let sum_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
            k.m.call(exit, k.writes, vec![k0, sum_i]);
            k.m.terminate(exit, Term::Ret);

            assert!(k.m.retype_float_phis());
            for phi in [p, q] {
                let V::Inst(id) = phi else { unreachable!() };
                assert_eq!(k.m.insts[id as usize].ty, f32t);
                let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                    panic!()
                };
                for &(v, _) in inc {
                    assert_eq!(k.m.type_of(v), f32t);
                }
            }
            k.m.write();
            results.push([k.m.type_of(p) == f32t, k.m.type_of(q) == f32t]);
        }
        assert_eq!(results[0], [true, true]);
        assert_eq!(results[0], results[1]);
    }

    #[test]
    fn retype_float_phis_duplicate_pred_entries_stay_identical() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k_const, k_undef) = (k.m.i32(0), k.m.i32(0x3f80_0000), k.m.undef(i32t));
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, r, k0);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, h, h));

        let p_const = k.m.phi(h, i32t);
        let p_undef = k.m.phi(h, i32t);
        k.m.set_phi(p_const, vec![(k_const, k.b), (k_const, k.b)]);
        k.m.set_phi(p_undef, vec![(k_undef, k.b), (k_undef, k.b)]);
        let f1 = k.m.cast(h, Cast::Bitcast, p_const, f32t);
        let f2 = k.m.cast(h, Cast::Bitcast, p_undef, f32t);
        let sum = k.m.bin(h, Bin::Add, f1, f2);
        let sum_i = k.m.cast(h, Cast::Bitcast, sum, i32t);
        k.m.call(h, k.writes, vec![k0, sum_i]);
        k.m.terminate(h, Term::Ret);

        assert!(k.m.retype_float_phis());
        for phi in [p_const, p_undef] {
            let V::Inst(id) = phi else { unreachable!() };
            assert_eq!(k.m.insts[id as usize].ty, f32t);
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            assert_eq!(inc.len(), 2);
            assert_eq!(inc[0], inc[1], "duplicate pred entries must stay identical V");
        }
        k.m.write();
    }

    #[test]
    fn retype_float_phis_idempotent_and_no_f32_type() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let h = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h));
        let p = k.m.phi(h, i32t);
        k.m.set_phi(p, vec![(r, k.b)]);
        k.m.call(h, k.writes, vec![k0, p]);
        k.m.terminate(h, Term::Ret);
        assert!(!k.m.retype_float_phis());
        k.m.write();

        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (k0, kf) = (k2.m.i32(0), k2.m.f32(1.0f32.to_bits()));
        let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
        let rf = k2.m.cast(k2.b, Cast::SiToFp, r, f32t);
        let rbi = k2.m.cast(k2.b, Cast::Bitcast, rf, i32t);
        let br_f = k2.m.cmp(k2.b, pred::NE, r, k0);
        let (b1, b2, j) = (k2.m.new_block(), k2.m.new_block(), k2.m.new_block());
        k2.m.terminate(k2.b, Term::CondBr(br_f, b1, b2));
        k2.m.terminate(b1, Term::Br(j));
        k2.m.terminate(b2, Term::Br(j));
        let phi = k2.m.phi(j, i32t);
        let one_bits = k2.m.i32(0x3f80_0000);
        k2.m.set_phi(phi, vec![(rbi, b1), (one_bits, b2)]);
        let used = k2.m.cast(j, Cast::Bitcast, phi, f32t);
        let sum = k2.m.bin(j, Bin::Add, used, kf);
        let sum_i = k2.m.cast(j, Cast::Bitcast, sum, i32t);
        k2.m.call(j, k2.writes, vec![k0, sum_i]);
        k2.m.terminate(j, Term::Ret);
        assert!(k2.m.retype_float_phis());
        assert!(!k2.m.retype_float_phis(), "second retype call must return false");
        k2.m.write();
    }

    #[test]
    fn address_clamp_folds_only_within_the_limit() {
        let mut k = kit();
        let ty = k.m.int(32);
        let ft = k.m.func_ty(ty, vec![ty; 3]);
        let binary = k.m.function("dx.op.binary.i32", ft, Some(Attr::ReadNone), false);
        let (op, zero, two, five) = (k.m.i32(40), k.m.i32(0), k.m.i32(2), k.m.i32(5));
        let addr = k.m.call(k.b, k.reads, vec![zero, zero]);
        let index = k.m.bin(k.b, Bin::LShr, addr, five);
        let byte = k.m.bin(k.b, Bin::Shl, index, two);
        let max = k.m.i32(0x1FFF_FFFC);
        let below = k.m.i32(0x1FFF_FFFB);
        let slot = k.m.call(k.b, binary, vec![op, addr, below]);
        let slot_byte = k.m.bin(k.b, Bin::Shl, slot, two);
        let unbounded = k.m.bin(k.b, Bin::Shl, addr, two);
        let mut fold = |x, limit| {
            let V::Inst(i) = k.m.call(k.b, binary, vec![op, x, limit]) else { unreachable!() };
            k.m.simplify(i, &mut false)
        };
        assert_eq!(fold(byte, max), Some(byte));
        assert_eq!(fold(byte, below), None);
        assert_eq!(fold(slot_byte, max), None);
        assert_eq!(fold(unbounded, max), None);
        assert_eq!(fold(max, below), Some(below));
        assert_eq!(fold(zero, below), Some(zero));
    }

    #[test]
    fn bitcast_select_fold() {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let k0 = k.m.i32(0);
        let r = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::NE, r, k0);
        let fa = k.m.cast(k.b, Cast::SiToFp, r, f32t);
        let bc_fa = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
        let undef_i = k.m.undef(i32t);
        let sel = k.m.select(k.b, cond, bc_fa, undef_i);
        let bc_sel = k.m.cast(k.b, Cast::Bitcast, sel, f32t);
        let out_i = k.m.cast(k.b, Cast::FpToSi, bc_sel, i32t);
        k.m.call(k.b, k.writes, vec![k0, out_i]);
        k.m.terminate(k.b, Term::Ret);

        let V::Inst(sel_id) = bc_sel else { unreachable!() };
        k.m.optimise(FOLD | DEAD);
        assert!(matches!(
            k.m.insts[sel_id as usize].op,
            Op::Select(c, a, b) if c == cond && a == fa && matches!(b, V::Const(ci) if k.m.consts[ci as usize] == (f32t, Const::Undef))
        ));
        k.m.write();

        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (k0, k_one_bits, k_snan) = (k2.m.i32(0), k2.m.i32(0x3f80_0000), k2.m.i32(0x7f80_0001));
        let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
        let cond = k2.m.cmp(k2.b, pred::NE, r, k0);
        let sel = k2.m.select(k2.b, cond, k_one_bits, k_snan);
        let bc_sel = k2.m.cast(k2.b, Cast::Bitcast, sel, f32t);
        let out_i = k2.m.cast(k2.b, Cast::FpToSi, bc_sel, i32t);
        k2.m.call(k2.b, k2.writes, vec![k0, out_i]);
        k2.m.terminate(k2.b, Term::Ret);

        let consts_before = k2.m.consts.len();
        let mut changed = false;
        let V::Inst(bc_id) = bc_sel else { unreachable!() };
        assert_eq!(k2.m.simplify(bc_id, &mut changed), None);
        assert!(!changed, "sNaN second arm must not fold");
        assert_eq!(
            k2.m.consts.len(),
            consts_before,
            "failed select-bitcast fold must not leak first-arm f32 constant"
        );
    }

    #[test]
    fn canonical_facts_propagate_flipped_comparisons() {
        let Diamond {
            k: Kit { mut m, writes, .. },
            x,
            y,
            then,
            other,
        } = diamond();
        let flipped_true = m.cmp(then, pred::IUGT, y, x);
        let flipped_false = m.cmp(then, pred::IULE, y, x);
        let s1 = m.select(then, flipped_true, x, y);
        let s2 = m.select(then, flipped_false, x, y);
        m.call(then, writes, vec![s1, s2]);
        let o1 = m.cmp(other, pred::IULE, y, x);
        let o2 = m.cmp(other, pred::IUGT, y, x);
        let s3 = m.select(other, o1, x, y);
        let s4 = m.select(other, o2, x, y);
        m.call(other, writes, vec![s3, s4]);
        m.optimise(FOLD | FACTS | DEAD);
        assert_eq!(stores(&m, then), [[x, y]]);
        assert_eq!(stores(&m, other), [[x, y]]);
        m.write();
    }

    #[test]
    fn canonical_reuse_dedups_flipped_int_and_float_compares() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let fx = m.cast(b, Cast::Bitcast, x, f32t);
        let fy = m.cast(b, Cast::Bitcast, y, f32t);

        let ci1 = m.cmp(b, pred::IULT, x, y);
        let ci2 = m.cmp(b, pred::IUGT, y, x);
        let eq1 = m.cmp(b, pred::EQ, x, y);
        let eq2 = m.cmp(b, pred::EQ, y, x);
        let cf1 = m.cmp(b, pred::OLT, fx, fy);
        let cf2 = m.cmp(b, pred::OGT, fy, fx);
        let uf1 = m.cmp(b, pred::ULT, fx, fy);
        let uf2 = m.cmp(b, pred::UGT, fy, fx);

        let s_int = m.select(b, ci2, x, y);
        let s_eq = m.select(b, eq2, x, y);
        let s_ord = m.select(b, cf2, x, y);
        let s_unord = m.select(b, uf2, x, y);
        m.call(b, writes, vec![s_int, s_eq]);
        m.call(b, writes, vec![s_ord, s_unord]);
        m.terminate(b, Term::Ret);

        m.optimise(REUSE | DEAD);
        let body = &m.blocks[b].body;
        assert_eq!(body.iter().filter(|&&id| matches!(m.insts[id as usize].op, Op::Cmp(..))).count(), 4);
        let cmp_conds: Vec<V> = body
            .iter()
            .filter_map(|&id| match m.insts[id as usize].op {
                Op::Select(c, _, _) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(cmp_conds, vec![ci1, eq1, cf1, uf1]);
        m.write();
    }

    fn eval_float_cmp(p: u8, x_bits: u32, y_bits: u32) -> bool {
        let a = f32::from_bits(x_bits);
        let b = f32::from_bits(y_bits);
        if a.is_nan() || b.is_nan() {
            (p & 8) != 0
        } else {
            (p & 1 != 0 && a == b) || (p & 2 != 0 && a > b) || (p & 4 != 0 && a < b)
        }
    }

    fn eval_int_cmp(p: u8, x: u32, y: u32) -> bool {
        match p {
            pred::EQ => x == y,
            pred::NE => x != y,
            pred::IUGT => x > y,
            pred::IUGE => x >= y,
            pred::IULT => x < y,
            pred::IULE => x <= y,
            pred::SGT => (x as i32) > (y as i32),
            pred::SGE => (x as i32) >= (y as i32),
            pred::SLT => (x as i32) < (y as i32),
            pred::SLE => (x as i32) <= (y as i32),
            _ => panic!("unexpected integer predicate {p}"),
        }
    }

    #[test]
    fn canonical_cmp_preserves_semantics_exhaustively() {
        let float_vals: [u32; 10] = [
            0x7fc0_0001,
            0xffc0_0001,
            0xff80_0000,
            (-1.0f32).to_bits(),
            0x8000_0000,
            0x0000_0000,
            0x8000_0001,
            0x0000_0001,
            1.0f32.to_bits(),
            0x7f80_0000,
        ];
        for p in 1..=14u8 {
            for (vx, vy) in [(V::Inst(0), V::Inst(1)), (V::Inst(1), V::Inst(0))] {
                let (cp, cx, cy) = canonical_cmp(p, vx, vy);
                let (cp2, cx2, cy2) = canonical_cmp(cp, cx, cy);
                assert_eq!((cp, cx, cy), (cp2, cx2, cy2), "idempotence failed for fcmp {p}");
                for &x in &float_vals {
                    for &y in &float_vals {
                        let (rx, ry) = if vx == V::Inst(0) { (x, y) } else { (y, x) };
                        let (cx_bits, cy_bits) = if cx == vx { (rx, ry) } else { (ry, rx) };
                        assert_eq!(
                            eval_float_cmp(p, rx, ry),
                            eval_float_cmp(cp, cx_bits, cy_bits),
                            "fcmp {p} -> {cp} mismatch on ({x:#x}, {y:#x})"
                        );
                    }
                }
            }
        }
        let int_vals: [u32; 5] = [0, 1, i32::MAX as u32, i32::MIN as u32, u32::MAX];
        for p in pred::EQ..=pred::SLE {
            for (vx, vy) in [(V::Inst(0), V::Inst(1)), (V::Inst(1), V::Inst(0))] {
                let (cp, cx, cy) = canonical_cmp(p, vx, vy);
                let (cp2, cx2, cy2) = canonical_cmp(cp, cx, cy);
                assert_eq!((cp, cx, cy), (cp2, cx2, cy2), "idempotence failed for icmp {p}");
                for &x in &int_vals {
                    for &y in &int_vals {
                        let (rx, ry) = if vx == V::Inst(0) { (x, y) } else { (y, x) };
                        let (cx_bits, cy_bits) = if cx == vx { (rx, ry) } else { (ry, rx) };
                        assert_eq!(
                            eval_int_cmp(p, rx, ry),
                            eval_int_cmp(cp, cx_bits, cy_bits),
                            "icmp {p} -> {cp} mismatch on ({x:#x}, {y:#x})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn opposite_is_exact_negation() {
        let float_vals: [u32; 8] = [
            0x7fc0_0001,
            0xffc0_0000,
            0xff80_0000,
            0x8000_0000,
            0x0000_0000,
            0x8000_0001,
            1.0f32.to_bits(),
            0x7f80_0000,
        ];
        for p in 1..=14u8 {
            let opp = opposite(p);
            for &x in &float_vals {
                for &y in &float_vals {
                    assert_eq!(
                        eval_float_cmp(opp, x, y),
                        !eval_float_cmp(p, x, y),
                        "opposite({p})={opp} failed on ({x:#x}, {y:#x})"
                    );
                }
            }
        }
        let int_vals: [u32; 5] = [0, 1, i32::MAX as u32, i32::MIN as u32, u32::MAX];
        for p in pred::EQ..=pred::SLE {
            let opp = opposite(p);
            for &x in &int_vals {
                for &y in &int_vals {
                    assert_eq!(
                        eval_int_cmp(opp, x, y),
                        !eval_int_cmp(p, x, y),
                        "opposite({p})={opp} failed on ({x:#x}, {y:#x})"
                    );
                }
            }
        }
    }

    #[test]
    fn inst_key_hash_eq_contract_all_cmp_preds() {
        let Kit { mut m, b, reads, .. } = kit();
        let (one, two) = (m.i32(1), m.i32(2));
        let a = m.call(b, reads, vec![one, one]);
        let c = m.call(b, reads, vec![two, two]);
        let preds: Vec<u8> = (1..=14).chain(pred::EQ..=pred::SLE).collect();
        let mut ids = Vec::new();
        for &p in &preds {
            for (x, y) in [(a, c), (c, a), (a, a)] {
                let V::Inst(id) = m.cmp(b, p, x, y) else { unreachable!() };
                ids.push(id);
            }
        }
        let hashes: Vec<u64> = ids
            .iter()
            .map(|&id| inst_key_hash(&m.insts, &m.types, id).expect("cmp keyable"))
            .collect();
        for (i_idx, &id1) in ids.iter().enumerate() {
            for (j_idx, &id2) in ids.iter().enumerate() {
                if inst_key_eq(&m.insts, &m.types, id1, id2) {
                    assert_eq!(
                        hashes[i_idx], hashes[j_idx],
                        "hash mismatch for equal cmp instructions {id1} and {id2}"
                    );
                }
            }
        }
    }

    #[test]
    fn facts_float_else_arm_keeps_ordered_ge() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let fx = m.cast(b, Cast::Bitcast, x, f32t);
        let fy = m.cast(b, Cast::Bitcast, y, f32t);
        let cond = m.cmp(b, pred::OLT, fx, fy);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(cond, then, other));
        m.terminate(join, Term::Ret);

        let t_ogt = m.cmp(then, pred::OGT, fy, fx);
        let t_uge = m.cmp(then, pred::UGE, fx, fy);
        let s_t1 = m.select(then, t_ogt, x, y);
        let s_t2 = m.select(then, t_uge, x, y);
        m.call(then, writes, vec![s_t1, s_t2]);
        m.terminate(then, Term::Br(join));

        let o_oge = m.cmp(other, pred::OGE, fx, fy);
        let o_uge = m.cmp(other, pred::UGE, fx, fy);
        let o_ule = m.cmp(other, pred::ULE, fy, fx);
        let o_ogt = m.cmp(other, pred::OGT, fy, fx);
        let s_keep = m.select(other, o_oge, x, y);
        let s_uge = m.select(other, o_uge, x, y);
        let s_ule = m.select(other, o_ule, x, y);
        let s_ogt = m.select(other, o_ogt, x, y);
        m.call(other, writes, vec![s_keep, s_uge]);
        m.call(other, writes, vec![s_ule, s_ogt]);
        m.terminate(other, Term::Br(join));

        m.optimise(FOLD | FACTS | DEAD);
        assert_eq!(stores(&m, then), [[x, y]]);
        assert_eq!(stores(&m, other), [[s_keep, x], [x, y]]);
        let V::Inst(oge_id) = o_oge else { unreachable!() };
        assert!(m.blocks[other].body.contains(&oge_id));
        m.write();
    }

    #[test]
    fn facts_symmetric_eq_ord_flipped() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let fx = m.cast(b, Cast::Bitcast, x, f32t);
        let fy = m.cast(b, Cast::Bitcast, y, f32t);

        let ceq = m.cmp(b, pred::EQ, x, y);
        let (t1, e1, mid) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(ceq, t1, e1));
        let t_eq = m.cmp(t1, pred::EQ, y, x);
        let t_ne = m.cmp(t1, pred::NE, y, x);
        let s1 = m.select(t1, t_eq, x, y);
        let s2 = m.select(t1, t_ne, x, y);
        m.call(t1, writes, vec![s1, s2]);
        m.terminate(t1, Term::Br(mid));
        let e_ne = m.cmp(e1, pred::NE, y, x);
        let e_eq = m.cmp(e1, pred::EQ, y, x);
        let s3 = m.select(e1, e_ne, x, y);
        let s4 = m.select(e1, e_eq, x, y);
        m.call(e1, writes, vec![s3, s4]);
        m.terminate(e1, Term::Br(mid));

        let foeq = m.cmp(mid, pred::OEQ, fx, fy);
        let (t2, e2, mid2) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(mid, Term::CondBr(foeq, t2, e2));
        let ft_eq = m.cmp(t2, pred::OEQ, fy, fx);
        let ft_une = m.cmp(t2, pred::UNE, fy, fx);
        let fs1 = m.select(t2, ft_eq, x, y);
        let fs2 = m.select(t2, ft_une, x, y);
        m.call(t2, writes, vec![fs1, fs2]);
        m.terminate(t2, Term::Br(mid2));
        let fe_une = m.cmp(e2, pred::UNE, fy, fx);
        let fe_oeq = m.cmp(e2, pred::OEQ, fy, fx);
        let fs3 = m.select(e2, fe_une, x, y);
        let fs4 = m.select(e2, fe_oeq, x, y);
        m.call(e2, writes, vec![fs3, fs4]);
        m.terminate(e2, Term::Br(mid2));

        let cord = m.cmp(mid2, pred::ORD, fx, fy);
        let (t3, e3, exit) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(mid2, Term::CondBr(cord, t3, e3));
        let t_ord = m.cmp(t3, pred::ORD, fy, fx);
        let t_uno = m.cmp(t3, pred::UNO, fy, fx);
        let os1 = m.select(t3, t_ord, x, y);
        let os2 = m.select(t3, t_uno, x, y);
        m.call(t3, writes, vec![os1, os2]);
        m.terminate(t3, Term::Br(exit));
        let e_uno = m.cmp(e3, pred::UNO, fy, fx);
        let e_ord = m.cmp(e3, pred::ORD, fy, fx);
        let os3 = m.select(e3, e_uno, x, y);
        let os4 = m.select(e3, e_ord, x, y);
        m.call(e3, writes, vec![os3, os4]);
        m.terminate(e3, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        m.optimise(FOLD | FACTS | DEAD);
        for blk in [t1, e1, t2, e2, t3, e3] {
            assert_eq!(stores(&m, blk), [[x, y]], "block {blk} failed symmetric facts");
        }
        m.write();
    }

    #[test]
    fn facts_signed_unsigned_not_conflated() {
        let Diamond { k: Kit { mut m, writes, .. }, x, y, then, other } = diamond();
        let sgt = m.cmp(then, pred::SGT, y, x);
        let s = m.select(then, sgt, x, y);
        m.call(then, writes, vec![s, x]);
        m.optimise(FOLD | FACTS | DEAD);
        assert_eq!(stores(&m, then), [[s, x]], "unsigned branch must not fold signed SGT");
        let _ = other;
        m.write();
    }

    #[test]
    fn facts_through_and_or_xor_flipped() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let fx = m.cast(b, Cast::Bitcast, x, f32t);
        let fy = m.cast(b, Cast::Bitcast, y, f32t);
        let tr = m.bool(true);

        let ci = m.cmp(b, pred::IULT, x, y);
        let cf = m.cmp(b, pred::OLT, fx, fy);
        let conj = m.bin(b, Bin::And, ci, cf);
        let (then_and, next1, join1) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(conj, then_and, next1));
        let ci_flip = m.cmp(then_and, pred::IUGT, y, x);
        let cf_flip = m.cmp(then_and, pred::OGT, fy, fx);
        let ci_neg = m.cmp(then_and, pred::IULE, y, x);
        let cf_neg = m.cmp(then_and, pred::ULE, fy, fx);
        let sa1 = m.select(then_and, ci_flip, x, y);
        let sa2 = m.select(then_and, cf_flip, x, y);
        let sa3 = m.select(then_and, ci_neg, x, y);
        let sa4 = m.select(then_and, cf_neg, x, y);
        m.call(then_and, writes, vec![sa1, sa2]);
        m.call(then_and, writes, vec![sa3, sa4]);
        m.terminate(then_and, Term::Br(join1));

        let disj = m.bin(next1, Bin::Or, ci, cf);
        let (then_or, else_or) = (m.new_block(), m.new_block());
        m.terminate(next1, Term::CondBr(disj, then_or, else_or));
        m.terminate(then_or, Term::Br(join1));
        let ci_le = m.cmp(else_or, pred::IULE, y, x);
        let cf_ule = m.cmp(else_or, pred::ULE, fy, fx);
        let ci_pos = m.cmp(else_or, pred::IUGT, y, x);
        let cf_pos = m.cmp(else_or, pred::OGT, fy, fx);
        let so1 = m.select(else_or, ci_le, x, y);
        let so2 = m.select(else_or, cf_ule, x, y);
        let so3 = m.select(else_or, ci_pos, x, y);
        let so4 = m.select(else_or, cf_pos, x, y);
        m.call(else_or, writes, vec![so1, so2]);
        m.call(else_or, writes, vec![so3, so4]);
        m.terminate(else_or, Term::Br(join1));

        let inv = m.bin(join1, Bin::Xor, ci, tr);
        let (t_xor, e_xor, exit) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(join1, Term::CondBr(inv, t_xor, e_xor));
        let x_le = m.cmp(t_xor, pred::IULE, y, x);
        let x_gt = m.cmp(t_xor, pred::IUGT, y, x);
        let stx1 = m.select(t_xor, x_le, x, y);
        let stx2 = m.select(t_xor, x_gt, x, y);
        m.call(t_xor, writes, vec![stx1, stx2]);
        m.terminate(t_xor, Term::Br(exit));
        let e_gt = m.cmp(e_xor, pred::IUGT, y, x);
        let e_le = m.cmp(e_xor, pred::IULE, y, x);
        let sex1 = m.select(e_xor, e_gt, x, y);
        let sex2 = m.select(e_xor, e_le, x, y);
        m.call(e_xor, writes, vec![sex1, sex2]);
        m.terminate(e_xor, Term::Br(exit));
        m.terminate(exit, Term::Ret);

        m.optimise(FOLD | FACTS | DEAD);
        assert_eq!(stores(&m, then_and), [[x, x], [y, y]]);
        assert_eq!(stores(&m, else_or), [[x, x], [y, y]]);
        assert_eq!(stores(&m, t_xor), [[x, y]]);
        assert_eq!(stores(&m, e_xor), [[x, y]]);
        m.write();
    }

    #[test]
    fn facts_learn_resolves_replaced_operands() {
        let Kit { mut m, b, reads, writes } = kit();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let x_dup = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let c = m.cmp(b, pred::IULT, x_dup, y);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(c, then, other));
        let t_cmp = m.cmp(then, pred::IUGT, y, x);
        let s_then = m.select(then, t_cmp, x, y);
        m.call(then, writes, vec![s_then, x]);
        m.terminate(then, Term::Br(join));
        let o_cmp = m.cmp(other, pred::IULE, y, x);
        let s_other = m.select(other, o_cmp, x, y);
        m.call(other, writes, vec![s_other, x]);
        m.terminate(other, Term::Br(join));
        m.terminate(join, Term::Ret);

        m.optimise(FOLD | LOADS | FACTS | DEAD);
        assert_eq!(stores(&m, then), [[x, x]]);
        assert_eq!(stores(&m, other), [[x, x]]);
        m.write();
    }

    #[test]
    fn reuse_rejects_wrong_flips() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let fx = m.cast(b, Cast::Bitcast, x, f32t);
        let fy = m.cast(b, Cast::Bitcast, y, f32t);

        let c_ogt = m.cmp(b, pred::OGT, fx, fy);
        let c_ult = m.cmp(b, pred::ULT, fy, fx);
        let c_olt = m.cmp(b, pred::OLT, fx, fy);
        let c_iugt = m.cmp(b, pred::IUGT, x, y);
        let c_sgt = m.cmp(b, pred::SGT, x, y);
        let s1 = m.select(b, c_ogt, x, y);
        let s2 = m.select(b, c_ult, x, y);
        let s3 = m.select(b, c_olt, x, y);
        let s4 = m.select(b, c_iugt, x, y);
        let s5 = m.select(b, c_sgt, x, y);
        m.call(b, writes, vec![s1, s2]);
        m.call(b, writes, vec![s3, s4]);
        m.call(b, writes, vec![s5, x]);
        m.terminate(b, Term::Ret);

        m.optimise(REUSE | DEAD);
        let cmp_count = m.blocks[b]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Cmp(..)))
            .count();
        assert_eq!(cmp_count, 5, "distinct compare variants must not merge");
        m.write();
    }

    #[test]
    fn reuse_symmetric_const_operand_order() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let one = m.i32(1);
        let k42 = m.i32(42);
        let fk42 = m.f32(42.0f32.to_bits());
        let x = m.call(b, reads, vec![one, one]);
        let fx = m.cast(b, Cast::Bitcast, x, f32t);

        let e1 = m.cmp(b, pred::EQ, k42, x);
        let e2 = m.cmp(b, pred::EQ, x, k42);
        let fe1 = m.cmp(b, pred::OEQ, fk42, fx);
        let fe2 = m.cmp(b, pred::OEQ, fx, fk42);
        let s1 = m.select(b, e1, x, one);
        let s2 = m.select(b, e2, x, one);
        let s3 = m.select(b, fe1, x, one);
        let s4 = m.select(b, fe2, x, one);
        m.call(b, writes, vec![s1, s2]);
        m.call(b, writes, vec![s3, s4]);
        m.terminate(b, Term::Ret);

        m.optimise(REUSE | DEAD);
        let cmp_count = m.blocks[b]
            .body
            .iter()
            .filter(|&&id| matches!(m.insts[id as usize].op, Op::Cmp(..)))
            .count();
        assert_eq!(cmp_count, 2, "symmetric const/inst EQ and OEQ pairs must merge");
        m.write();
    }

    #[test]
    fn fold_float_self_cmp_untouched() {
        let Kit { mut m, b, reads, writes } = kit();
        let f32t = m.float();
        let (one, two) = (m.i32(1), m.i32(2));
        let a = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let fa = m.cast(b, Cast::Bitcast, a, f32t);

        let i_self = m.cmp(b, pred::EQ, a, a);
        let f_oeq = m.cmp(b, pred::OEQ, fa, fa);
        let f_olt = m.cmp(b, pred::OLT, fa, fa);
        let s_i = m.select(b, i_self, a, y);
        let s_oeq = m.select(b, f_oeq, a, y);
        let s_olt = m.select(b, f_olt, a, y);
        m.call(b, writes, vec![s_i, s_oeq]);
        m.call(b, writes, vec![s_olt, y]);
        m.terminate(b, Term::Ret);

        m.optimise(FOLD | DEAD);
        assert_eq!(stores(&m, b), [[a, s_oeq], [s_olt, y]]);
        m.write();
    }

    #[test]
    fn canonical_reuse_ab_reduces_live_flipped_compares_and_inst_count() {
        let build = || {
            let Kit { mut m, b, reads, writes } = kit();
            let f32t = m.float();
            let (one, two) = (m.i32(1), m.i32(2));
            let a = m.call(b, reads, vec![one, one]);
            let y = m.call(b, reads, vec![two, two]);
            let fa = m.cast(b, Cast::Bitcast, a, f32t);
            let fy = m.cast(b, Cast::Bitcast, y, f32t);

            let pairs = [
                (m.cmp(b, pred::SLT, a, y), m.cmp(b, pred::SGT, y, a)),
                (m.cmp(b, pred::IULE, a, y), m.cmp(b, pred::IUGE, y, a)),
                (m.cmp(b, pred::OLT, fa, fy), m.cmp(b, pred::OGT, fy, fa)),
                (m.cmp(b, pred::ULE, fa, fy), m.cmp(b, pred::UGE, fy, fa)),
            ];
            let mut kept = Vec::with_capacity(pairs.len());
            for (c1, c2) in pairs {
                let s1 = m.select(b, c1, a, y);
                let s2 = m.select(b, c2, y, a);
                m.call(b, writes, vec![s1, s2]);
                kept.push(c1);
            }
            m.terminate(b, Term::Ret);
            (m, b, kept)
        };

        let cmp_count = |m: &Module, b: usize| {
            m.blocks[b]
                .body
                .iter()
                .filter(|&&id| matches!(m.insts[id as usize].op, Op::Cmp(..)))
                .count()
        };

        let (mut baseline, b_base, _) = build();
        baseline.optimise(DEAD);
        let base_cmps = cmp_count(&baseline, b_base);
        let base_insts = baseline.blocks[b_base].body.len();
        let base_bytes = baseline.write().len();

        let (mut optimized, b_opt, kept) = build();
        optimized.optimise(REUSE | DEAD);
        let opt_cmps = cmp_count(&optimized, b_opt);
        let opt_insts = optimized.blocks[b_opt].body.len();
        let opt_bytes = optimized.write().len();

        assert_eq!(base_cmps, 8);
        assert_eq!(opt_cmps, 4, "all 4 reversed live compare pairs must deduplicate");
        assert_eq!(
            opt_insts,
            base_insts - 4,
            "deduplicating 4 live reversed compares must remove 4 instructions"
        );
        assert!(
            opt_bytes < base_bytes,
            "deduplicated bitcode ({opt_bytes} B) must be smaller than baseline ({base_bytes} B)"
        );

        let select_conds: Vec<V> = optimized.blocks[b_opt]
            .body
            .iter()
            .filter_map(|&id| match optimized.insts[id as usize].op {
                Op::Select(c, _, _) => Some(c),
                _ => None,
            })
            .collect();
        let expected: Vec<V> = kept.into_iter().flat_map(|c| [c, c]).collect();
        assert_eq!(select_conds, expected);
    }

    #[test]
    fn hoist_lifts_sibling_handles_to_their_dominator_and_keeps_the_rest() {
        let Diamond {
            k: Kit {
                mut m,
                b: entry,
                writes,
                ..
            },
            x,
            y,
            then,
            other,
        } = diamond();
        let h = heap_fns(&mut m);
        let (row0, row1, row2, off) = (m.i32(0), m.i32(1), m.i32(2), m.i32(4));
        let slot = m.i32(0);

        let [r1, sum1, idx1, h1, a1] = heap_handle(&mut m, &h, then, row0, writes);
        let [r2, sum2, idx2, h2, a2] = heap_handle(&mut m, &h, other, row0, writes);
        let [r_one, .., h_one, _] = heap_handle(&mut m, &h, then, row1, writes);
        let [r_two, .., h_two, _] = heap_handle(&mut m, &h, other, row2, writes);
        let h_nu = m.call(then, h.heap, vec![h.op_heap, idx1, h.no, h.yes]);
        m.call(then, writes, vec![h_nu, off]);
        let mut stays = Vec::new();
        for b in [then, other] {
            let dyn_row = m.call(b, h.cb, vec![h.op_cb, slot, x]);
            let h_dyn = m.call(b, h.heap, vec![h.op_heap, dyn_row, h.no, h.no]);
            m.call(b, writes, vec![h_dyn, off]);
            let q = m.bin(b, Bin::UDiv, x, y);
            let h_div = m.call(b, h.heap, vec![h.op_heap, q, h.no, h.no]);
            m.call(b, writes, vec![h_div, off]);
            stays.extend([(dyn_row, b), (h_dyn, b), (q, b), (h_div, b)]);
        }

        let before = written(&m);
        m.optimise(HOIST | REUSE | DEAD);
        let shared = stores(&m, then)[0][0];
        assert_eq!(shared, stores(&m, other)[0][0], "both branches store one handle");
        assert!(shared == a1 || shared == a2);
        for v in [r1, sum1, idx1, h1, a1, r2, sum2, idx2, h2, a2] {
            assert!(home(&m, v).is_none_or(|b| b == entry), "{v:?} must leave the branch");
        }
        assert_eq!(home(&m, shared), Some(entry));
        assert_eq!(home(&m, r_one), Some(entry));
        assert_eq!(home(&m, h_one), Some(then));
        assert_eq!(home(&m, r_two), Some(entry));
        assert_eq!(home(&m, h_two), Some(other));
        assert_eq!(home(&m, h_nu), Some(then));
        for (v, b) in stays {
            assert_eq!(home(&m, v), Some(b), "{v:?} must stay in its branch");
        }
        assert_eq!(written(&m), before - 5);
        m.write();
    }

    #[test]
    fn hoist_lifts_loop_invariant_handles_and_keeps_varying_ones() {
        let mut k = kit();
        let (head, count) = counted(&mut k.m, k.b);
        let h = heap_fns(&mut k.m);
        let (row, off) = (k.m.i32(4), k.m.i32(4));
        let chain = heap_handle(&mut k.m, &h, head, row, k.writes);
        let h_count = k.m.call(head, h.heap, vec![h.op_heap, count, h.no, h.no]);
        k.m.call(head, k.writes, vec![h_count, off]);
        k.m.call(head, k.writes, vec![off, off]);
        let read = k.m.call(head, k.reads, vec![off, off]);
        let h_read = k.m.call(head, h.heap, vec![h.op_heap, read, h.no, h.no]);
        k.m.call(head, k.writes, vec![h_read, off]);
        let shifted = k.m.bin(head, Bin::Shl, chain[1], count);
        let h_shift = k.m.call(head, h.heap, vec![h.op_heap, shifted, h.no, h.no]);
        k.m.call(head, k.writes, vec![h_shift, off]);

        k.m.optimise(HOIST);
        for v in chain {
            assert_eq!(home(&k.m, v), Some(k.b), "{v:?} must leave the loop");
        }
        for v in [h_count, read, h_read, shifted, h_shift] {
            assert_eq!(home(&k.m, v), Some(head), "{v:?} must stay in the loop");
        }
        k.m.write();
    }

    #[test]
    fn hoist_keeps_handles_whose_index_a_branch_makes() {
        let Diamond {
            k: Kit {
                mut m, reads, writes, ..
            },
            x,
            y,
            then,
            other,
        } = diamond();
        let h = heap_fns(&mut m);
        let (row, off) = (m.i32(3), m.i32(4));
        let single = heap_handle(&mut m, &h, then, row, writes);
        let mut stays = Vec::new();
        for b in [then, other] {
            m.call(b, writes, vec![off, off]);
            let read = m.call(b, reads, vec![off, off]);
            let h_read = m.call(b, h.heap, vec![h.op_heap, read, h.no, h.no]);
            m.call(b, writes, vec![h_read, off]);
            let c = m.cmp(b, pred::IULT, x, y);
            let sel = m.select(b, c, x, y);
            let h_sel = m.call(b, h.heap, vec![h.op_heap, sel, h.no, h.no]);
            m.call(b, writes, vec![h_sel, off]);
            stays.extend([(read, b), (h_read, b), (sel, b), (h_sel, b)]);
        }

        m.optimise(HOIST | REUSE | DEAD);
        assert_eq!(home(&m, single[0]), Some(0));
        for v in single.into_iter().skip(1) {
            assert_eq!(home(&m, v), Some(then), "{v:?} must stay in its branch");
        }
        for (v, b) in stays {
            assert_eq!(home(&m, v), Some(b), "{v:?} must stay in its branch");
        }
        m.write();
    }

    #[test]
    fn cap_heap_handle_hoist_keeps_many_handles_out_of_the_entry_block() {
        let build = |cap: bool, per_branch: u32| {
            let Diamond {
                k: Kit {
                    mut m, b: entry, writes, ..
                },
                then,
                other,
                ..
            } = diamond();
            let h = heap_fns(&mut m);
            m.cap_heap_handle_hoist = cap;
            for i in 1..=per_branch {
                let idx = m.i32(i);
                for b in [then, other] {
                    let handle = m.call(b, h.heap, vec![h.op_heap, idx, h.no, h.no]);
                    m.call(b, writes, vec![handle, idx]);
                }
            }
            m.optimise(HOIST | REUSE | DEAD);
            let count = |m: &Module, b: usize| {
                m.blocks[b]
                    .body
                    .iter()
                    .filter(|&&i| {
                        matches!(
                            &m.insts[i as usize].op,
                            Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                        )
                    })
                    .count()
            };
            (count(&m, entry), [count(&m, then), count(&m, other)])
        };
        assert_eq!(build(false, 12), (12, [0, 0]), "uncapped: one copy of each handle hoisted");
        assert_eq!(build(true, 12), (0, [12, 12]), "capped: all handles stay in their branches");
        assert_eq!(build(true, 5), (5, [0, 0]), "ten handles or fewer are not capped");
    }

    #[test]
    fn hoist_keeps_cbv_load_below_a_loop_entry_guard() {
        let Kit { mut m, b: entry, reads, writes } = kit();
        let h = heap_fns(&mut m);
        let zero = m.i32(0);
        let x = m.call(entry, reads, vec![zero, zero]);
        let cbv = m.call(entry, h.heap, vec![h.op_heap, x, h.no, h.no]);
        let (header, body, exit) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(entry, Term::Br(header));
        let condition = m.cmp(header, pred::IULT, x, zero);
        m.terminate(header, Term::CondBr(condition, body, exit));
        let row = m.call(body, h.cb, vec![h.op_cb, cbv, zero]);
        let derived = m.call(body, h.heap, vec![h.op_heap, row, h.no, h.no]);
        m.call(body, writes, vec![derived, zero]);
        m.terminate(body, Term::Br(header));
        m.terminate(exit, Term::Ret);

        m.optimise(ALL);
        assert_eq!(home(&m, row), Some(body), "CBV access must remain below its entry guard");
        assert_eq!(home(&m, derived), Some(body));
        m.write();
    }

    #[test]
    fn hoist_bounds_shared_index_signatures_across_handles() {
        let Diamond { k: Kit { mut m, .. }, x, then, .. } = diamond();
        let h = heap_fns(&mut m);
        let mut index = x;
        let mut handles = Vec::new();
        for _ in 0..48 {
            index = m.bin(then, Bin::Add, index, index);
            let V::Inst(handle) = m.call(then, h.heap, vec![h.op_heap, index, h.no, h.no]) else {
                panic!("expected a handle instruction");
            };
            handles.push(handle);
        }
        let mut memo: FxHashMap<u32, HandleSig> = FxHashMap::default();
        let mut skipped = 0;
        for handle in handles {
            if let Some(sig) = m.inst_handle_sig(handle, 16, &mut memo) {
                assert!(sig.nodes() <= 256, "shared index expanded beyond the signature budget");
            } else {
                skipped += 1;
            }
        }
        assert!(skipped > 0, "oversized index signatures must be skipped");
    }

    #[test]
    fn hoist_is_bit_128_and_127_runs_every_other_pass() {
        assert_eq!(HOIST, 128);
        assert_eq!((DEAD | FOLD | REUSE | FACTS | LOADS | FIRST | FIXED) & HOIST, 0);
        assert_eq!(MODULE & HOIST, HOIST);
        assert_eq!(DEFAULT, 127);
        assert_eq!(PAIR_RETRY, 32768);
        assert_eq!(VOP3_ACC, 65536);
        assert_eq!(PARTIAL_WAVE_TAIL, 131072);
        assert_eq!(WAVE_GATES, 262144);
        assert_eq!(DOM_LOADS, 1048576);
        assert_eq!(CBUF_ROWS, 2097152);
        assert_eq!(BARRIERS, 4194304);
        assert_eq!(SINK_INPUTS, 8388608);
        assert_eq!(LOCAL_WAVE_BODY, 524288);
        assert_eq!(MODULE, 0x6ff5_7edf);
        assert_eq!(ALL, 0xffff_feff);
        assert_eq!(
            ALL,
            32511 | PAIR_RETRY
                | LOCAL_WAVE_BODY
                | VOP3_ACC
                | PARTIAL_WAVE_TAIL
                | WAVE_GATES
                | DOM_LOADS
                | CBUF_ROWS
                | BARRIERS
                | SINK_INPUTS
                | PLACE
                | SHIFT_WIDE
                | WATERFALL
                | REGISTER_WATERFALL
                | ROW_BASE
                | TABLE_WIDE
                | REVERSE_WIDE
                | MESH_ROWS
        );
        assert_eq!(MODULE & VOP3_ACC, VOP3_ACC);
        assert_eq!(MODULE & WAVE_GATES, WAVE_GATES);
        assert_eq!(MODULE & DOM_LOADS, DOM_LOADS);
        assert_eq!(MODULE & CBUF_ROWS, CBUF_ROWS);
        assert_eq!(MODULE & BARRIERS, BARRIERS);
        assert_eq!(MODULE & SINK_INPUTS, SINK_INPUTS);
        assert_eq!(MODULE & PARTIAL_WAVE_TAIL, 0);
        assert_eq!(MODULE & PAIR_RETRY, 0);
        assert_eq!(MODULE & LOCAL_WAVE_BODY, 0);
        assert_eq!(
            DEFAULT
                & (VOP3_ACC
                    | PARTIAL_WAVE_TAIL
                    | PAIR_RETRY
                    | WAVE_GATES
                    | DOM_LOADS
                    | CBUF_ROWS
                    | BARRIERS
                    | SINK_INPUTS),
            0
        );
        assert_eq!(crate::emit::parse_shader_opt(Some("65536")), VOP3_ACC);
        assert_eq!(
            crate::emit::parse_shader_opt(Some("131072")),
            PARTIAL_WAVE_TAIL
        );
        assert_eq!(crate::emit::parse_shader_opt(Some("32768")), PAIR_RETRY);
        assert_eq!(crate::emit::parse_shader_opt(Some("262144")), WAVE_GATES);
        assert_eq!(crate::emit::parse_shader_opt(Some("1048576")), DOM_LOADS);
        assert_eq!(crate::emit::parse_shader_opt(Some("2097152")), CBUF_ROWS);
        assert_eq!(crate::emit::parse_shader_opt(Some("4194304")), BARRIERS);
        assert_eq!(crate::emit::parse_shader_opt(Some("8388608")), SINK_INPUTS);
        assert_eq!(crate::emit::parse_shader_opt(Some("524288")), LOCAL_WAVE_BODY);
        assert_eq!(crate::emit::parse_shader_opt(None), DEFAULT);
        assert_eq!(crate::emit::parse_shader_opt(Some("invalid")), DEFAULT);
        assert_eq!(crate::emit::parse_shader_opt(Some("127")), DEFAULT);
        assert_eq!(crate::emit::parse_shader_opt(Some("0x80")), HOIST);

        let build = || {
            let mut k = kit();
            let (head, _) = counted(&mut k.m, k.b);
            let h = heap_fns(&mut k.m);
            let row = k.m.i32(4);
            let chain = heap_handle(&mut k.m, &h, head, row, k.writes);
            (k, head, chain)
        };
        let (mut k, head, chain) = build();
        k.m.optimise(crate::emit::parse_shader_opt(Some("127")) & MODULE);
        assert_eq!(home(&k.m, chain[0]), Some(k.b));
        for v in chain.into_iter().skip(1) {
            assert_eq!(home(&k.m, v), Some(head), "{v:?} must stay with 127");
        }
        let without = k.m.write();

        let (mut k, _, chain) = build();
        k.m.optimise(crate::emit::parse_shader_opt(Some("255")) & MODULE);
        for v in chain {
            assert_eq!(home(&k.m, v), Some(k.b), "{v:?} must leave the loop when explicitly enabled");
        }
        assert_ne!(k.m.write(), without);
    }

    fn select_operands(m: &Module, v: V) -> Option<(V, V, V)> {
        let V::Inst(i) = v else { return None };
        match m.insts.get(i as usize)?.op {
            Op::Select(c, t, f) => Some((c, t, f)),
            _ => None,
        }
    }

    #[test]
    fn guarded_demand_unwraps_chains_conjunctions_and_bitcast_selects() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (z, k1, k2, k3, k4, k5, k6, k7) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(5),
            m.i32(6),
            m.i32(7),
        );
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let r2 = m.call(b, reads, vec![z, k3]);
        let old1 = m.call(b, reads, vec![z, k4]);
        let old2 = m.call(b, reads, vec![z, k5]);
        let x1 = m.call(b, reads, vec![z, k6]);
        let x2 = m.call(b, reads, vec![z, k7]);

        let c0 = m.cmp(b, pred::NE, r0, z);
        let c1 = m.cmp(b, pred::NE, r1, z);
        let c2 = m.cmp(b, pred::NE, r2, z);
        let vcc = m.cmp(b, pred::IUGT, x1, x2);
        let g1 = m.bin(b, Bin::And, c0, c1);
        let g2_tail = m.bin(b, Bin::And, c1, c2);
        let g2 = m.bin(b, Bin::And, c0, g2_tail);

        let f1 = m.cast(b, Cast::Bitcast, x1, f32t);
        let f2 = m.cast(b, Cast::Bitcast, x2, f32t);
        let f1_i = m.cast(b, Cast::Bitcast, f1, i32t);
        let s1 = m.select(b, g1, f1_i, old1);

        let s1_f = m.cast(b, Cast::Bitcast, s1, f32t);
        let sum = m.bin(b, Bin::Add, s1_f, f2);
        let sum_i = m.cast(b, Cast::Bitcast, sum, i32t);
        let prod = m.bin(b, Bin::Mul, sum, f2);
        let prod_i = m.cast(b, Cast::Bitcast, prod, i32t);
        let out_branch = m.select(b, vcc, prod_i, sum_i);
        let out = m.select(b, g2, out_branch, old2);

        m.call(b, writes, vec![out, z]);
        m.terminate(b, Term::Ret);

        m.optimise(GUARDED | FOLD | REUSE | DEAD);
        let selects: Vec<_> = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .copied()
            .collect();
        assert_eq!(selects.len(), 2, "expected 2 selects, got {}", selects.len());
        m.write();
    }

    #[test]
    fn guard_facts_keep_true_arm_guard_after_false_arm_use() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (z, k1, k2, k3, k4, k5, k6, k7) = (
            m.i32(0),
            m.i32(1),
            m.i32(2),
            m.i32(3),
            m.i32(4),
            m.i32(5),
            m.i32(6),
            m.i32(7),
        );
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let a = m.call(b, reads, vec![z, k3]);
        let oa = m.call(b, reads, vec![z, k4]);
        let old = m.call(b, reads, vec![z, k5]);
        let y = m.call(b, reads, vec![z, k6]);
        let g0 = m.cmp(b, pred::NE, r0, z);
        let g1 = m.cmp(b, pred::NE, r1, z);
        let inner = m.select(b, g0, a, oa);
        let x = m.bin(b, Bin::Add, inner, k7);
        let s0 = m.select(b, g0, x, old);
        let s1 = m.select(b, g1, y, s0);
        m.call(b, writes, vec![s0, z]);
        m.call(b, writes, vec![s1, k1]);
        m.terminate(b, Term::Ret);
        m.optimise(GUARDED | FOLD | REUSE | DEAD);
        m.write();
        let selects = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(selects, 2, "monotone demand must unwrap inner select, leaving 2");
        assert!(select_operands(&m, inner).is_some());
    }

    #[test]
    fn guarded_demand_negative_controls_preserve_traps_lanes_reads_derivatives_and_narrowed_false_arm() {
        let Kit {
            mut m,
            b,
            reads,
            writes,
        } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let wave_sum = m.function("dx.op.waveActiveAllOp.i32", fty, Some(Attr::NoUnwind), false);
        let unary_fty = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(unary_fty);
        let unary_f32 = m.function("dx.op.unary.f32", unary_fty, Some(Attr::ReadNone), false);

        let (z, k1, k2, k3, k4) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3), m.i32(4));
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let d = m.call(b, reads, vec![z, k3]);
        let old = m.call(b, reads, vec![z, k4]);
        let g1 = m.cmp(b, pred::NE, r0, z);
        let c2 = m.cmp(b, pred::NE, r1, z);
        let g2 = m.bin(b, Bin::And, g1, c2);

        let safe_div = m.select(b, g1, d, k1);
        let q = m.bin(b, Bin::UDiv, r1, safe_div);
        let out_div = m.select(b, g1, q, old);

        let lane_in = m.select(b, g1, d, z);
        let wsum = m.call(b, wave_sum, vec![k1, lane_in]);
        let out_wave = m.select(b, g1, wsum, old);

        let safe_idx = m.select(b, g1, d, k2);
        let loaded = m.call(b, reads, vec![safe_idx, k1]);
        let out_load = m.select(b, g1, loaded, old);

        let outer_g1 = m.select(b, g1, d, old);
        let out_narrow_f = m.select(b, g2, r1, outer_g1);

        let zero_f = m.f32(0.0f32.to_bits());
        let d_f = m.cast(b, Cast::Bitcast, d, f32t);
        let mut deriv_sum = zero_f;
        let mut deriv_calls = Vec::new();
        for (idx, op_deriv) in [83u32, 84, 85, 86].into_iter().enumerate() {
            let op_k = m.i32(op_deriv);
            let old_slot = m.i32(10 + idx as u32);
            let old_read = m.call(b, reads, vec![z, old_slot]);
            let old_f = m.cast(b, Cast::Bitcast, old_read, f32t);
            let guarded_f = m.select(b, g1, d_f, old_f);
            let dv = m.call(b, unary_f32, vec![op_k, guarded_f]);
            deriv_calls.push(dv);
            deriv_sum = m.bin(b, Bin::Add, deriv_sum, dv);
        }
        let deriv_i = m.cast(b, Cast::Bitcast, deriv_sum, i32t);
        let out_deriv = m.select(b, g1, deriv_i, old);

        let fabs_k = m.i32(6);
        let k14 = m.i32(14);
        let fabs_old_i = m.call(b, reads, vec![z, k14]);
        let fabs_old = m.cast(b, Cast::Bitcast, fabs_old_i, f32t);
        let fabs_in = m.select(b, g1, d_f, fabs_old);
        let fabs_v = m.call(b, unary_f32, vec![fabs_k, fabs_in]);
        let fabs_i = m.cast(b, Cast::Bitcast, fabs_v, i32t);
        let out_fabs = m.select(b, g1, fabs_i, old);

        let s1 = m.bin(b, Bin::Add, out_div, out_wave);
        let s2 = m.bin(b, Bin::Add, out_load, out_narrow_f);
        let s3 = m.bin(b, Bin::Add, out_deriv, out_fabs);
        let s12 = m.bin(b, Bin::Add, s1, s2);
        let total = m.bin(b, Bin::Add, s12, s3);
        m.call(b, writes, vec![total, z]);
        m.terminate(b, Term::Ret);

        m.optimise(GUARDED | FOLD | REUSE | DEAD);
        let selects = m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count();
        assert_eq!(
            selects, 14,
            "8 baseline + 4 derivative-guarded selects + out_deriv + out_fabs (14) must remain while fabs_in unwraps"
        );
        for dv in deriv_calls {
            let V::Inst(call_id) = dv else { unreachable!() };
            let Op::Call(_, args) = &m.insts[call_id as usize].op else {
                panic!()
            };
            assert!(
                select_operands(&m, args[1]).is_some(),
                "derivative call {dv:?} must keep its guarded Select operand"
            );
        }
        let V::Inst(fabs_call_id) = fabs_v else { unreachable!() };
        let Op::Call(_, fabs_args) = &m.insts[fabs_call_id as usize].op else {
            panic!()
        };
        assert_eq!(fabs_args[1], d_f, "pure per-lane unary opcode 6 (FAbs) must unwrap to d_f");
        m.write();
    }

    #[test]
    fn guarded_demand_crossing_max_set_stays_sound_and_conservative() {
        for true_arm in [true, false] {
            let Kit {
                mut m,
                b,
                reads,
                writes,
            } = kit();
            let z = m.i32(0);
            let preds: Vec<V> = (1..=10)
                .map(|k| {
                    let kk = m.i32(k);
                    let r = m.call(b, reads, vec![z, kk]);
                    m.cmp(b, pred::NE, r, z)
                })
                .collect();
            let (k20, k21, k22, k23) = (m.i32(20), m.i32(21), m.i32(22), m.i32(23));
            let a_hi = m.call(b, reads, vec![z, k20]);
            let b_hi = m.call(b, reads, vec![z, k21]);
            let c_hi = m.call(b, reads, vec![z, k22]);
            let d_hi = m.call(b, reads, vec![z, k23]);
            let olds: Vec<V> = (30..40)
                .map(|k| {
                    let kk = m.i32(k);
                    m.call(b, reads, vec![z, kk])
                })
                .collect();

            let inner_kept = if true_arm {
                m.select(b, preds[0], a_hi, b_hi)
            } else {
                m.select(b, preds[0], b_hi, a_hi)
            };
            let inner_overflow = if true_arm {
                m.select(b, preds[9], c_hi, d_hi)
            } else {
                m.select(b, preds[9], d_hi, c_hi)
            };
            let leaf = m.bin(b, Bin::Add, inner_kept, inner_overflow);

            let mut cur = leaf;
            for i in (0..10).rev() {
                cur = if true_arm {
                    m.select(b, preds[i], cur, olds[i])
                } else {
                    m.select(b, preds[i], olds[i], cur)
                };
            }
            m.call(b, writes, vec![cur, z]);
            m.terminate(b, Term::Ret);

            m.optimise(GUARDED | FOLD | REUSE | DEAD);
            let selects: Vec<V> = m.blocks[b]
                .body
                .iter()
                .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
                .map(|&i| V::Inst(i))
                .collect();
            assert_eq!(
                selects.len(),
                11,
                "true_arm={true_arm}: 10 outer selects + saturated inner_overflow must remain"
            );
            assert!(
                !selects.contains(&inner_kept),
                "true_arm={true_arm}: predicate within MAX_SET=8 must still unwrap"
            );
            assert!(
                selects.contains(&inner_overflow),
                "true_arm={true_arm}: predicate past MAX_SET=8 must stay conservatively guarded"
            );
            let V::Inst(leaf_id) = leaf else { panic!("leaf must be inst") };
            assert!(
                matches!(
                    m.insts[leaf_id as usize].op,
                    Op::Bin(Bin::Add, x, y) if x == a_hi && y == inner_overflow
                ),
                "true_arm={true_arm}: unwrapped arm must keep a_hi and preserve inner_overflow"
            );
            m.write();
        }
    }

    #[test]
    fn guarded_demand_multiblock_phi_overflow_stays_sound() {
        struct Probes {
            phi1: V,
            unwrapped: [V; 8],
            overflow_kept: [V; 8],
            required_kept: [V; 6],
            over_t8_else: V,
        }

        fn eval_module(m: &Module, slots: &FxHashMap<u32, u32>) -> Vec<(u32, u32)> {
            let mut vals = vec![0u32; m.insts.len()];
            let mut outputs = Vec::new();
            let val_of = |vals: &[u32], v: V| -> u32 {
                match v {
                    V::Const(c) => match m.consts[c as usize].1 {
                        Const::Int(k) => k as u32,
                        _ => panic!("unexpected non-int constant"),
                    },
                    V::Inst(i) => vals[i as usize],
                    _ => panic!("unexpected value kind"),
                }
            };
            let (mut prev, mut cur) = (usize::MAX, 0usize);
            for _ in 0..64 {
                let mut phi_updates = Vec::with_capacity(m.blocks[cur].phis.len());
                for &p in &m.blocks[cur].phis {
                    let Op::Phi(ref inc) = m.insts[p as usize].op else {
                        panic!("expected phi");
                    };
                    let &(v, _) = inc
                        .iter()
                        .find(|&&(_, from)| from == prev)
                        .expect("missing incoming phi edge");
                    phi_updates.push((p, val_of(&vals, v)));
                }
                for (p, v) in phi_updates {
                    vals[p as usize] = v;
                }
                for &i in &m.blocks[cur].body {
                    vals[i as usize] = match &m.insts[i as usize].op {
                        Op::Call(f, args) => match m.funcs[*f as usize].name.as_str() {
                            "dx.op.bufferLoad.i32" => {
                                let slot = val_of(&vals, args[1]);
                                slots.get(&slot).copied().unwrap_or(0)
                            }
                            "dx.op.bufferStore.i32" => {
                                outputs.push((val_of(&vals, args[0]), val_of(&vals, args[1])));
                                0
                            }
                            other => panic!("unexpected call {other}"),
                        },
                        Op::Cmp(p, a, b) => {
                            let (va, vb) = (val_of(&vals, *a), val_of(&vals, *b));
                            match *p {
                                pred::EQ => u32::from(va == vb),
                                pred::NE => u32::from(va != vb),
                                _ => panic!("unexpected cmp {p}"),
                            }
                        }
                        Op::Bin(op, a, b) => {
                            let (va, vb) = (val_of(&vals, *a), val_of(&vals, *b));
                            let raw = match op {
                                Bin::Add => va.wrapping_add(vb),
                                Bin::Xor => va ^ vb,
                                Bin::And => va & vb,
                                Bin::Or => va | vb,
                                _ => panic!("unexpected bin {op:?}"),
                            };
                            if matches!(m.types[m.insts[i as usize].ty.0 as usize], TypeDef::Int(1))
                            {
                                raw & 1
                            } else {
                                raw
                            }
                        }
                        Op::Select(c, t, f) => {
                            if (val_of(&vals, *c) & 1) != 0 {
                                val_of(&vals, *t)
                            } else {
                                val_of(&vals, *f)
                            }
                        }
                        other => panic!("unexpected op {other:?}"),
                    };
                }
                match m.blocks[cur].term.expect("missing block terminator") {
                    Term::Ret => return outputs,
                    Term::Br(dst) => {
                        prev = cur;
                        cur = dst;
                    }
                    Term::CondBr(c, t, f) => {
                        let dst = if (val_of(&vals, c) & 1) != 0 { t } else { f };
                        prev = cur;
                        cur = dst;
                    }
                }
            }
            panic!("evaluation exceeded step bound");
        }

        let build = || -> (Module, Probes) {
            let Kit {
                mut m,
                b: entry,
                reads,
                writes,
            } = kit();
            let i32t = m.int(32);
            let z = m.i32(0);
            let k1 = m.i32(1);

            let load_slot = |m: &mut Module, blk: usize, slot: u32| -> V {
                let s = m.i32(slot);
                m.call(blk, reads, vec![z, s])
            };
            let load_pred = |m: &mut Module, blk: usize, slot: u32| -> V {
                let v = load_slot(m, blk, slot);
                m.cmp(blk, pred::NE, v, z)
            };

            let br0 = load_pred(&mut m, entry, 1);
            let br1 = load_pred(&mut m, entry, 2);
            let br2 = load_pred(&mut m, entry, 3);
            let t: Vec<V> = (0..11).map(|i| load_pred(&mut m, entry, 10 + i)).collect();
            let f: Vec<V> = (0..11).map(|i| load_pred(&mut m, entry, 30 + i)).collect();
            let t_only_then = load_pred(&mut m, entry, 50);
            let t_only_else = load_pred(&mut m, entry, 51);
            let f_only_then = load_pred(&mut m, entry, 52);
            let f_only_else = load_pred(&mut m, entry, 53);
            let t_req = load_pred(&mut m, entry, 54);
            let f_req = load_pred(&mut m, entry, 55);

            let arms: Vec<(V, V)> = (0..22)
                .map(|i| {
                    let a = load_slot(&mut m, entry, 60 + 2 * i);
                    let b = load_slot(&mut m, entry, 61 + 2 * i);
                    (a, b)
                })
                .collect();
            let tag_b2_then = load_slot(&mut m, entry, 110);
            let tag_b2_else = load_slot(&mut m, entry, 111);
            let tag_b3_then = load_slot(&mut m, entry, 112);
            let tag_b3_else = load_slot(&mut m, entry, 113);
            let base_fb = load_slot(&mut m, entry, 114);
            let mut fb_seq = 0u32;
            let mut next_fb = |m: &mut Module| -> V {
                fb_seq += 1;
                let c = m.i32(fb_seq);
                m.bin(entry, Bin::Add, base_fb, c)
            };

            let b1_then = m.new_block();
            let b1_else = m.new_block();
            let join1 = m.new_block();
            let b2_then = m.new_block();
            let b2_else = m.new_block();
            let join2 = m.new_block();
            let b3_then = m.new_block();
            let b3_else = m.new_block();
            let exit = m.new_block();
            m.terminate(entry, Term::CondBr(br0, b1_then, b1_else));

            let kept_t0_then = m.select(b1_then, t[0], arms[0].0, arms[0].1);
            let kept_t4_then = m.select(b1_then, t[4], arms[20].0, arms[20].1);
            let kept_f0_then = m.select(b1_then, f[0], arms[2].1, arms[2].0);
            let kept_f4_then = m.select(b1_then, f[4], arms[21].1, arms[21].0);
            let over_t7_then = m.select(b1_then, t[7], arms[4].0, arms[4].1);
            let over_t9_then = m.select(b1_then, t[9], arms[1].0, arms[1].1);
            let over_t10_then = m.select(b1_then, t[10], arms[5].0, arms[5].1);
            let over_f7_then = m.select(b1_then, f[7], arms[6].1, arms[6].0);
            let over_f9_then = m.select(b1_then, f[9], arms[3].1, arms[3].0);
            let over_f10_then = m.select(b1_then, f[10], arms[7].1, arms[7].0);
            let req_path_t = m.select(b1_then, t_only_then, arms[8].0, arms[8].1);
            let req_path_f = m.select(b1_then, f_only_then, arms[9].1, arms[9].0);
            let v1_then = [
                kept_t0_then,
                kept_t4_then,
                kept_f0_then,
                kept_f4_then,
                over_t7_then,
                over_t9_then,
                over_t10_then,
                over_f7_then,
                over_f9_then,
                over_f10_then,
                req_path_t,
                req_path_f,
            ]
            .into_iter()
            .reduce(|acc, x| m.bin(b1_then, Bin::Add, acc, x))
            .unwrap();

            let sh_kept_t0 = m.select(b1_then, t[0], arms[16].0, arms[16].1);
            let sh_kept_f0 = m.select(b1_then, f[0], arms[17].1, arms[17].0);
            let sh_req_t5 = m.select(b1_then, t[5], arms[18].0, arms[18].1);
            let sh_req_f5 = m.select(b1_then, f[5], arms[19].1, arms[19].0);
            let sh_then = [sh_kept_t0, sh_kept_f0, sh_req_t5, sh_req_f5]
                .into_iter()
                .reduce(|acc, x| m.bin(b1_then, Bin::Add, acc, x))
                .unwrap();
            m.terminate(b1_then, Term::Br(join1));

            let req_unheld_t = m.select(b1_else, t_req, arms[10].0, arms[10].1);
            let req_unheld_f = m.select(b1_else, f_req, arms[11].1, arms[11].0);
            let core_else = m.bin(b1_else, Bin::Add, req_unheld_t, req_unheld_f);
            let over_f8_else = m.select(b1_else, f[8], arms[12].1, core_else);
            let over_t8_else = m.select(b1_else, t[8], over_f8_else, arms[13].1);
            let kept_f6_else = m.select(b1_else, f[6], arms[14].1, over_t8_else);
            let kept_t6_else = m.select(b1_else, t[6], kept_f6_else, arms[15].1);
            let sh_else = m.bin(b1_else, Bin::Xor, arms[0].0, arms[19].0);
            m.terminate(b1_else, Term::Br(join1));

            let phi1 = m.phi(join1, i32t);
            m.set_phi(phi1, vec![(v1_then, b1_then), (kept_t6_else, b1_else)]);
            let phi_shared = m.phi(join1, i32t);
            m.set_phi(phi_shared, vec![(sh_then, b1_then), (sh_else, b1_else)]);
            m.terminate(join1, Term::CondBr(br1, b2_then, b2_else));

            let mut wrap_guards =
                |m: &mut Module, blk: usize, inner: V, t_gs: &[V], f_gs: &[V]| -> V {
                    let mut cur = inner;
                    for &fg in f_gs.iter().rev() {
                        let fb = next_fb(m);
                        cur = m.select(blk, fg, fb, cur);
                    }
                    for &tg in t_gs.iter().rev() {
                        let fb = next_fb(m);
                        cur = m.select(blk, tg, cur, fb);
                    }
                    cur
                };

            let s2_then_in = m.bin(b2_then, Bin::Add, phi1, tag_b2_then);
            let s2_then = wrap_guards(&mut m, b2_then, s2_then_in, &[t[9], t[10]], &[f[9], f[10]]);
            m.terminate(b2_then, Term::Br(join2));

            let s2_else_in = m.bin(b2_else, Bin::Xor, phi1, tag_b2_else);
            let s2_else = wrap_guards(&mut m, b2_else, s2_else_in, &[t[9], t[10]], &[f[9], f[10]]);
            m.terminate(b2_else, Term::Br(join2));

            let phi2 = m.phi(join2, i32t);
            m.set_phi(phi2, vec![(s2_then, b2_then), (s2_else, b2_else)]);
            m.terminate(join2, Term::CondBr(br2, b3_then, b3_else));

            let b3_then_sum = m.bin(b3_then, Bin::Add, phi2, phi_shared);
            let b3_then_in = m.bin(b3_then, Bin::Add, b3_then_sum, tag_b3_then);
            let s3_then = wrap_guards(
                &mut m,
                b3_then,
                b3_then_in,
                &[t[4], t[5], t[6], t_only_then, t[7], t[8]],
                &[f[4], f[5], f[6], f_only_then, f[7], f[8]],
            );
            m.terminate(b3_then, Term::Br(exit));

            let b3_else_in = m.bin(b3_else, Bin::Xor, phi2, tag_b3_else);
            let s3_else = wrap_guards(
                &mut m,
                b3_else,
                b3_else_in,
                &[t[4], t[5], t[6], t_only_else, t[7], t[8]],
                &[f[4], f[5], f[6], f_only_else, f[7], f[8]],
            );
            m.terminate(b3_else, Term::Br(exit));

            let phi3 = m.phi(exit, i32t);
            m.set_phi(phi3, vec![(s3_then, b3_then), (s3_else, b3_else)]);
            let out_main = wrap_guards(&mut m, exit, phi3, &t[0..4], &f[0..4]);
            m.call(exit, writes, vec![out_main, z]);

            let narrow_hop = m.bin(exit, Bin::Add, phi_shared, tag_b2_then);
            let out_narrow = wrap_guards(&mut m, exit, narrow_hop, &t[0..3], &f[0..3]);
            m.call(exit, writes, vec![out_narrow, k1]);
            m.terminate(exit, Term::Ret);

            let probes = Probes {
                phi1,
                unwrapped: [
                    kept_t0_then,
                    kept_t4_then,
                    kept_f0_then,
                    kept_f4_then,
                    kept_t6_else,
                    kept_f6_else,
                    sh_kept_t0,
                    sh_kept_f0,
                ],
                overflow_kept: [
                    over_t7_then,
                    over_t9_then,
                    over_t10_then,
                    over_f7_then,
                    over_f9_then,
                    over_f10_then,
                    over_t8_else,
                    over_f8_else,
                ],
                required_kept: [
                    req_path_t,
                    req_path_f,
                    req_unheld_t,
                    req_unheld_f,
                    sh_req_t5,
                    sh_req_f5,
                ],
                over_t8_else,
            };
            (m, probes)
        };

        let (m_ref, _) = build();
        m_ref.write();

        for passes in [GUARDED | FOLD | REUSE | DEAD, ALL] {
            let (mut m_opt, probes) = build();
            m_opt.optimise(passes);
            m_opt.write();

            assert_eq!(
                m_opt.reached().iter().filter(|&&r| r).count(),
                10,
                "passes={passes}: all 10 multi-diamond blocks must remain reachable"
            );
            let live_selects: Vec<V> = m_opt
                .blocks
                .iter()
                .flat_map(|blk| &blk.body)
                .filter(|&&i| matches!(m_opt.insts[i as usize].op, Op::Select(..)))
                .map(|&i| V::Inst(i))
                .collect();

            for v in probes.unwrapped {
                assert!(
                    !live_selects.contains(&v),
                    "passes={passes}: within-cap select {v:?} must unwrap across PHIs"
                );
            }
            for v in probes.overflow_kept {
                assert!(
                    live_selects.contains(&v),
                    "passes={passes}: overflow select {v:?} past MAX_SET=8 must stay guarded"
                );
            }
            for v in probes.required_kept {
                assert!(
                    live_selects.contains(&v),
                    "passes={passes}: semantically required select {v:?} must never be removed"
                );
            }
            let V::Inst(phi1_id) = probes.phi1 else {
                panic!("phi1 must be inst");
            };
            let Op::Phi(ref phi1_inc) = m_opt.insts[phi1_id as usize].op else {
                panic!("phi1 must remain a phi");
            };
            assert!(
                phi1_inc.iter().any(|&(v, _)| v == probes.over_t8_else),
                "passes={passes}: phi1 else-edge must unwrap within-cap guards and stop at overflow select"
            );

            let base_env = |br_mask: u32| -> FxHashMap<u32, u32> {
                let mut env = FxHashMap::default();
                for bit in 0..3u32 {
                    env.insert(1 + bit, (br_mask >> bit) & 1);
                }
                for i in 0..11u32 {
                    env.insert(10 + i, 1);
                    env.insert(30 + i, 0);
                }
                env.insert(50, 1);
                env.insert(51, 1);
                env.insert(52, 0);
                env.insert(53, 0);
                env.insert(54, 1);
                env.insert(55, 0);
                for slot in 60..=114u32 {
                    env.insert(slot, slot.wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A);
                }
                env
            };

            for (br_mask, slot, flipped, out_idx) in [
                (0b011u32, 50u32, 0u32, 0usize),
                (0b011, 52, 1, 0),
                (0b010, 54, 0, 0),
                (0b010, 55, 1, 0),
                (0b111, 15, 0, 1),
                (0b111, 35, 1, 1),
            ] {
                let env_base = base_env(br_mask);
                let mut env_flip = env_base.clone();
                env_flip.insert(slot, flipped);
                let ref_base = eval_module(&m_ref, &env_base);
                let ref_flip = eval_module(&m_ref, &env_flip);
                assert_ne!(
                    ref_base[out_idx], ref_flip[out_idx],
                    "slot {slot} must be semantically observable in output {out_idx}"
                );
                assert_eq!(eval_module(&m_opt, &env_base), ref_base);
                assert_eq!(eval_module(&m_opt, &env_flip), ref_flip);
            }

            let all_pred_slots: Vec<u32> = (10..21).chain(30..41).chain(50..=55).collect();
            for br_mask in 0..8u32 {
                let env = base_env(br_mask);
                assert_eq!(eval_module(&m_opt, &env), eval_module(&m_ref, &env));
                for &slot in &all_pred_slots {
                    let mut tweaked = env.clone();
                    tweaked.insert(slot, tweaked[&slot] ^ 1);
                    assert_eq!(
                        eval_module(&m_opt, &tweaked),
                        eval_module(&m_ref, &tweaked),
                        "passes={passes}, br_mask={br_mask:#b}, flipped slot={slot}"
                    );
                }
            }

            let mut rng = 0xD1B5_4A32_D192_ED03u64;
            for seed in 0..256u32 {
                let mut env = FxHashMap::default();
                for slot in (1..=3).chain(10..21).chain(30..41).chain(50..=55) {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    env.insert(slot, (rng & 1) as u32);
                }
                for slot in 60..=114u32 {
                    rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                    env.insert(slot, (rng >> 32) as u32 ^ seed);
                }
                assert_eq!(
                    eval_module(&m_opt, &env),
                    eval_module(&m_ref, &env),
                    "passes={passes}: mismatch on random assignment {seed}"
                );
            }
        }
    }

    #[test]
    fn guarded_demand_same_block_header_cond_not_used_on_backedge() {
        for use_header_phi in [false, true] {
            let Kit { mut m, b, reads, writes } = kit();
            let i32t = m.int(32);
            let i1t = m.int(1);
            let (z, k1, k2, k3) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
            let init_v = m.call(b, reads, vec![z, k1]);
            let a = m.call(b, reads, vec![z, k2]);
            let b_val = m.call(b, reads, vec![z, k3]);
            let init_c = m.cmp(b, pred::NE, init_v, z);

            let head = m.new_block();
            let latch = m.new_block();
            let exit = m.new_block();
            m.terminate(b, Term::Br(head));

            let p = m.phi(head, i32t);
            let step = m.call(head, reads, vec![k1, z]);
            let cmp_c = m.cmp(head, pred::NE, step, z);
            let (c, c_phi) = if use_header_phi {
                let cp = m.phi(head, i1t);
                (cp, Some(cp))
            } else {
                (cmp_c, None)
            };
            m.terminate(head, Term::CondBr(c, latch, exit));

            let v = m.select(latch, c, a, b_val);
            let next_c = m.cmp(latch, pred::NE, a, z);
            m.terminate(latch, Term::Br(head));
            m.set_phi(p, vec![(init_v, b), (v, latch)]);
            if let Some(cp) = c_phi {
                m.set_phi(cp, vec![(init_c, b), (next_c, latch)]);
            }

            let out = m.select(exit, c, p, k3);
            m.call(exit, writes, vec![out, z]);
            m.terminate(exit, Term::Ret);

            m.optimise(GUARDED | FOLD | DEAD);
            let Op::Phi(inc) = &m.insts[match p {
                V::Inst(id) => id as usize,
                _ => unreachable!(),
            }]
            .op
            else {
                panic!()
            };
            assert!(
                inc.iter().any(|&(val, from)| from == latch && val == v),
                "use_header_phi={use_header_phi}: same-block header condition must not unwrap back-edge select v"
            );
            assert!(select_operands(&m, v).is_some());
            m.write();
        }
    }

    #[test]
    fn guarded_demand_and_does_not_unwrap_into_poison_cone() {
        for use_shift in [false, true] {
            let Kit { mut m, b, reads, writes } = kit();
            let (i32t, f32t) = (m.int(32), m.float());
            let (z, k1, k2) = (m.i32(0), m.i32(1), m.i32(2));
            let r0 = m.call(b, reads, vec![z, k1]);
            let r1 = m.call(b, reads, vec![z, k2]);
            let g = m.cmp(b, pred::NE, r0, z);

            let rhs = if use_shift {
                let inner = m.select(b, g, r1, z);
                let shifted = m.bin(b, Bin::Shl, k1, inner);
                m.cmp(b, pred::NE, shifted, z)
            } else {
                let xf = m.cast(b, Cast::Bitcast, r1, f32t);
                let zf = m.f32(0.0f32.to_bits());
                let inner = m.select(b, g, xf, zf);
                let conv = m.cast(b, Cast::FpToSi, inner, i32t);
                m.cmp(b, pred::NE, conv, z)
            };
            let cond = m.bin(b, Bin::And, g, rhs);
            let (t_blk, f_blk) = (m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
            m.call(t_blk, writes, vec![k1, z]);
            m.terminate(t_blk, Term::Ret);
            m.call(f_blk, writes, vec![z, z]);
            m.terminate(f_blk, Term::Ret);

            m.optimise(GUARDED | FOLD | DEAD);
            let has_select = m.blocks[b]
                .body
                .iter()
                .any(|&i| matches!(m.insts[i as usize].op, Op::Select(..)));
            assert!(
                has_select,
                "use_shift={use_shift}: and(g, rhs) must keep inner select guarding poison-capable op"
            );
            m.write();
        }

        let Kit { mut m, b, reads, writes } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (z, k1, k2, k3) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let r2 = m.call(b, reads, vec![z, k3]);
        let g = m.cmp(b, pred::NE, r0, z);
        let xf = m.cast(b, Cast::Bitcast, r1, f32t);
        let conv = m.cast(b, Cast::FpToSi, xf, i32t);
        let cmp = m.cmp(b, pred::NE, conv, z);
        let fallback = m.cmp(b, pred::NE, r2, z);
        let inner = m.select(b, g, cmp, fallback);
        let cond = m.bin(b, Bin::And, g, inner);
        let (t_blk, f_blk) = (m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
        m.call(t_blk, writes, vec![k1, z]);
        m.terminate(t_blk, Term::Ret);
        m.call(f_blk, writes, vec![z, z]);
        m.terminate(f_blk, Term::Ret);

        m.optimise(GUARDED | FOLD | DEAD);
        assert!(
            m.blocks[b].body.iter().any(|&i| matches!(m.insts[i as usize].op, Op::Select(..))),
            "direct and(g, select(g, icmp(fptosi(x), 0), fallback)) must keep select"
        );
        m.write();
    }

    #[test]
    fn guarded_demand_xor_true_and_or_false_arms() {
        let Kit { mut m, b, reads, writes } = kit();
        let z = m.i32(0);
        let (k1, k2, k3, k4, k5) = (m.i32(1), m.i32(2), m.i32(3), m.i32(4), m.i32(5));
        let ra = m.call(b, reads, vec![z, k1]);
        let rb = m.call(b, reads, vec![z, k2]);
        let va = m.call(b, reads, vec![z, k3]);
        let vb = m.call(b, reads, vec![z, k4]);
        let old = m.call(b, reads, vec![z, k5]);
        let g = m.cmp(b, pred::NE, ra, z);
        let h = m.cmp(b, pred::NE, rb, z);

        let bt = m.bool(true);
        let neg_g = m.bin(b, Bin::Xor, g, bt);
        let inner1 = m.select(b, neg_g, va, vb);
        let s1 = m.select(b, g, inner1, old);

        let or_gh = m.bin(b, Bin::Or, g, h);
        let inner2 = m.select(b, g, va, vb);
        let s2 = m.select(b, or_gh, old, inner2);

        let sum = m.bin(b, Bin::Add, s1, s2);
        m.call(b, writes, vec![sum, z]);
        m.terminate(b, Term::Ret);

        m.optimise(GUARDED | FOLD | DEAD);
        assert_eq!(select_operands(&m, s1), Some((g, vb, old)));
        assert_eq!(select_operands(&m, s2), Some((or_gh, old, vb)));
        m.write();
    }

    #[test]
    fn speculatable_name_table() {
        let mut m = Module::default();
        let x = m.i32(42);
        for (name, opcode, want) in [
            ("unary.f32", Some(6u32), true),
            ("unary.f32", Some(29), true),
            ("unary.f32", Some(5), false),
            ("unary.f32", Some(31), false),
            ("unary.f32", Some(83), false),
            ("unary.f32", Some(84), false),
            ("unary.f32", Some(85), false),
            ("unary.f32", Some(86), false),
            ("binary.f32", Some(35), true),
            ("binary.f32", Some(36), true),
            ("binary.i32", Some(37), true),
            ("binary.i32", Some(38), true),
            ("binary.i32", Some(39), true),
            ("binary.i32", Some(40), true),
            ("binary.i32", Some(34), false),
            ("binary.i32", Some(41), false),
            ("binary.i32", Some(0), false),
            ("unaryBits.i32", Some(0), true),
            ("tertiary.i32", Some(0), true),
            ("dot4.f32", None, true),
            ("binaryWithTwoOuts.i32", None, false),
            ("createHandle", None, false),
            ("loadInput.f32", None, false),
            ("cbufferLoadLegacy.i32", None, false),
        ] {
            let args = match opcode {
                Some(op) => vec![m.i32(op), x],
                None => vec![x],
            };
            assert_eq!(
                m.is_speculatable_pure_call(name, &args),
                want,
                "{name} opcode={opcode:?}"
            );
        }
        let b = m.new_block();
        let one = m.i32(1);
        let dyn_op = m.bin(b, Bin::Add, x, one);
        assert!(!m.is_speculatable_pure_call("unary.f32", &[dyn_op, x]));
        assert!(!m.is_speculatable_pure_call("unary.f32", &[]));
        assert!(!m.is_speculatable_pure_call("binary.i32", &[dyn_op, x, x]));
        assert!(!m.is_speculatable_pure_call("binary.i32", &[]));
    }

    #[test]
    fn guarded_demand_binary_opcode_whitelist_and_zero_divisor() {
        for dynamic_opcode in [false, true] {
            let Kit { mut m, b, reads, writes } = kit();
            let i32t = m.int(32);
            let bin_fty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            m.ptr(bin_fty);
            let bin_i32 = m.function("dx.op.binary.i32", bin_fty, Some(Attr::ReadNone), false);
            let (z, k1, k2, k3) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
            let r0 = m.call(b, reads, vec![z, k1]);
            let r1 = m.call(b, reads, vec![z, k2]);
            let r2 = m.call(b, reads, vec![z, k3]);
            let g = m.cmp(b, pred::NE, r0, z);
            let inner = m.select(b, g, r1, k1);
            let op_arg = if dynamic_opcode { r2 } else { m.i32(41) };
            let res = m.call(b, bin_i32, vec![op_arg, r2, inner]);
            let rhs = m.cmp(b, pred::NE, res, z);
            let cond = m.bin(b, Bin::And, g, rhs);
            let (t_blk, f_blk) = (m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
            m.call(t_blk, writes, vec![k1, z]);
            m.terminate(t_blk, Term::Ret);
            m.call(f_blk, writes, vec![z, z]);
            m.terminate(f_blk, Term::Ret);

            m.optimise(GUARDED | FOLD | DEAD);
            assert!(
                m.blocks[b]
                    .body
                    .iter()
                    .any(|&i| matches!(m.insts[i as usize].op, Op::Select(..))),
                "dynamic_opcode={dynamic_opcode}: non-whitelisted dx.op.binary must keep guarded select"
            );
            m.write();
        }

        {
            let Kit { mut m, b, reads, writes } = kit();
            let i32t = m.int(32);
            let bin_fty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
            m.ptr(bin_fty);
            let bin_i32 = m.function("dx.op.binary.i32", bin_fty, Some(Attr::ReadNone), false);
            let (z, k1, k2, k3) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
            let r0 = m.call(b, reads, vec![z, k1]);
            let r1 = m.call(b, reads, vec![z, k2]);
            let r2 = m.call(b, reads, vec![z, k3]);
            let g = m.cmp(b, pred::NE, r0, z);
            let inner = m.select(b, g, r1, k1);
            let imin = m.i32(38);
            let res = m.call(b, bin_i32, vec![imin, r2, inner]);
            let rhs = m.cmp(b, pred::NE, res, z);
            let cond = m.bin(b, Bin::And, g, rhs);
            let (t_blk, f_blk) = (m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
            m.call(t_blk, writes, vec![k1, z]);
            m.terminate(t_blk, Term::Ret);
            m.call(f_blk, writes, vec![z, z]);
            m.terminate(f_blk, Term::Ret);

            m.optimise(GUARDED | FOLD | DEAD);
            assert!(
                !m.blocks[b]
                    .body
                    .iter()
                    .any(|&i| matches!(m.insts[i as usize].op, Op::Select(..))),
                "whitelisted dx.op.binary IMin (38) must unwrap guarded select under and"
            );
            let V::Inst(res_id) = res else { unreachable!() };
            assert!(matches!(
                &m.insts[res_id as usize].op,
                Op::Call(_, args) if args.as_slice() == [imin, r2, r1]
            ));
            m.write();
        }
        {
            let Kit { mut m, b, reads, writes } = kit();
            let (i32t, f32t) = (m.int(32), m.float());
            let bin_fty = m.func_ty(f32t, vec![i32t, f32t, f32t]);
            m.ptr(bin_fty);
            let bin_f32 = m.function("dx.op.binary.f32", bin_fty, Some(Attr::ReadNone), false);
            let (z, k1, k2, k3) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3));
            let r0 = m.call(b, reads, vec![z, k1]);
            let r1 = m.call(b, reads, vec![z, k2]);
            let r2 = m.call(b, reads, vec![z, k3]);
            let r1_f = m.cast(b, Cast::Bitcast, r1, f32t);
            let r2_f = m.cast(b, Cast::Bitcast, r2, f32t);
            let zf = m.f32(0.0f32.to_bits());
            let one_f = m.f32(1.0f32.to_bits());
            let g = m.cmp(b, pred::NE, r0, z);
            let inner = m.select(b, g, r1_f, one_f);
            let fmax = m.i32(35);
            let res = m.call(b, bin_f32, vec![fmax, r2_f, inner]);
            let rhs = m.cmp(b, pred::ONE, res, zf);
            let cond = m.bin(b, Bin::And, g, rhs);
            let (t_blk, f_blk) = (m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
            m.call(t_blk, writes, vec![k1, z]);
            m.terminate(t_blk, Term::Ret);
            m.call(f_blk, writes, vec![z, z]);
            m.terminate(f_blk, Term::Ret);

            m.optimise(GUARDED | FOLD | DEAD);
            assert!(
                !m.blocks[b]
                    .body
                    .iter()
                    .any(|&i| matches!(m.insts[i as usize].op, Op::Select(..))),
                "whitelisted dx.op.binary FMax (35) must unwrap guarded select under and"
            );
            let V::Inst(res_id) = res else { unreachable!() };
            assert!(matches!(
                &m.insts[res_id as usize].op,
                Op::Call(_, args) if args.as_slice() == [fmax, r2_f, r1_f]
            ));
            m.write();
        }

        for op in [Bin::SDiv, Bin::URem] {
            let Kit { mut m, b, reads, writes } = kit();
            let (z, k1, k2) = (m.i32(0), m.i32(1), m.i32(2));
            let denom = m.call(b, reads, vec![z, k1]);
            let num = m.call(b, reads, vec![z, k2]);
            let g = m.cmp(b, pred::NE, denom, z);
            let safe_denom = m.select(b, g, denom, k1);
            let q = m.bin(b, op, num, safe_denom);
            let rhs = m.cmp(b, pred::NE, q, z);
            let cond = m.bin(b, Bin::And, g, rhs);
            let (t_blk, f_blk) = (m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
            m.call(t_blk, writes, vec![k1, z]);
            m.terminate(t_blk, Term::Ret);
            m.call(f_blk, writes, vec![z, z]);
            m.terminate(f_blk, Term::Ret);

            m.optimise(GUARDED | FOLD | DEAD);
            assert!(
                select_operands(&m, safe_denom).is_some(),
                "{op:?}: and(denom != 0, rhs) must keep guarded non-zero divisor select"
            );
            m.write();
        }
    }

    #[test]
    fn guarded_demand_sdiv_urem_divisor_kept_and_fdiv_unwrapped() {
        let Kit { mut m, b, reads, writes } = kit();
        let (i32t, f32t) = (m.int(32), m.float());
        let (z, k1, k2, k3, k4) = (m.i32(0), m.i32(1), m.i32(2), m.i32(3), m.i32(4));
        let cond_v = m.call(b, reads, vec![z, k1]);
        let num = m.call(b, reads, vec![z, k2]);
        let denom = m.call(b, reads, vec![z, k3]);
        let old = m.call(b, reads, vec![z, k4]);
        let g = m.cmp(b, pred::NE, cond_v, z);

        let safe_sdiv = m.select(b, g, denom, k1);
        let q_s = m.bin(b, Bin::SDiv, num, safe_sdiv);
        let out_s = m.select(b, g, q_s, old);

        let safe_urem = m.select(b, g, denom, k2);
        let q_u = m.bin(b, Bin::URem, num, safe_urem);
        let out_u = m.select(b, g, q_u, old);

        let num_f = m.cast(b, Cast::Bitcast, num, f32t);
        let denom_f = m.cast(b, Cast::Bitcast, denom, f32t);
        let one_f = m.f32(1.0f32.to_bits());
        let safe_fdiv = m.select(b, g, denom_f, one_f);
        let q_f = m.bin(b, Bin::SDiv, num_f, safe_fdiv);
        let q_fi = m.cast(b, Cast::Bitcast, q_f, i32t);
        let out_f = m.select(b, g, q_fi, old);

        let su = m.bin(b, Bin::Add, out_s, out_u);
        let sum = m.bin(b, Bin::Add, su, out_f);
        m.call(b, writes, vec![sum, z]);
        m.terminate(b, Term::Ret);

        m.optimise(GUARDED | FOLD | REUSE | DEAD);
        assert!(select_operands(&m, safe_sdiv).is_some(), "int SDiv divisor must stay guarded");
        assert!(select_operands(&m, safe_urem).is_some(), "int URem divisor must stay guarded");
        let V::Inst(q_f_id) = q_f else { unreachable!() };
        assert!(matches!(
            m.insts[q_f_id as usize].op,
            Op::Bin(Bin::SDiv, a, b) if a == num_f && b == denom_f
        ));
        m.write();
    }

    #[test]
    fn guarded_demand_opt_in_default_mask_is_127() {
        assert_eq!(GUARDED, 512);
        assert_eq!(DEFAULT, 127);
        assert_eq!(MODULE, 0x6ff5_7edf);
        assert_eq!(ALL, 0xffff_feff);
        assert_eq!(ALL, MODULE | FIRST | PAIR_RETRY | PARTIAL_WAVE_TAIL | LOCAL_WAVE_BODY | ROW_BASE | MESH_ROWS);
        assert_eq!(crate::emit::parse_shader_opt(None), DEFAULT);
        assert_eq!(crate::emit::parse_shader_opt(Some("invalid")), DEFAULT);
        assert_eq!(crate::emit::parse_shader_opt(Some("127")) & GUARDED, 0);
        assert_eq!(crate::emit::parse_shader_opt(Some("512")), GUARDED);
        assert_eq!(crate::emit::parse_shader_opt(Some("639")), DEFAULT | GUARDED);
        assert_eq!(crate::emit::parse_shader_opt(Some("767")), DEFAULT | HOIST | GUARDED);
    }

    #[test]
    fn guarded_demand_dead_select_sharing_operand_with_live_arm() {
        let Kit { mut m, b, reads, writes } = kit();
        let (z, k1, k2, k7) = (m.i32(0), m.i32(1), m.i32(2), m.i32(7));
        let r0 = m.call(b, reads, vec![z, k1]);
        let r1 = m.call(b, reads, vec![z, k2]);
        let cond = m.cmp(b, pred::NE, r0, z);
        let v = m.select(b, cond, r1, k7);
        let op_v = m.bin(b, Bin::Add, v, k1);
        let mid = m.select(b, cond, op_v, v);
        let fallback = m.bin(b, Bin::Add, v, k2);
        let outer = m.select(b, cond, mid, fallback);
        m.call(b, writes, vec![outer, z]);
        m.terminate(b, Term::Ret);

        m.optimise(ALL);
        m.write();
        let stored = stores(&m, b);
        assert_eq!(stored.len(), 1);
        let (c, t, f) = select_operands(&m, stored[0][0]).expect("outer select kept");
        assert_eq!(c, cond);
        assert_eq!(m.int_k(f), Some((32, 9)), "false arm must stay 7 + 2 = 9, not r1 + 2");
        let V::Inst(tid) = t else { panic!("expected add(r1, 1) on true arm, got {t:?}") };
        assert!(
            matches!(m.insts[tid as usize].op, Op::Bin(Bin::Add, a, b) if (a == r1 && b == k1) || (a == k1 && b == r1)),
            "true arm must compute r1 + 1, got {:?}",
            m.insts[tid as usize].op
        );
    }

    fn handle_indices<const N: usize>(flags: [bool; N]) -> [V; N] {
        let mut m = Module::default();
        let (i32t, void) = (m.int(32), m.void());
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(tid_ty);
        let tid = m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let bool_t = m.int(1);
        let heap_ty = m.func_ty(i32t, vec![i32t, i32t, bool_t, bool_t]);
        m.ptr(heap_ty);
        let heap = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let sink_ty = m.func_ty(void, vec![i32t; N + 1]);
        m.ptr(sink_ty);
        let sink = m.function("dx.op.sink", sink_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let (k95, k0, k1, k218) = (m.i32(95), m.i32(0), m.i32(1), m.i32(218));
        let no = m.bool(false);
        let lane = m.call(b, tid, vec![k95, k0]);
        let handles = flags.map(|flag| {
            let index = m.bin(b, Bin::Add, lane, k1);
            let flag = m.bool(flag);
            m.call(b, heap, vec![k218, index, no, flag])
        });
        let mut args = vec![k0];
        args.extend(handles);
        m.call(b, sink, args);
        m.terminate(b, Term::Ret);
        m.optimise(REUSE);
        handles.map(|h| {
            let V::Inst(i) = h else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        })
    }

    #[test]
    fn the_index_of_a_non_uniform_heap_handle_is_kept_apart_from_an_equal_uniform_one() {
        let [a, b] = handle_indices([true, false]);
        assert_ne!(a, b);
        let [a, b] = handle_indices([true, true]);
        assert_eq!(a, b);
    }

    #[test]
    fn indices_of_one_kind_still_merge_after_one_of_the_other_kind() {
        let [u, n1, n2] = handle_indices([false, true, true]);
        assert_ne!(u, n1);
        assert_eq!(n1, n2);
        let [n, u1, u2] = handle_indices([true, false, false]);
        assert_ne!(n, u1);
        assert_eq!(u1, u2);
        let [a, b, c] = handle_indices([true, true, true]);
        assert!(a == b && b == c);
    }

    #[test]
    fn half_conversion_only_needs_the_low_bits_of_its_input() {
        let mut m = Module::default();
        let word = m.int(32);
        let float = m.float();
        let void = m.void();
        let signature = m.func_ty(float, vec![word, word]);
        let convert = m.function("dx.op.legacyF16ToF32", signature, Some(Attr::ReadNone), false);
        let signature = m.func_ty(void, vec![float]);
        let keep_result = m.function("test.keepFloat", signature, None, false);
        let signature = m.func_ty(void, vec![word]);
        let keep_word = m.function("test.keepWord", signature, None, false);
        let block = m.new_block();
        let input = m.undef(word);
        let opcode = m.i32(131);
        let mut masks = Vec::new();
        for (bits, reversed, redundant, shared) in [
            (0xffff, false, true, false),
            (0x8000ffff, true, true, false),
            (0xfffe, false, false, false),
            (0xffff, false, true, true),
        ] {
            let mask = m.i32(bits);
            let (a, b) = if reversed { (mask, input) } else { (input, mask) };
            let masked = m.bin(block, Bin::And, a, b);
            let V::Inst(call) = m.call(block, convert, vec![opcode, masked]) else { unreachable!() };
            let mut changed = false;
            m.simplify(call, &mut changed);
            let Op::Call(_, args) = &m.insts[call as usize].op else { unreachable!() };
            assert_eq!(changed, redundant);
            assert_eq!(args[1], if redundant { input } else { masked });
            let V::Inst(i) = masked else { unreachable!() };
            m.call(block, keep_result, vec![V::Inst(call)]);
            if shared {
                m.call(block, keep_word, vec![masked]);
            }
            masks.push((i, !redundant || shared));
        }
        m.terminate(block, Term::Ret);
        let effects = m.effects();
        m.drop_dead_insts(&effects);
        for (i, kept) in masks {
            assert_eq!(m.blocks[block].body.contains(&i), kept);
        }
    }

    fn folded_handle_indices(flags: [bool; 2]) -> (V, V, V) {
        let mut k = kit();
        let heap = heap_fns(&mut k.m);
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, one]);
        let y = k.m.call(k.b, k.reads, vec![two, two]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(cond, then, other));
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));

        let i32t = k.m.int(32);
        let first = k.m.phi(join, i32t);
        k.m.set_phi(first, vec![(x, then), (x, other)]);
        let second = k.m.phi(join, i32t);
        k.m.set_phi(second, vec![(x, then), (x, other)]);

        let flag = |non_uniform| if non_uniform { heap.yes } else { heap.no };
        let first_handle = k.m.call(join, heap.heap, vec![heap.op_heap, first, heap.no, flag(flags[0])]);
        let second_handle = k.m.call(join, heap.heap, vec![heap.op_heap, second, heap.no, flag(flags[1])]);
        k.m.call(join, k.writes, vec![first_handle, one]);
        k.m.call(join, k.writes, vec![second_handle, two]);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(FOLD);

        let index = |m: &Module, handle: V| {
            let V::Inst(i) = handle else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else {
                panic!()
            };
            args[1]
        };
        (index(&k.m, first_handle), index(&k.m, second_handle), x)
    }

    #[test]
    fn fold_keeps_equal_heap_index_phis_apart_by_kind() {
        for flags in [[false, true], [true, false]] {
            let (a, b, x) = folded_handle_indices(flags);
            assert_ne!(a, b, "flags {flags:?}");
            assert_ne!(a == x, b == x, "exactly one mixed-kind phi should fold: {flags:?}");
        }
        for flags in [[false, false], [true, true]] {
            let (a, b, x) = folded_handle_indices(flags);
            assert_eq!(a, b, "flags {flags:?}");
            assert_eq!(a, x, "same-kind phis should fold to their common input: {flags:?}");
        }
    }

    #[test]
    fn row_aligned_address_handles_or_terms_and_wrapping() {
        let mut m = Module::default();
        let b = m.new_block();
        let ty = m.int(32);
        let ptr = m.global("address", ty, 3);
        let x = m.load(b, ptr);
        let (four, k3, k20) = (m.i32(4), m.i32(3), m.i32(20));
        let base = m.bin(b, Bin::Shl, x, four);
        let sum = m.bin(b, Bin::Add, base, k20);
        let or = m.bin(b, Bin::Or, base, k3);
        let both = m.bin(b, Bin::Add, or, k20);
        let loose = m.bin(b, Bin::Add, x, k20);
        let const_sum = m.i32(32);
        m.terminate(b, Term::Ret);
        assert_eq!(m.row_aligned_address(sum), Some((vec![base], 20)));
        assert_eq!(m.row_aligned_address(both), Some((vec![base], 23)));
        assert_eq!(m.row_aligned_address(loose), None);
        assert_eq!(m.row_aligned_address(const_sum), None);
    }

    #[test]
    fn cbuffer_rows_at_aligned_addresses_fuse_and_fold_selects() {
        use crate::emit::shader::Shader;

        let build = |aligned: bool| -> (usize, usize) {
            let mut s = Shader::new(false);
            let b = s.entry;
            let i32t = s.t.i32;
            let ptr = s.m.global("io", i32t, 3);
            let x = s.m.load(b, ptr);
            let four = s.m.i32(4);
            let base = if aligned { s.m.bin(b, Bin::Shl, x, four) } else { x };
            let h = s.root_cbv_handle(0);
            let dword = |s: &mut Shader, base: V, h: V, k: u32| -> V {
                let b = s.entry;
                let a = if k == 0 {
                    base
                } else {
                    let off = s.m.i32(k);
                    s.m.bin(b, Bin::Add, base, off)
                };
                let four = s.m.i32(4);
                let ri = s.m.bin(b, Bin::LShr, a, four);
                let r = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, ri]);
                let two = s.m.i32(2);
                let three = s.m.i32(3);
                let comp = s.m.bin(b, Bin::LShr, a, two);
                let comp = s.m.bin(b, Bin::And, comp, three);
                let mut x = s.m.extract(b, r, 0);
                for j in 1..4 {
                    let e = s.m.extract(b, r, j);
                    let jc = s.m.i32(j);
                    let is = s.m.cmp(b, pred::EQ, comp, jc);
                    x = s.m.select(b, is, e, x);
                }
                x
            };
            let x0 = dword(&mut s, base, h, 0);
            let x1 = dword(&mut s, base, h, 4);
            let sum = s.m.bin(b, Bin::Add, x0, x1);
            s.m.store(b, ptr, sum);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(FOLD | DEAD | REUSE | CBUF_ROWS);
            let body: Vec<u32> =
                s.m.blocks.iter().flat_map(|blk| blk.phis.iter().chain(&blk.body).copied()).collect();
            let calls = body
                .iter()
                .filter(|&&i| {
                    matches!(&s.m.insts[i as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.cbufferLoadLegacy.i32")
                })
                .count();
            let selects = body
                .iter()
                .filter(|&&i| matches!(s.m.insts[i as usize].op, Op::Select(..)))
                .count();
            s.m.write();
            (calls, selects)
        };
        assert_eq!(build(true), (1, 0));
        assert_eq!(build(false), (2, 6));
    }

    #[test]
    fn sink_inputs_moves_reads_to_dominators_and_first_use() {
        use crate::emit::shader::Shader;

        let mut s = Shader::new(true);
        let entry = s.entry;
        let [arm, other, header, body, exit] = std::array::from_fn(|_| s.m.new_block());
        let (i32t, f32t) = (s.t.i32, s.t.f32);
        let undef = s.m.undef(i32t);
        let k0 = s.m.i32(0);
        let ptr = s.m.global("io", i32t, 3);
        let input = |s: &mut Shader, col: u8| {
            let c = s.m.i8(col);
            let v = s.op(entry, "loadInput.f32", Attr::ReadNone, f32t, 4, &[k0, k0, c, undef]);
            (v, s.m.cast(entry, Cast::Bitcast, v, i32t))
        };
        let (in_arm, cast_arm) = input(&mut s, 0);
        let (in_ddx, cast_ddx) = input(&mut s, 1);
        let (in_loop, cast_loop) = input(&mut s, 2);
        let flag = s.m.load(entry, ptr);
        let cond = s.m.cmp(entry, pred::NE, flag, k0);
        s.m.terminate(entry, Term::CondBr(cond, arm, other));
        let one = s.m.i32(1);
        let sum = s.m.bin(arm, Bin::Add, cast_arm, one);
        s.m.store(arm, ptr, sum);
        let ddx = s.op(arm, "unary.f32", Attr::ReadNone, f32t, 83, &[in_ddx]);
        let ddx = s.m.cast(arm, Cast::Bitcast, ddx, i32t);
        s.m.store(arm, ptr, ddx);
        s.m.store(arm, ptr, cast_ddx);
        s.m.terminate(arm, Term::Ret);
        s.m.terminate(other, Term::Br(header));
        let again = s.m.load(header, ptr);
        let more = s.m.cmp(header, pred::NE, again, k0);
        s.m.terminate(header, Term::CondBr(more, body, exit));
        let turn = s.m.bin(body, Bin::Add, cast_loop, one);
        s.m.store(body, ptr, turn);
        s.m.terminate(body, Term::Br(header));
        s.m.terminate(exit, Term::Ret);
        s.m.optimise(SINK_INPUTS);

        let at = |v: V| {
            let V::Inst(i) = v else { unreachable!() };
            s.m.blocks.iter().position(|blk| blk.body.contains(&i)).expect("kept")
        };
        let pos = |v: V| {
            let V::Inst(i) = v else { unreachable!() };
            s.m.blocks
                .iter()
                .find_map(|blk| blk.body.iter().position(|&id| id == i))
                .expect("kept")
        };
        assert_eq!((at(in_arm), at(cast_arm), at(sum)), (arm, arm, arm));
        assert!(pos(in_arm) < pos(cast_arm));
        assert!(pos(cast_arm) < pos(sum));
        assert_eq!((at(in_ddx), at(cast_ddx)), (entry, entry));
        assert_eq!((at(in_loop), at(cast_loop)), (other, other));

        let mut s = Shader::new(true);
        let b = s.entry;
        let (i32t, f32t) = (s.t.i32, s.t.f32);
        let undef = s.m.undef(i32t);
        let (k0, k2, k3) = (s.m.i32(0), s.m.i32(2), s.m.i32(3));
        let c = s.m.i8(0);
        let ptr = s.m.global("io", i32t, 3);
        let v = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[k0, k0, c, undef]);
        let cast = s.m.cast(b, Cast::Bitcast, v, i32t);
        let a = s.m.load(b, ptr);
        let barrier = s.m.insts.len() as u32;
        s.m.store(b, ptr, a);
        let t1 = s.m.bin(b, Bin::Add, a, k2);
        let t2 = s.m.bin(b, Bin::Add, t1, k3);
        let sum = s.m.bin(b, Bin::Add, cast, t2);
        s.m.store(b, ptr, sum);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(SINK_INPUTS);
        let pos = |v: V| {
            let V::Inst(i) = v else { unreachable!() };
            s.m.blocks[b].body.iter().position(|&id| id == i).expect("kept")
        };
        assert!(pos(a) < pos(v));
        assert!(pos(v) < pos(cast));
        assert!(pos(cast) < pos(V::Inst(barrier)));
        assert!(pos(V::Inst(barrier)) < pos(t1));
        assert!(pos(t1) < pos(t2));
        assert!(pos(t2) < pos(sum));
    }
}

#[cfg(test)]
mod fold_tests {
    use super::*;
    use crate::emit::lower;

    pub(super) struct Kit {
        pub(super) m: Module,
        pub(super) b: usize,
        reads: V,
        writes: V,
    }

    pub(super) fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    impl Kit {
        pub(super) fn input(&mut self, n: u32) -> V {
            let n = self.m.i32(n);
            self.m.call(self.b, self.reads, vec![n, n])
        }

        pub(super) fn store(&mut self, v: V) {
            let ty = self.m.type_of(v);
            let v = match self.m.int_bits(ty) {
                Some(32) => v,
                Some(_) => {
                    let i32t = self.m.int(32);
                    self.m.cast(self.b, Cast::ZExt, v, i32t)
                }
                None => panic!("an integer"),
            };
            let z = self.m.i32(0);
            self.m.call(self.b, self.writes, vec![z, v]);
        }

        pub(super) fn op(&mut self, name: &str, ret: Ty, opcode: u32, args: &[V]) -> V {
            let i32t = self.m.int(32);
            let mut params = vec![i32t];
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            let f = self
                .m
                .function(&format!("dx.op.{name}"), fty, Some(Attr::ReadNone), false);
            let mut call = vec![self.m.i32(opcode)];
            call.extend_from_slice(args);
            self.m.call(self.b, f, call)
        }
    }

    fn run(m: &Module, inputs: &[u32]) -> Vec<u64> {
        let mut vals: Vec<Option<u64>> = vec![None; m.insts.len()];
        let mut stored = Vec::new();
        let eval = |vals: &[Option<u64>], v: V| -> u64 {
            match v {
                V::Inst(i) => vals[i as usize].expect("a value defined before its use"),
                V::Const(_) => m.int_k(v).expect("an integer constant").1,
                _ => panic!("a global or function as a value"),
            }
        };
        let (mut b, mut from) = (0usize, usize::MAX);
        for _ in 0..1000 {
            let blk = &m.blocks[b];
            let joined: Vec<(u32, u64)> = blk
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        panic!("a join")
                    };
                    let v = incoming
                        .iter()
                        .find(|x| x.1 == from)
                        .expect("the edge taken");
                    (p, eval(&vals, v.0))
                })
                .collect();
            for (p, x) in joined {
                vals[p as usize] = Some(x);
            }
            for &i in &blk.body {
                let inst = &m.insts[i as usize];
                let bits = m.int_bits(inst.ty).unwrap_or(0);
                let r = match &inst.op {
                    Op::Bin(op, x, y) => {
                        let (x, y) = (eval(&vals, *x), eval(&vals, *y));
                        let shift = || {
                            assert!(y < u64::from(bits), "a shift by the width or more");
                            y
                        };
                        let r = match op {
                            Bin::Add => x.wrapping_add(y),
                            Bin::Sub => x.wrapping_sub(y),
                            Bin::Mul => x.wrapping_mul(y),
                            Bin::UDiv => x / y,
                            Bin::URem => x % y,
                            Bin::And => x & y,
                            Bin::Or => x | y,
                            Bin::Xor => x ^ y,
                            Bin::Shl => x << shift(),
                            Bin::LShr => x >> shift(),
                            Bin::AShr => (signed(bits, x) >> shift()) as u64,
                            Bin::SDiv => panic!("no signed division here"),
                        };
                        r & mask(bits)
                    }
                    Op::Cmp(p, x, y) => {
                        let w = m.int_bits(m.type_of(*x)).expect("integers");
                        let (x, y) = (eval(&vals, *x), eval(&vals, *y));
                        let (sx, sy) = (signed(w, x), signed(w, y));
                        u64::from(match *p {
                            pred::EQ => x == y,
                            pred::NE => x != y,
                            pred::IUGT => x > y,
                            pred::IUGE => x >= y,
                            pred::IULT => x < y,
                            pred::IULE => x <= y,
                            pred::SGT => sx > sy,
                            pred::SGE => sx >= sy,
                            pred::SLT => sx < sy,
                            _ => sx <= sy,
                        })
                    }
                    Op::Select(c, t, f) => {
                        if eval(&vals, *c) != 0 {
                            eval(&vals, *t)
                        } else {
                            eval(&vals, *f)
                        }
                    }
                    Op::Cast(op, x) => {
                        let from = m.int_bits(m.type_of(*x)).expect("integers");
                        let x = eval(&vals, *x);
                        match op {
                            Cast::SExt => signed(from, x) as u64 & mask(bits),
                            _ => x & mask(bits),
                        }
                    }
                    Op::Call(f, args) => {
                        let a: Vec<u64> = args.iter().map(|&v| eval(&vals, v)).collect();
                        let x = |n: usize| a[n] as u32;
                        u64::from(match (m.funcs[*f as usize].name.as_str(), x(0)) {
                            ("dx.op.bufferLoad.i32", n) => inputs[n as usize],
                            ("dx.op.bufferStore.i32", _) => {
                                stored.push(a[1]);
                                0
                            }
                            ("dx.op.unaryBits.i32", 31) => x(1).count_ones(),
                            ("dx.op.unaryBits.i32", 32) if x(1) == 0 => u32::MAX,
                            ("dx.op.unaryBits.i32", 32) => x(1).trailing_zeros(),
                            ("dx.op.unary.i32", 30) => x(1).reverse_bits(),
                            ("dx.op.binary.i32", 37) => (x(1) as i32).max(x(2) as i32) as u32,
                            ("dx.op.binary.i32", 38) => (x(1) as i32).min(x(2) as i32) as u32,
                            ("dx.op.binary.i32", 39) => x(1).max(x(2)),
                            ("dx.op.binary.i32", 40) => x(1).min(x(2)),
                            (name, code) => panic!("a call the tests do not make: {name} {code}"),
                        })
                    }
                    op => panic!("an instruction the tests do not make: {op:?}"),
                };
                vals[i as usize] = Some(r);
            }
            from = b;
            b = match blk.term.expect("a terminator") {
                Term::Ret => return stored,
                Term::Br(t) => t,
                Term::CondBr(c, t, _) if eval(&vals, c) != 0 => t,
                Term::CondBr(_, _, f) => f,
            };
        }
        panic!("still running")
    }

    fn inputs() -> Vec<[u32; 4]> {
        const EDGES: [u32; 16] = [
            0,
            1,
            2,
            7,
            31,
            32,
            33,
            63,
            64,
            255,
            4096,
            0x7fff_ffff,
            0x8000_0000,
            0x8000_0001,
            0xffff_fffe,
            0xffff_ffff,
        ];
        let mut all = Vec::new();
        for a in EDGES {
            for b in EDGES {
                all.push([a, b, a ^ b.rotate_left(7), b.wrapping_sub(a)]);
            }
        }
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..256 {
            let mut next = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng as u32
            };
            all.push([next(), next() >> (next() & 31), next(), next() & 63]);
        }
        all
    }

    pub(super) fn same<T>(passes: u32, build: impl Fn(&mut Kit) -> T) -> (Module, T) {
        let mut plain = kit();
        build(&mut plain);
        plain.m.terminate(plain.b, Term::Ret);
        let mut k = kit();
        let made = build(&mut k);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(passes);
        for inputs in inputs() {
            assert_eq!(
                run(&plain.m, &inputs),
                run(&k.m, &inputs),
                "inputs {inputs:#x?}"
            );
        }
        k.m.write();
        (k.m, made)
    }

    pub(super) fn ops(m: &Module) -> Vec<&Op> {
        let reached = m.reached();
        let blocks = m.blocks.iter().enumerate().filter(|(b, _)| reached[*b]);
        blocks
            .flat_map(|(_, blk)| blk.phis.iter().chain(&blk.body))
            .map(|&i| &m.insts[i as usize].op)
            .collect()
    }

    fn stored(m: &Module) -> Vec<V> {
        ops(m)
            .into_iter()
            .filter_map(|op| match op {
                Op::Call(f, args) if m.funcs[*f as usize].name.contains("Store") => Some(args[1]),
                _ => None,
            })
            .collect()
    }

    pub(super) fn count(m: &Module, f: impl Fn(&Op) -> bool) -> usize {
        ops(m).into_iter().filter(|op| f(op)).count()
    }

    fn calls(m: &Module, name: &str) -> usize {
        count(
            m,
            |op| matches!(op, Op::Call(f, _) if m.funcs[*f as usize].name == name),
        )
    }

    #[test]
    fn constants_added_in_a_row_are_one_sum() {
        let (m, x) = same(ALL, |k| {
            let x = k.input(0);
            let (big, five, seven, three, minus3) = (
                k.m.i32(17336),
                k.m.i32(5),
                k.m.i32(7),
                k.m.i32(3),
                k.m.i32(-3i32 as u32),
            );
            let a = k.m.bin(k.b, Bin::Add, x, big);
            let a = k.m.bin(k.b, Bin::Sub, a, big);
            k.store(a);
            let b = k.m.bin(k.b, Bin::Sub, x, five);
            let b = k.m.bin(k.b, Bin::Add, seven, b);
            k.store(b);
            let c = k.m.bin(k.b, Bin::Add, three, x);
            let c = k.m.bin(k.b, Bin::Add, c, minus3);
            k.store(c);
            let d = k.m.bin(k.b, Bin::Sub, five, x);
            let d = k.m.bin(k.b, Bin::Add, d, seven);
            k.store(d);
            x
        });
        let s = stored(&m);
        assert_eq!((s[0], s[2]), (x, x));
        let two = m.consts.iter().position(|c| c.1 == Const::Int(2));
        assert!(
            matches!(m.insts[s[1].inst()].op, Op::Bin(Bin::Add, a, V::Const(k))
            if a == x && Some(k as usize) == two)
        );
        assert!(matches!(m.insts[s[3].inst()].op, Op::Bin(Bin::Add, ..)));
    }

    #[test]
    fn a_value_less_itself_is_zero() {
        let (m, _) = same(ALL, |k| {
            let x = k.input(0);
            let a = k.m.bin(k.b, Bin::Sub, x, x);
            let b = k.m.bin(k.b, Bin::Xor, x, x);
            k.store(a);
            k.store(b);
            let y = k.input(1);
            let c = k.m.cmp(k.b, pred::IULT, x, y);
            let yes = k.m.bool(true);
            let nc = k.m.bin(k.b, Bin::Xor, c, yes);
            let both = k.m.bin(k.b, Bin::And, c, nc);
            let either = k.m.bin(k.b, Bin::Or, nc, c);
            k.store(both);
            k.store(either);
        });
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(..) | Op::Cmp(..))), 0);
    }

    #[test]
    fn unsigned_division_by_a_power_of_two_shifts() {
        let (m, _) = same(ALL, |k| {
            let x = k.input(0);
            for (op, d) in [
                (Bin::UDiv, 8),
                (Bin::UDiv, 0x8000_0000),
                (Bin::UDiv, 6),
                (Bin::URem, 32),
                (Bin::URem, 1),
                (Bin::URem, 0x8000_0000),
                (Bin::URem, 12),
            ] {
                let d = k.m.i32(d);
                let r = k.m.bin(k.b, op, x, d);
                k.store(r);
            }
        });
        let div = |op: &&Op, n: Bin| matches!(op, Op::Bin(b, ..) if *b == n);
        let ops = ops(&m);
        assert_eq!(ops.iter().filter(|op| div(op, Bin::UDiv)).count(), 1);
        assert_eq!(ops.iter().filter(|op| div(op, Bin::URem)).count(), 1);
        assert_eq!(ops.iter().filter(|op| div(op, Bin::LShr)).count(), 2);
    }

    #[test]
    fn shifts_there_and_back_that_drop_nothing() {
        let (m, _) = same(ALL, |k| {
            let x = k.input(0);
            let (k8, k12, k16, ff, ffff, wider) = (
                k.m.i32(8),
                k.m.i32(12),
                k.m.i32(16),
                k.m.i32(0xff),
                k.m.i32(0xffff),
                k.m.i32(0x1ffff),
            );
            let up = k.m.bin(k.b, Bin::Shl, x, k16);
            let back = k.m.bin(k.b, Bin::LShr, up, k16);
            let a = k.m.bin(k.b, Bin::And, back, ffff);
            k.store(a);
            let b = k.m.bin(k.b, Bin::And, wider, back);
            k.store(b);
            let low = k.m.bin(k.b, Bin::And, x, ff);
            let up = k.m.bin(k.b, Bin::Shl, low, k8);
            let c = k.m.bin(k.b, Bin::LShr, up, k12);
            k.store(c);
            let up = k.m.bin(k.b, Bin::Shl, low, k12);
            let d = k.m.bin(k.b, Bin::LShr, up, k12);
            k.store(d);
            let up = k.m.bin(k.b, Bin::Shl, x, k8);
            let e = k.m.bin(k.b, Bin::LShr, up, k12);
            k.store(e);
        });
        let s = stored(&m);
        assert!(matches!(m.insts[s[0].inst()].op, Op::Bin(Bin::And, ..)));
        assert!(
            matches!(m.insts[s[2].inst()].op, Op::Bin(Bin::LShr, V::Inst(l), _)
            if matches!(m.insts[l as usize].op, Op::Bin(Bin::And, ..)))
        );
        assert!(matches!(m.insts[s[3].inst()].op, Op::Bin(Bin::And, ..)));
        assert!(
            matches!(m.insts[s[4].inst()].op, Op::Bin(Bin::LShr, V::Inst(l), _)
            if matches!(m.insts[l as usize].op, Op::Bin(Bin::Shl, ..)))
        );
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::Shl, ..))), 2);
    }

    #[test]
    fn masks_and_compares_of_bounded_values() {
        let (m, _) = same(ALL, |k| {
            let (x, y) = (k.input(0), k.input(1));
            let i32t = k.m.int(32);
            let (k15, k16, k17, k28, ff, fff, one) = (
                k.m.i32(15),
                k.m.i32(16),
                k.m.i32(17),
                k.m.i32(28),
                k.m.i32(0xff),
                k.m.i32(0xfff),
                k.m.i32(1),
            );
            let low = k.m.bin(k.b, Bin::And, x, ff);
            let a = k.m.bin(k.b, Bin::And, fff, low);
            k.store(a);
            let top = k.m.bin(k.b, Bin::LShr, x, k28);
            let b = k.m.bin(k.b, Bin::And, top, k15);
            k.store(b);
            let bit = k.m.cmp(k.b, pred::IULT, x, y);
            let wide = k.m.cast(k.b, Cast::ZExt, bit, i32t);
            let c = k.m.bin(k.b, Bin::And, wide, one);
            k.store(c);
            let sum = k.m.bin(k.b, Bin::Add, top, wide);
            for p in [
                pred::IULT,
                pred::IULE,
                pred::NE,
                pred::IUGE,
                pred::IUGT,
                pred::EQ,
                pred::SLT,
            ] {
                let c = k.m.cmp(k.b, p, sum, k17);
                k.store(c);
            }
            let sel = k.m.select(k.b, bit, top, low);
            let k256 = k.m.i32(256);
            let d = k.m.cmp(k.b, pred::IULT, sel, k256);
            k.store(d);
            let min = k.op("binary.i32", i32t, 40, &[y, k15]);
            let e = k.m.cmp(k.b, pred::IULT, min, k16);
            k.store(e);
        });
        let s = stored(&m);
        assert!(matches!(
            m.insts[s[0].inst()].op,
            Op::Bin(Bin::And, _, V::Const(_))
        ));
        assert!(matches!(m.insts[s[1].inst()].op, Op::Bin(Bin::LShr, ..)));
        assert!(matches!(m.insts[s[2].inst()].op, Op::Cast(Cast::ZExt, _)));
        assert_eq!(count(&m, |op| matches!(op, Op::Cmp(..))), 2);
    }

    #[test]
    fn the_low_bits_of_a_sum_with_an_aligned_term() {
        let (m, _) = same(ALL, |k| {
            let (x, y) = (k.input(0), k.input(1));
            let (minus32, k31, k32, k5, k64) = (
                k.m.i32(-32i32 as u32),
                k.m.i32(31),
                k.m.i32(32),
                k.m.i32(5),
                k.m.i32(64),
            );
            let aligned = k.m.bin(k.b, Bin::And, x, minus32);
            let lane = k.m.bin(k.b, Bin::And, y, k31);
            let sum = k.m.bin(k.b, Bin::Add, aligned, lane);
            let a = k.m.bin(k.b, Bin::URem, sum, k32);
            k.store(a);
            let up = k.m.bin(k.b, Bin::Shl, x, k5);
            let sum = k.m.bin(k.b, Bin::Add, y, up);
            let b = k.m.bin(k.b, Bin::And, sum, k31);
            k.store(b);
            let times = k.m.bin(k.b, Bin::Mul, k64, x);
            let sum = k.m.bin(k.b, Bin::Add, times, y);
            let c = k.m.bin(k.b, Bin::And, sum, k31);
            k.store(c);
            let k16 = k.m.i32(16);
            let times = k.m.bin(k.b, Bin::Mul, x, k16);
            let sum = k.m.bin(k.b, Bin::Add, times, y);
            let d = k.m.bin(k.b, Bin::And, sum, k31);
            k.store(d);
            lane
        });
        let s = stored(&m);
        assert!(matches!(m.insts[s[0].inst()].op, Op::Bin(Bin::And, ..)));
        for v in &s[..3] {
            let Op::Bin(Bin::And, a, _) = m.insts[v.inst()].op else {
                panic!("a mask")
            };
            assert!(matches!(m.insts[a.inst()].op, Op::Call(..)), "of the read");
        }
        assert!(
            matches!(m.insts[s[3].inst()].op, Op::Bin(Bin::And, V::Inst(a), _)
            if matches!(m.insts[a as usize].op, Op::Bin(Bin::Add, ..)))
        );
    }

    #[test]
    fn compares_with_zero_of_counts_minima_and_selects() {
        let (m, (x, c)) = same(ALL, |k| {
            let (x, y) = (k.input(0), k.input(1));
            let i32t = k.m.int(32);
            let (z, k4096, ones, five, two, one) = (
                k.m.i32(0),
                k.m.i32(4096),
                k.m.i32(u32::MAX),
                k.m.i32(5),
                k.m.i32(2),
                k.m.i32(1),
            );
            let min = k.op("binary.i32", i32t, 40, &[k4096, x]);
            let a = k.m.cmp(k.b, pred::NE, min, z);
            k.store(a);
            let min0 = k.op("binary.i32", i32t, 40, &[x, z]);
            let a0 = k.m.cmp(k.b, pred::EQ, z, min0);
            k.store(a0);
            let n = k.op("unaryBits.i32", i32t, 31, &[x]);
            let b = k.m.cmp(k.b, pred::EQ, n, z);
            k.store(b);
            let c = k.m.cmp(k.b, pred::IULT, x, y);
            let sel = k.m.select(k.b, c, ones, z);
            for (p, kv) in [
                (pred::EQ, ones),
                (pred::NE, ones),
                (pred::EQ, z),
                (pred::NE, z),
                (pred::EQ, five),
                (pred::NE, five),
            ] {
                let t = k.m.cmp(k.b, p, sel, kv);
                k.store(t);
            }
            let sel = k.m.select(k.b, c, one, two);
            let t = k.m.cmp(k.b, pred::EQ, two, sel);
            k.store(t);
            (x, c)
        });
        let s = stored(&m);
        let wide = |v: V| match m.insts[v.inst()].op {
            Op::Cast(Cast::ZExt, b) => b,
            _ => panic!("a widened bit"),
        };
        assert!(matches!(m.insts[wide(s[0]).inst()].op, Op::Cmp(pred::NE, a, _) if a == x));
        assert!(matches!(m.insts[wide(s[2]).inst()].op, Op::Cmp(pred::EQ, a, _) if a == x));
        let not_c = |v: V| matches!(m.insts[v.inst()].op, Op::Bin(Bin::Xor, a, _) if a == c);
        assert_eq!(wide(s[3]), c);
        assert!(not_c(wide(s[4])));
        assert!(not_c(wide(s[5])));
        assert_eq!(wide(s[6]), c);
        assert_eq!(
            (m.int_k(s[7]), m.int_k(s[8])),
            (Some((32, 0)), Some((32, 1)))
        );
        assert!(not_c(wide(s[9])));
        assert_eq!(count(&m, |op| matches!(op, Op::Select(..))), 0);
        assert_eq!(calls(&m, "dx.op.unaryBits.i32"), 0);
    }

    #[test]
    fn selects_of_bits_and_on_opposites() {
        let (m, (c, d)) = same(ALL, |k| {
            let (x, y) = (k.input(0), k.input(1));
            let (yes, no) = (k.m.bool(true), k.m.bool(false));
            let c = k.m.cmp(k.b, pred::IULT, x, y);
            let d = k.m.cmp(k.b, pred::SLT, x, y);
            let a = k.m.select(k.b, c, no, yes);
            k.store(a);
            let b = k.m.select(k.b, c, yes, d);
            k.store(b);
            let e = k.m.select(k.b, c, d, no);
            k.store(e);
            let not_c = k.m.bin(k.b, Bin::Xor, yes, c);
            let f = k.m.select(k.b, not_c, x, y);
            k.store(f);
            (c, d)
        });
        let s = stored(&m);
        let wide = |v: V| match m.insts[v.inst()].op {
            Op::Cast(Cast::ZExt, b) => b,
            _ => panic!("a widened bit"),
        };
        assert!(matches!(m.insts[wide(s[0]).inst()].op, Op::Bin(Bin::Xor, a, _) if a == c));
        assert!(
            matches!(m.insts[wide(s[1]).inst()].op, Op::Bin(Bin::Or, a, b) if (a, b) == (c, d))
        );
        assert!(
            matches!(m.insts[wide(s[2]).inst()].op, Op::Bin(Bin::And, a, b) if (a, b) == (c, d))
        );
        assert!(matches!(m.insts[s[3].inst()].op, Op::Select(a, ..) if a == c));
    }

    #[test]
    fn integer_intrinsics_of_constants() {
        let (m, _) = same(ALL, |k| {
            let i32t = k.m.int(32);
            let (z, one, minus1, f0) = (k.m.i32(0), k.m.i32(1), k.m.i32(u32::MAX), k.m.i32(0xf0));
            for (name, code, args) in [
                ("unaryBits.i32", 31, vec![f0]),
                ("unaryBits.i32", 31, vec![minus1]),
                ("unaryBits.i32", 32, vec![z]),
                ("unaryBits.i32", 32, vec![f0]),
                ("unary.i32", 30, vec![one]),
                ("binary.i32", 37, vec![minus1, one]),
                ("binary.i32", 38, vec![minus1, one]),
                ("binary.i32", 39, vec![minus1, one]),
                ("binary.i32", 40, vec![minus1, one]),
            ] {
                let r = k.op(name, i32t, code, &args);
                k.store(r);
            }
        });
        let s: Vec<_> = stored(&m)
            .into_iter()
            .map(|v| m.int_k(v).expect("a constant").1)
            .collect();
        assert_eq!(
            s,
            [
                4,
                32,
                0xffff_ffff,
                4,
                0x8000_0000,
                1,
                0xffff_ffff,
                0xffff_ffff,
                1
            ]
        );
    }

    #[test]
    fn counts_of_masks_and_of_split_selects() {
        let (m, (x, sh)) = same(ALL, |k| {
            let (x, y) = (k.input(0), k.input(1));
            let i32t = k.m.int(32);
            let (z, one, k31, k32, ones) = (
                k.m.i32(0),
                k.m.i32(1),
                k.m.i32(31),
                k.m.i32(32),
                k.m.i32(u32::MAX),
            );
            let sh = k.m.bin(k.b, Bin::And, x, k31);
            let bit = k.m.bin(k.b, Bin::Shl, one, sh);
            let below = k.m.bin(k.b, Bin::Sub, bit, one);
            let a = k.op("unaryBits.i32", i32t, 31, &[below]);
            k.store(a);
            let full = k.m.cmp(k.b, pred::IUGE, x, k32);
            let mask = k.m.select(k.b, full, ones, below);
            let b = k.op("unaryBits.i32", i32t, 31, &[mask]);
            k.store(b);
            let low = k.m.cmp(k.b, pred::IULT, x, k32);
            let mask = k.m.select(k.b, low, below, ones);
            let b2 = k.op("unaryBits.i32", i32t, 31, &[mask]);
            k.store(b2);
            let less = k.m.bin(k.b, Bin::Sub, x, k32);
            let over = k.m.select(k.b, low, z, less);
            let c = k.m.bin(k.b, Bin::Add, b, over);
            k.store(c);
            let min = k.op("binary.i32", i32t, 40, &[x, k32]);
            let c2 = k.m.bin(k.b, Bin::Add, over, min);
            k.store(c2);
            let c = k.m.cmp(k.b, pred::IULT, x, y);
            let s0 = k.m.select(k.b, c, z, y);
            let s1 = k.m.select(k.b, c, y, z);
            let (n0, n1) = (
                k.op("unaryBits.i32", i32t, 31, &[s0]),
                k.op("unaryBits.i32", i32t, 31, &[s1]),
            );
            let d = k.m.bin(k.b, Bin::Add, n0, n1);
            k.store(d);
            (x, sh)
        });
        let s = stored(&m);
        assert_eq!(s[0], sh);
        assert!(
            matches!(m.insts[s[1].inst()].op, Op::Select(_, k, v) if v == x && m.int_k(k) == Some((32, 32)))
        );
        assert!(
            matches!(m.insts[s[2].inst()].op, Op::Select(_, v, k) if v == x && m.int_k(k) == Some((32, 32)))
        );
        assert_eq!((s[3], s[4]), (x, x));
        assert_eq!(calls(&m, "dx.op.unaryBits.i32"), 1);
    }

    #[test]
    fn a_host_of_32_lanes_bounds_the_lane_and_the_ballot() {
        for (lanes, known) in [(Some(32), 4), (Some(64), 0), (None, 0)] {
            let before = lower::TEST_HOST_WAVE32.replace(lanes.map(|l| l == 32));
            let mut k = kit();
            let i32t = k.m.int(32);
            let four = k.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let lane = k.op("waveGetLaneIndex", i32t, 111, &[]);
            let k32 = k.m.i32(32);
            let low = k.m.cmp(k.b, pred::IULT, lane, k32);
            k.store(low);
            let yes = k.m.bool(true);
            let ballot = k.op("waveActiveBallot", four, 116, &[yes]);
            for n in 0..4 {
                let w = k.m.extract(k.b, ballot, n);
                k.store(w);
            }
            k.m.terminate(k.b, Term::Ret);
            k.m.optimise(ALL);
            lower::TEST_HOST_WAVE32.set(before);
            let s = stored(&k.m);
            let constants = s.iter().filter(|&&v| k.m.int_k(v).is_some()).count();
            assert_eq!(constants, known, "{lanes:?} lanes");
            k.m.write();
        }
    }

    fn cleaned(build: impl Fn(&mut Kit)) -> Module {
        let mut k = kit();
        build(&mut k);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(ALL);
        k.m.write();
        k.m
    }

    #[test]
    fn division_by_zero_is_left_as_it_is() {
        let m = cleaned(|k| {
            let x = k.input(0);
            let (z, eight) = (k.m.i32(0), k.m.i32(8));
            for op in [Bin::UDiv, Bin::URem] {
                for a in [x, eight] {
                    let r = k.m.bin(k.b, op, a, z);
                    k.store(r);
                }
            }
        });
        let div = |n: Bin| count(&m, |op| matches!(op, Op::Bin(b, ..) if *b == n));
        assert_eq!((div(Bin::UDiv), div(Bin::URem)), (2, 2));
        assert_eq!(div(Bin::LShr) + div(Bin::And), 0);
    }

    #[test]
    fn shifts_by_the_width_or_more_are_left_as_they_are() {
        let m = cleaned(|k| {
            let x = k.input(0);
            let (one, k32, k33, ffff) = (k.m.i32(1), k.m.i32(32), k.m.i32(33), k.m.i32(0xffff));
            let a = k.m.bin(k.b, Bin::Shl, one, k32);
            k.store(a);
            let b = k.m.bin(k.b, Bin::LShr, ffff, k33);
            k.store(b);
            let top = k.m.bin(k.b, Bin::LShr, x, k32);
            let c = k.m.bin(k.b, Bin::And, top, one);
            k.store(c);
            let d = k.m.cmp(k.b, pred::IULT, top, one);
            k.store(d);
            let up = k.m.bin(k.b, Bin::Shl, x, k32);
            let back = k.m.bin(k.b, Bin::LShr, up, k32);
            let e = k.m.bin(k.b, Bin::And, back, ffff);
            k.store(e);
        });
        let by_32_or_more = |n: Bin| {
            count(&m, |op| matches!(op, Op::Bin(b, _, s) if *b == n
                && m.int_k(*s).is_some_and(|(_, s)| s >= 32)))
        };
        assert_eq!((by_32_or_more(Bin::Shl), by_32_or_more(Bin::LShr)), (2, 3));
        assert!(stored(&m).iter().all(|&v| m.int_k(v).is_none()));
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 2);
        assert_eq!(count(&m, |op| matches!(op, Op::Cmp(..))), 1);
    }

    #[test]
    fn masks_of_no_bits_and_of_every_bit() {
        let (m, x) = same(ALL, |k| {
            let x = k.input(0);
            let (z, all, ff) = (k.m.i32(0), k.m.i32(u32::MAX), k.m.i32(0xff));
            let low = k.m.bin(k.b, Bin::And, x, ff);
            for v in [x, low] {
                for (op, mask) in [(Bin::And, z), (Bin::And, all), (Bin::Or, z), (Bin::Or, all)] {
                    let r = k.m.bin(k.b, op, v, mask);
                    k.store(r);
                    let r = k.m.bin(k.b, op, mask, v);
                    k.store(r);
                }
            }
            x
        });
        let s = stored(&m);
        for (n, &v) in s.iter().enumerate() {
            let k = match n % 8 {
                0 | 1 => Some(0),
                6 | 7 => Some(u64::from(u32::MAX)),
                _ => None,
            };
            assert_eq!(m.int_k(v).map(|k| k.1), k, "store {n}");
        }
        assert!(s[2..6].iter().all(|&v| v == x));
        assert!(s[10..14].iter().all(|&v| v == s[10]));
    }

    #[test]
    fn a_host_of_32_lanes_bounds_the_lane_at_31() {
        for (lanes, known) in [(Some(32), 3), (Some(64), 0), (None, 0)] {
            let before = lower::TEST_HOST_WAVE32.replace(lanes.map(|l| l == 32));
            let mut k = kit();
            let i32t = k.m.int(32);
            let lane = k.op("waveGetLaneIndex", i32t, 111, &[]);
            for (p, n) in [
                (pred::IULT, 32),
                (pred::IUGE, 32),
                (pred::EQ, 32),
                (pred::IULT, 31),
                (pred::IUGE, 31),
                (pred::EQ, 31),
                (pred::IULE, 31),
            ] {
                let n = k.m.i32(n);
                let c = k.m.cmp(k.b, p, lane, n);
                k.store(c);
            }
            k.m.terminate(k.b, Term::Ret);
            k.m.optimise(ALL);
            lower::TEST_HOST_WAVE32.set(before);
            let s = stored(&k.m);
            let constants: Vec<_> = s.iter().map(|&v| k.m.int_k(v).map(|k| k.1)).collect();
            let expect: &[Option<u64>] = if known > 0 {
                &[Some(1), Some(0), Some(0), None, None, None, None]
            } else {
                &[None; 7]
            };
            assert_eq!(constants, expect, "{lanes:?} lanes");
            k.m.write();
        }
    }

    #[test]
    fn cached_dominator_tree_matches_uncached_bit_for_bit() {
        let make = |negate_branch: bool| {
            let Kit { mut m, b, reads, writes } = kit();
            let si32 = m.int(32);
            let zero = m.i32(0);
            let one = m.i32(1);
            let two = m.i32(2);
            let r = m.call(b, reads, vec![zero, one]);
            let x = m.bin(b, Bin::Add, r, one);
            let y = m.bin(b, Bin::Add, r, one);
            let raw_cmp = m.cmp(b, pred::NE, x, y);
            let cond = if negate_branch {
                let k_true = m.bool(true);
                m.bin(b, Bin::Xor, raw_cmp, k_true)
            } else {
                raw_cmp
            };
            let t_blk = m.new_block();
            let f_blk = m.new_block();
            let join = m.new_block();
            m.terminate(b, Term::CondBr(cond, t_blk, f_blk));
            let vt = m.bin(t_blk, Bin::Add, x, two);
            m.terminate(t_blk, Term::Br(join));
            let vf = m.bin(f_blk, Bin::Add, y, two);
            m.terminate(f_blk, Term::Br(join));
            let p = m.phi(join, si32);
            m.set_phi(p, vec![(vt, t_blk), (vf, f_blk)]);
            let out = m.bin(join, Bin::Add, p, one);
            m.call(join, writes, vec![out, zero]);
            m.terminate(join, Term::Ret);
            m
        };

        for negate in [false, true] {
            let mut cached = make(negate);
            let mut uncached = make(negate);
            cached.optimise_with_cache(ALL, true);
            uncached.optimise_with_cache(ALL, false);
            assert_eq!(cached.write(), uncached.write(), "negate={negate}");
        }
    }

    #[test]
    fn joins_of_sibling_blocks_reuse_keys_and_start_each_one_empty() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let ks: Vec<V> = (0..7).map(|n| k.m.i32(n)).collect();
        let reads: Vec<V> = (0..4).map(|n| k.m.call(k.b, k.reads, vec![ks[n], ks[n]])).collect();
        let c0 = k.m.cmp(k.b, pred::IULT, reads[0], reads[1]);
        let (p, q, j1, j2) = (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c0, p, q));
        let cp = k.m.cmp(p, pred::IULT, reads[1], reads[2]);
        k.m.terminate(p, Term::CondBr(cp, j1, j2));
        let cq = k.m.cmp(q, pred::IULT, reads[2], reads[3]);
        k.m.terminate(q, Term::CondBr(cq, j1, j2));
        let mut joins = Vec::new();
        for (j, (x, y, z, w)) in [
            (j1, (reads[0], reads[1], reads[2], reads[3])),
            (j2, (reads[3], reads[2], reads[1], reads[0])),
        ] {
            let ab = [k.m.phi(j, i32t), k.m.phi(j, i32t)];
            let cd = [k.m.phi(j, i32t), k.m.phi(j, i32t)];
            for &phi in &ab {
                k.m.set_phi(phi, vec![(x, p), (y, q)]);
            }
            for &phi in &cd {
                k.m.set_phi(phi, vec![(z, p), (w, q)]);
            }
            k.m.call(j, k.writes, ab.to_vec());
            k.m.call(j, k.writes, cd.to_vec());
            k.m.terminate(j, Term::Ret);
            joins.push((j, ab, cd));
        }
        let effects = k.m.effects();
        let tree = k.m.dominator_tree();
        assert_eq!(tree.children[k.b].iter().filter(|c| [j1, j2].contains(c)).count(), 2);
        joins.sort_by_key(|&(j, ..)| tree.order.iter().position(|&o| o == j));

        assert!(k.m.merge(REUSE, &effects, &tree));
        let id = |v: V| match v {
            V::Inst(i) => i,
            _ => panic!("expected a phi"),
        };
        let left: Vec<_> = joins.iter().map(|&(j, ..)| k.m.blocks[j].phis.clone()).collect();
        let want: Vec<_> = joins.iter().map(|&(_, [a, _], [c, _])| vec![id(a), id(c)]).collect();
        assert_eq!(left, want, "phis left in the blocks walked first and second");
        for &(j, [a, _], [c, _]) in &joins {
            let stored: Vec<Vec<V>> = k.m.blocks[j]
                .body
                .iter()
                .filter_map(|&i| match &k.m.insts[i as usize].op {
                    Op::Call(g, args) if k.m.funcs[*g as usize].name.contains("Store") => Some(args.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(stored, [[a, a], [c, c]], "block {j}");
        }
        k.m.write();
    }

    #[test]
    fn a_branch_gone_one_way_leaves_facts_to_the_next_rounds_tree() {
        let mut k = kit();
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let yes = k.m.bool(true);
        let (a, dead, b, e, b_then, b_else) = (
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
            k.m.new_block(),
        );
        k.m.terminate(k.b, Term::CondBr(yes, a, dead));
        k.m.terminate(dead, Term::Br(b));
        let c = k.m.cmp(a, pred::IULT, x, y);
        k.m.terminate(a, Term::CondBr(c, b, e));
        k.m.call(e, k.writes, vec![x, k0]);
        k.m.terminate(e, Term::Ret);
        k.m.terminate(b, Term::CondBr(c, b_then, b_else));
        k.m.call(b_then, k.writes, vec![x, k1]);
        k.m.terminate(b_then, Term::Ret);
        k.m.call(b_else, k.writes, vec![y, k2]);
        k.m.terminate(b_else, Term::Ret);
        assert_eq!(k.m.dominator_tree().preds[b].len(), 2);

        k.m.optimise(FOLD | FACTS);
        let reached = k.m.reached();
        assert!(!reached[dead]);
        assert!(!reached[b_else], "c holds in b once b has one way in");
        assert!(reached[e]);
        k.m.write();
    }

    #[test]
    fn a_cfg_simplification_leaves_facts_to_the_next_rounds_tree() {
        let mut k = kit();
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let c = k.m.cmp(k.b, pred::IULT, x, y);
        let (tramp, b, e, b_then, b_else) =
            (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, tramp, e));
        k.m.terminate(tramp, Term::Br(b));
        k.m.terminate(b, Term::CondBr(c, b_then, b_else));
        k.m.call(e, k.writes, vec![x, k0]);
        k.m.terminate(e, Term::Ret);
        k.m.call(b_then, k.writes, vec![x, k1]);
        k.m.terminate(b_then, Term::Ret);
        k.m.call(b_else, k.writes, vec![y, k2]);
        k.m.terminate(b_else, Term::Ret);
        k.m.optimise(FOLD | FACTS);
        let reached = k.m.reached();
        assert!(!reached[b_else], "c holds in b once entry is its only way in");
        k.m.write();
    }

    struct RawFns {
        load: V,
        ann: V,
        create: V,
        props: V,
        i32t: Ty,
    }

    fn dx_fn(m: &mut Module, name: &str, attr: Attr, ret: Ty, params: &[Ty]) -> V {
        let fty = m.func_ty(ret, params.to_vec());
        m.ptr(fty);
        m.function(&format!("dx.op.{name}"), fty, Some(attr), false)
    }

    fn raw_fns(m: &mut Module) -> RawFns {
        let i32t = m.int(32);
        let i1t = m.int(1);
        let i8t = m.int(8);
        let res = m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t; 2]);
        let (eleven, zero) = (m.i32(11), m.i32(0));
        let props = m.aggregate(props_ty, &[eleven, zero]);
        let create = dx_fn(m, "createHandleFromHeap", Attr::ReadNone, i32t, &[i32t, i32t, i1t, i1t]);
        let ann = dx_fn(m, "annotateHandle", Attr::ReadNone, i32t, &[i32t, i32t, props_ty]);
        let load = dx_fn(
            m,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            res,
            &[i32t, i32t, i32t, i32t, i8t, i32t],
        );
        RawFns { load, ann, create, props, i32t }
    }

    fn raw_srv_handle(m: &mut Module, f: &RawFns, b: usize) -> V {
        let (op_c, op_a) = (m.i32(218), m.i32(216));
        let (z, no) = (m.i32(0), m.bool(false));
        let h = m.call(b, f.create, vec![op_c, z, no, no]);
        m.call(b, f.ann, vec![op_a, h, f.props])
    }

    fn raw_load(m: &mut Module, f: &RawFns, b: usize, handle: V, at: V) -> V {
        let (op, u, mask, align) = (m.i32(139), m.undef(f.i32t), m.i8(1), m.i32(4));
        m.call(b, f.load, vec![op, handle, at, u, mask, align])
    }

    fn raw_load_count(m: &Module, b: usize, load: V) -> usize {
        m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Call(f, _) if V::Func(f) == load))
            .count()
    }

    #[test]
    fn scheduling_never_prolongs_an_input_to_delay_a_result() {
        for shared in [true, false] {
            let mut k = kit();
            let c = k.m.i32(1);
            let base = k.m.call(k.b, k.reads, vec![c, c]);
            let value = k.m.bin(k.b, Bin::Add, base, c);
            for _ in 0..8 {
                k.m.call(k.b, k.reads, vec![c, c]);
            }
            k.m.bin(k.b, Bin::Xor, value, if shared { base } else { c });
            k.m.shorten_integer_lifetimes();
            let at = if shared { 9 } else { 1 };
            assert_eq!(V::Inst(k.m.blocks[k.b].body[at]), value);
        }
    }

    #[test]
    fn dom_loads_reuses_dominated_raw_srv_reads_without_a_write_between() {
        let mut k = kit();
        let f = raw_fns(&mut k.m);
        let h = raw_srv_handle(&mut k.m, &f, k.b);
        let at = k.m.i32(16);
        let load1 = raw_load(&mut k.m, &f, k.b, h, at);
        assert!(matches!(load1, V::Inst(_)));
        let c = k.m.cmp(k.b, pred::EQ, at, at);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, other));
        let load2 = raw_load(&mut k.m, &f, then, h, at);
        let load3 = raw_load(&mut k.m, &f, other, h, at);
        let load4 = raw_load(&mut k.m, &f, join, h, at);
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        k.m.optimise(DOM_LOADS);
        assert_eq!(raw_load_count(&k.m, 0, f.load), 1, "entry read stays");
        for b in [then, other, join] {
            assert_eq!(raw_load_count(&k.m, b, f.load), 0, "block {b} reuses the entry read");
        }
        let V::Inst(i1) = load1 else { unreachable!() };
        for v in [load2, load3, load4] {
            assert!(matches!(v, V::Inst(_)));
        }
        assert!(k.m.blocks[0].body.contains(&i1));
        k.m.write();
    }

    #[test]
    fn dom_loads_does_not_reuse_across_a_write() {
        let mut k = kit();
        let f = raw_fns(&mut k.m);
        let h = raw_srv_handle(&mut k.m, &f, k.b);
        let at = k.m.i32(16);
        let load1 = raw_load(&mut k.m, &f, k.b, h, at);
        let c = k.m.cmp(k.b, pred::EQ, at, at);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, other));
        let zero = k.m.i32(0);
        k.m.call(then, k.writes, vec![zero, zero]);
        let _load2 = raw_load(&mut k.m, &f, then, h, at);
        let _load3 = raw_load(&mut k.m, &f, other, h, at);
        let _load4 = raw_load(&mut k.m, &f, join, h, at);
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        k.m.optimise(DOM_LOADS);
        assert_eq!(raw_load_count(&k.m, 0, f.load), 1);
        assert_eq!(raw_load_count(&k.m, then, f.load), 1, "after a store the read is not reused");
        assert_eq!(raw_load_count(&k.m, other, f.load), 0, "the other arm reuses the entry read");
        assert_eq!(raw_load_count(&k.m, join, f.load), 1, "a write on one path cuts the join");
        let V::Inst(i1) = load1 else { unreachable!() };
        assert!(k.m.blocks[0].body.contains(&i1));
        k.m.write();
    }

    #[test]
    fn dom_loads_matches_annotations_of_one_source_handle() {
        let mut k = kit();
        let f = raw_fns(&mut k.m);
        let (op_c, op_a) = (k.m.i32(218), k.m.i32(216));
        let (z, no) = (k.m.i32(0), k.m.bool(false));
        let src = k.m.call(k.b, f.create, vec![op_c, z, no, no]);
        let h1 = k.m.call(k.b, f.ann, vec![op_a, src, f.props]);
        let at = k.m.i32(16);
        let _ = raw_load(&mut k.m, &f, k.b, h1, at);
        let c = k.m.cmp(k.b, pred::EQ, at, at);
        let (then, join) = (k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(c, then, join));
        let h2 = k.m.call(then, f.ann, vec![op_a, src, f.props]);
        let _ = raw_load(&mut k.m, &f, then, h2, at);
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(join, Term::Ret);
        k.m.optimise(DOM_LOADS);
        assert_eq!(raw_load_count(&k.m, then, f.load), 0);
        k.m.write();
    }

    #[test]
    fn cbuf_rows_fuses_rows_and_folds_dword_index() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let cb = dx_fn(&mut k.m, "cbufferLoadLegacy.i32", Attr::ReadOnly, i32t, &[i32t, i32t, i32t]);
        let (op, two, three, four, twelve) = (
            k.m.i32(59),
            k.m.i32(2),
            k.m.i32(3),
            k.m.i32(4),
            k.m.i32(12),
        );
        let eight = k.m.i32(8);
        let h = k.m.i32(0);
        let zero = k.m.i32(0);
        let x = k.m.call(k.b, k.reads, vec![zero, zero]);
        let term = k.m.bin(k.b, Bin::Shl, x, four);
        let a1 = k.m.bin(k.b, Bin::Add, term, eight);
        let row1 = k.m.bin(k.b, Bin::LShr, a1, four);
        let cb1 = k.m.call(k.b, cb, vec![op, h, row1]);
        let shr1 = k.m.bin(k.b, Bin::LShr, a1, two);
        let comp1 = k.m.bin(k.b, Bin::And, shr1, three);
        let a2 = k.m.bin(k.b, Bin::Add, term, twelve);
        let row2 = k.m.bin(k.b, Bin::LShr, a2, four);
        let cb2 = k.m.call(k.b, cb, vec![op, h, row2]);
        let shr2 = k.m.bin(k.b, Bin::LShr, a2, two);
        let comp2 = k.m.bin(k.b, Bin::And, shr2, three);
        let a3 = k.m.bin(k.b, Bin::Add, x, eight);
        let row3 = k.m.bin(k.b, Bin::LShr, a3, four);
        let cb3 = k.m.call(k.b, cb, vec![op, h, row3]);
        let shr3 = k.m.bin(k.b, Bin::LShr, a3, two);
        let comp3 = k.m.bin(k.b, Bin::And, shr3, three);
        let store = k.m.call(k.b, k.writes, vec![comp1, comp2]);
        let V::Inst(store_id) = store else { unreachable!() };
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(CBUF_ROWS);
        let calls = |b: usize| {
            k.m.blocks[b]
                .body
                .iter()
                .filter(|&&i| matches!(k.m.insts[i as usize].op, Op::Call(f, _) if V::Func(f) == cb))
                .count()
        };
        assert_eq!(calls(0), 2, "cb1 and cb3 stay; cb2 is cb1");
        let V::Inst(cb1_id) = cb1 else { unreachable!() };
        let V::Inst(cb2_id) = cb2 else { unreachable!() };
        let V::Inst(cb3_id) = cb3 else { unreachable!() };
        let V::Inst(comp3_id) = comp3 else { unreachable!() };
        assert!(k.m.blocks[0].body.contains(&cb1_id));
        assert!(!k.m.blocks[0].body.contains(&cb2_id));
        assert!(k.m.blocks[0].body.contains(&cb3_id));
        assert!(k.m.blocks[0].body.contains(&comp3_id));
        let Op::Call(_, args) = &k.m.insts[store_id as usize].op else { unreachable!() };
        assert_eq!(k.m.int_k(args[0]), Some((32, 2)));
        assert_eq!(k.m.int_k(args[1]), Some((32, 3)));
        k.m.write();
    }

    #[test]
    fn cbuf_rows_reuses_a_row_across_a_dominated_block_only() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let cb = dx_fn(&mut k.m, "cbufferLoadLegacy.i32", Attr::ReadOnly, i32t, &[i32t, i32t, i32t]);
        let (op, four, eight, twelve) = (k.m.i32(59), k.m.i32(4), k.m.i32(8), k.m.i32(12));
        let zero = k.m.i32(0);
        let h = k.m.i32(0);
        let x = k.m.call(k.b, k.reads, vec![zero, zero]);
        let term = k.m.bin(k.b, Bin::Shl, x, four);
        let cond = k.m.cmp(k.b, pred::EQ, zero, zero);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(cond, then, other));
        let a1 = k.m.bin(then, Bin::Add, term, eight);
        let row1 = k.m.bin(then, Bin::LShr, a1, four);
        let cb1 = k.m.call(then, cb, vec![op, h, row1]);
        let a2 = k.m.bin(other, Bin::Add, term, twelve);
        let row2 = k.m.bin(other, Bin::LShr, a2, four);
        let cb2 = k.m.call(other, cb, vec![op, h, row2]);
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));
        let a3 = k.m.bin(join, Bin::Add, term, twelve);
        let row3 = k.m.bin(join, Bin::LShr, a3, four);
        let cb3 = k.m.call(join, cb, vec![op, h, row3]);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(CBUF_ROWS);
        let present = |b: usize, id: u32| k.m.blocks[b].body.contains(&id);
        let (V::Inst(i1), V::Inst(i2), V::Inst(i3)) = (cb1, cb2, cb3) else { unreachable!() };
        assert!(present(then, i1));
        assert!(present(other, i2), "sibling arms do not dominate each other");
        assert!(present(join, i3), "neither arm dominates the join");
        k.m.write();
    }

    #[test]
    fn cbuf_rows_reuses_a_row_from_a_dominating_block() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let cb = dx_fn(&mut k.m, "cbufferLoadLegacy.i32", Attr::ReadOnly, i32t, &[i32t, i32t, i32t]);
        let (op, four, eight, twelve) = (k.m.i32(59), k.m.i32(4), k.m.i32(8), k.m.i32(12));
        let zero = k.m.i32(0);
        let h = k.m.i32(0);
        let x = k.m.call(k.b, k.reads, vec![zero, zero]);
        let term = k.m.bin(k.b, Bin::Shl, x, four);
        let a1 = k.m.bin(k.b, Bin::Add, term, eight);
        let row1 = k.m.bin(k.b, Bin::LShr, a1, four);
        let cb1 = k.m.call(k.b, cb, vec![op, h, row1]);
        let then = k.m.new_block();
        k.m.terminate(k.b, Term::Br(then));
        let a2 = k.m.bin(then, Bin::Add, term, twelve);
        let row2 = k.m.bin(then, Bin::LShr, a2, four);
        let cb2 = k.m.call(then, cb, vec![op, h, row2]);
        k.m.terminate(then, Term::Ret);
        k.m.optimise(CBUF_ROWS);
        let (V::Inst(i1), V::Inst(i2)) = (cb1, cb2) else { unreachable!() };
        assert!(k.m.blocks[0].body.contains(&i1));
        assert!(!k.m.blocks[then].body.contains(&i2), "dominated block reuses the row read");
        k.m.write();
    }

    #[test]
    fn barriers_deduplicate_back_to_back_and_narrow_uav_fences() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let void = k.m.void();
        let barrier = dx_fn(&mut k.m, "barrier", Attr::NoDuplicate, void, &[i32t, i32t]);
        let (op, nine, eleven, one) = (k.m.i32(80), k.m.i32(9), k.m.i32(11), k.m.i32(1));
        let zero = k.m.i32(0);
        k.m.call(k.b, barrier, vec![op, nine]);
        let pure = k.m.bin(k.b, Bin::Add, one, one);
        k.m.call(k.b, barrier, vec![op, eleven]);
        k.m.call(k.b, k.reads, vec![pure, pure]);
        k.m.call(k.b, barrier, vec![op, eleven]);
        k.m.call(k.b, k.writes, vec![zero, zero]);
        k.m.call(k.b, barrier, vec![op, eleven]);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(BARRIERS);
        let modes = |b: usize| -> Vec<u32> {
            k.m.blocks[b]
                .body
                .iter()
                .filter_map(|&i| match &k.m.insts[i as usize].op {
                    Op::Call(f, args)
                        if k.m.funcs[*f as usize].name == "dx.op.barrier" =>
                    {
                        args.get(1).and_then(|&v| k.m.int_k(v)).map(|(_, m)| m as u32)
                    }
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            modes(0),
            vec![9, 9, 11],
            "the adjacent pair merged; reads and stores break the rest; fences before the store narrow"
        );
        k.m.write();
    }

    #[test]
    fn barriers_narrow_fences_before_any_uav_write_and_keep_loop_fences() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let void = k.m.void();
        let barrier = dx_fn(&mut k.m, "barrier", Attr::NoDuplicate, void, &[i32t, i32t]);
        let (op, eleven) = (k.m.i32(80), k.m.i32(11));
        let zero = k.m.i32(0);
        k.m.call(k.b, barrier, vec![op, eleven]);
        k.m.call(k.b, k.writes, vec![zero, zero]);
        k.m.call(k.b, barrier, vec![op, eleven]);
        let (head, body, exit) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::Br(head));
        k.m.call(head, barrier, vec![op, eleven]);
        let cond = k.m.cmp(head, pred::EQ, zero, zero);
        k.m.terminate(head, Term::CondBr(cond, body, exit));
        k.m.call(body, k.writes, vec![zero, zero]);
        k.m.terminate(body, Term::Br(head));
        k.m.terminate(exit, Term::Ret);
        k.m.optimise(BARRIERS);
        let modes = |b: usize| -> Vec<u32> {
            k.m.blocks[b]
                .body
                .iter()
                .filter_map(|&i| match &k.m.insts[i as usize].op {
                    Op::Call(f, args)
                        if k.m.funcs[*f as usize].name == "dx.op.barrier" =>
                    {
                        args.get(1).and_then(|&v| k.m.int_k(v)).map(|(_, m)| m as u32)
                    }
                    _ => None,
                })
                .collect()
        };
        assert_eq!(modes(0)[0], 9, "before any UAV write the UAV fence is dropped");
        assert_eq!(modes(0)[1], 11, "after a UAV write the fence stays");
        assert_eq!(modes(head), vec![11], "a write on the loop back edge keeps the header fence");
        k.m.write();
    }

    impl V {
        fn inst(self) -> usize {
            match self {
                V::Inst(i) => i as usize,
                _ => panic!("an instruction: {self:?}"),
            }
        }
    }
}
