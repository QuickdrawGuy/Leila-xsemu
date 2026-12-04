use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::super::shader::{SLOT_TLAS_BASE, SLOT_TLAS_MAX, rq_op};
use super::{Bin, Fields, Inst, Lower, Operand, Parts, Reg, Site, Stop, Term, V, Val, Why, pred};
use crate::ir::{EXEC, Program, Value};
use crate::native::{HwStage, RootType};
use crate::structure::{Atom, Bool, LaneExit};

pub(super) mod ray_flag {
    pub const NONE: u32 = 0x00;
    pub const FORCE_OPAQUE: u32 = 0x01;
    pub const FORCE_NON_OPAQUE: u32 = 0x02;
    pub const ACCEPT_FIRST_HIT_AND_END_SEARCH: u32 = 0x04;
    pub const CULL_BACK_FACING_TRIANGLES: u32 = 0x10;
    pub const CULL_FRONT_FACING_TRIANGLES: u32 = 0x20;
    pub const CULL_OPAQUE: u32 = 0x40;
    pub const CULL_NON_OPAQUE: u32 = 0x80;
}

fn why_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_HW_RT_WHY").is_some_and(|v| v != "0"))
}

#[derive(Debug, Clone, Copy)]
pub(super) enum TMin {
    Zero,
    Value(Value),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum InstanceMask {
    Const(u8),
    Value(Value),
    ValueShr24(Value),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum TlasSource {
    RootTable {
        tlas_slot: u8,
    },
    Heap {
        const_off: u32,
        dynamic: Option<Value>,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) enum PreboundLane {
    Const(bool),
    CandFrontFace,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum LiveOutKind {
    CommittedRayT,
    CommittedHitSentinel,
    CommittedBaryU,
    CommittedBaryV,
    CommittedFrontFace,
    IterOverflowZero,
    DeadZero,
    Accumulator(usize),
}

#[derive(Debug, Clone)]
pub(super) struct Accumulator {
    pub header_phi: Value,
    pub in_loop_vals: Vec<Value>,
    pub next_val: Value,
    pub out_vals: Vec<Value>,
    pub min_t: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Callback {
    pub kind: CallbackKind,
    pub cand_t: Value,
    pub cand_inv_d: Option<Value>,
    pub cand_u: Option<Value>,
    pub cand_v: Option<Value>,
    pub cand_ff: Option<Value>,
    pub cand_tris: Vec<Value>,
    pub cand_insts: Vec<Value>,
    pub cand_flags: Vec<Value>,
    pub committed_t_old: Value,
    pub committed_tri_old: Option<Value>,
    pub committed_inst_old: Option<Value>,
    pub committed_u_old: Option<Value>,
    pub committed_v_old: Option<Value>,
    pub committed_ff_old: Option<Value>,
    pub commit_decision: CommitDecision,
    pub abort_on_commit: bool,
    pub prebound_lanes: Vec<(Value, PreboundLane)>,
    pub prebound_mask_phis: Vec<Value>,
    pub dead_old_dsts: Vec<Value>,
    pub forwarded_in_loop_vals: Vec<(Value, Value)>,
}

#[derive(Debug, Clone)]
pub(super) enum CallbackKind {
    Blocks {
        blocks: Vec<usize>,
        merge_block: usize,
    },
    Inline {
        block: usize,
        start: usize,
        end: usize,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) enum CommitDecision {
    Always,
    Never,
    Mask { mask_val: Value, invert: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttrSource {
    Single(usize),
    Merged(usize),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AttrLoad {
    pub source: AttrSource,
    pub candidate: bool,
    pub kind: AttrKind,
}

#[derive(Debug, Clone)]
pub(super) struct MergedQuery {
    pub merge_block: usize,
    pub queries: Vec<usize>,
    pub pred_query: Vec<Option<usize>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttrKind {
    InstanceId,
    InstanceContribution,
    InstanceIndex,
    GeometryIndexShl8,
    PrimitiveIndex,
    ObjToWorldRow(u8),
    ConstU32(u32),
    SynthTriVertex(u8),
}

#[derive(Debug, Clone)]
pub(super) struct Query {
    pub header: usize,
    pub latch: usize,
    pub exit: usize,
    pub loop_blocks: HashSet<usize>,
    pub entry_preds: Vec<usize>,
    pub tlas: TlasSource,
    pub origin_vals: [Value; 3],
    pub dir_vals: [Value; 3],
    pub tmax_val: Value,
    pub active_mask: Option<Value>,
    pub tmin: TMin,
    pub instance_mask: InstanceMask,
    pub const_ray_flags: u32,
    pub dyn_ray_flags: Option<Value>,
    pub callback: Option<Callback>,
    pub accumulators: Vec<Accumulator>,
    pub live_outs: Vec<(Value, LiveOutKind, Option<Value>)>,
}

#[derive(Default)]
pub(super) struct Plan {
    pub query_list: Vec<Query>,
    pub by_header: HashMap<usize, usize>,
    pub skipped_blocks: HashSet<usize>,
    pub callback_blocks: HashSet<usize>,
    pub dead_sites: HashMap<Site, u32>,
    pub attr_loads: HashMap<Site, AttrLoad>,
    pub merged_queries: Vec<MergedQuery>,
    pub merged_by_block: HashMap<usize, Vec<usize>>,
    pub tlas_bindings: Vec<(u8, u8, u32)>,
    pub found: [u16; 2],
    pub lifted: [u16; 2],
    pub first_skip: Option<String>,
}

pub(super) fn lowering_refused(e: &crate::ShaderError) -> String {
    let mut s = format!("lowering: {e}");
    s.truncate(96);
    s
}

impl Plan {
    pub(super) fn is_active(&self) -> bool {
        !self.query_list.is_empty()
    }

    pub(super) fn counts(&self) -> super::super::RayQueries {
        super::super::RayQueries {
            tlas_srvs: Vec::new(),
            found: self.found,
            lifted: self.lifted,
            why: self.first_skip.clone(),
        }
    }

    fn skipped(&mut self, tag: &str, reason: &str) {
        if self.first_skip.is_none() {
            let mut s = format!("{tag}: {reason}");
            s.truncate(96);
            self.first_skip = Some(s);
        }
    }

    pub(super) fn is_eliminated(&self, b: usize, i: usize) -> bool {
        if self.dead_sites.contains_key(&(b, i)) || self.attr_loads.contains_key(&(b, i)) {
            return true;
        }
        if self.by_header.contains_key(&b) {
            return true;
        }
        self.skipped_blocks.contains(&b) && !self.callback_blocks.contains(&b)
    }
}

struct IrIndex<'a> {
    p: &'a Program,
    def_inst: HashMap<Value, Site>,
    def_phi: HashMap<Value, (usize, usize)>,
    def_block: HashMap<Value, usize>,
    inst_uses: HashMap<Value, Vec<Site>>,
    phi_uses: HashMap<Value, Vec<(usize, usize)>>,
    rpo: Vec<usize>,
    idom: Vec<usize>,
}

impl<'a> IrIndex<'a> {
    fn build(p: &'a Program) -> Self {
        let mut def_inst = HashMap::new();
        let mut def_phi = HashMap::new();
        let mut def_block = HashMap::new();
        let mut inst_uses: HashMap<Value, Vec<Site>> = HashMap::new();
        let mut phi_uses: HashMap<Value, Vec<(usize, usize)>> = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (pi, phi) in block.phis.iter().enumerate() {
                def_phi.insert(phi.value, (b, pi));
                def_block.insert(phi.value, b);
                for &arg in &phi.args {
                    phi_uses.entry(arg).or_default().push((b, pi));
                }
            }
            for (ii, inst) in block.insts.iter().enumerate() {
                for &(_, w) in &inst.writes {
                    def_inst.insert(w, (b, ii));
                    def_block.insert(w, b);
                }
                for &(_, r) in &inst.reads {
                    inst_uses.entry(r).or_default().push((b, ii));
                }
            }
        }
        let order = crate::ir::reverse_postorder(&p.blocks);
        let mut rpo = vec![usize::MAX; p.blocks.len()];
        for (idx, &b) in order.iter().enumerate() {
            rpo[b] = idx;
        }
        let idom = crate::ir::idoms(&p.blocks, &order, &rpo);
        Self {
            p,
            def_inst,
            def_phi,
            def_block,
            inst_uses,
            phi_uses,
            rpo,
            idom,
        }
    }

    fn dominates(&self, a: usize, mut b: usize) -> bool {
        if self.rpo.get(a).copied().unwrap_or(usize::MAX) == usize::MAX
            || self.rpo.get(b).copied().unwrap_or(usize::MAX) == usize::MAX
        {
            return false;
        }
        while b != a {
            let next = self.idom[b];
            if next == b || next == usize::MAX {
                return false;
            }
            b = next;
        }
        true
    }

    fn inst(&self, site: Site) -> &'a Inst {
        &self.p.blocks[site.0].insts[site.1]
    }

    fn natural_loop(&self, h: usize) -> Option<HashSet<usize>> {
        let mut back_edges = Vec::new();
        for &pred in &self.p.blocks[h].preds {
            if self.dominates(h, pred) {
                back_edges.push(pred);
            }
        }
        if back_edges.is_empty() {
            return None;
        }
        let mut body = HashSet::new();
        body.insert(h);
        let mut work = Vec::new();
        for u in back_edges {
            if body.insert(u) {
                work.push(u);
            }
        }
        while let Some(b) = work.pop() {
            for &pred in &self.p.blocks[b].preds {
                if body.insert(pred) {
                    work.push(pred);
                }
            }
        }
        Some(body)
    }

    fn innermost_loop_containing(&self, target_block: usize) -> Option<(usize, HashSet<usize>)> {
        let mut best: Option<(usize, HashSet<usize>)> = None;
        for h in 0..self.p.blocks.len() {
            if !self.dominates(h, target_block) {
                continue;
            }
            if let Some(body) = self.natural_loop(h)
                && body.contains(&target_block)
            {
                let better = best
                    .as_ref()
                    .is_none_or(|(_, prev)| body.len() < prev.len());
                if better {
                    best = Some((h, body));
                }
            }
        }
        best
    }

    fn strip_mov(&self, mut v: Value) -> Value {
        for _ in 0..16 {
            let Some(&site) = self.def_inst.get(&v) else {
                break;
            };
            let inst = self.inst(site);
            let next = match (inst.name(), &inst.fields) {
                ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                    read_op(inst, &val.src[0])
                }
                ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                    read_op(inst, &src[0])
                }
                _ => None,
            };
            match next {
                Some(n) if n != v => v = n,
                _ => break,
            }
        }
        v
    }

    fn const_val(&self, v: Value) -> Option<u32> {
        let v = self.strip_mov(v);
        let site = *self.def_inst.get(&v)?;
        let inst = self.inst(site);
        match (inst.name(), &inst.fields) {
            ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => const_u32(&val.src[0]),
            ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => const_u32(&src[0]),
            ("s_movk_i32", Fields::Sop { imm: Some(imm), .. }) => Some((*imm as i16 as i32) as u32),
            ("s_brev_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                const_u32(&src[0]).map(u32::reverse_bits)
            }
            _ => None,
        }
    }

    fn trace_to_header_phi(&self, start: Value, header: usize, loop_blocks: &HashSet<usize>) -> Option<Value> {
        let mut visited = HashSet::new();
        let mut work = vec![start];
        while let Some(v) = work.pop() {
            if !visited.insert(v) || visited.len() > 64 {
                continue;
            }
            if let Some(&(b, pi)) = self.def_phi.get(&v) {
                if b == header {
                    return Some(v);
                }
                if loop_blocks.contains(&b) {
                    let blk = &self.p.blocks[b];
                    let phi = &blk.phis[pi];
                    for (&pred, &arg) in blk.preds.iter().zip(&phi.args) {
                        if self.rpo[pred] < self.rpo[b] {
                            work.push(arg);
                        }
                    }
                }
                continue;
            }
            let Some(&site) = self.def_inst.get(&v) else {
                continue;
            };
            if !loop_blocks.contains(&site.0) {
                continue;
            }
            let inst = self.inst(site);
            match (inst.name(), &inst.fields) {
                ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                    if let Some(a) = read_op(inst, &val.src[0]) {
                        work.push(a);
                    }
                }
                ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                    if let Some(a) = read_op(inst, &src[0]) {
                        work.push(a);
                    }
                }
                ("v_cndmask_b32", Fields::Valu(val)) if val.src.len() >= 2 => {
                    if let Some(b) = read_op(inst, &val.src[1]) {
                        work.push(b);
                    }
                    if let Some(a) = read_op(inst, &val.src[0]) {
                        work.push(a);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn trace_ray_input(&self, v: Value, header: usize, loop_blocks: &HashSet<usize>) -> Option<(Value, bool)> {
        if let Some(hp) = self.trace_to_header_phi(v, header, loop_blocks) {
            return Some((hp, true));
        }
        let s = self.strip_mov(v);
        if !self.def_block.get(&s).is_some_and(|b| loop_blocks.contains(b)) {
            return Some((s, false));
        }
        None
    }

    fn header_phi_entry_val(&self, phi_val: Value, loop_blocks: &HashSet<usize>) -> Option<Value> {
        let &(b, pi) = self.def_phi.get(&phi_val)?;
        let block = &self.p.blocks[b];
        let phi = &block.phis[pi];
        let mut entry = None;
        for (&pred, &arg) in block.preds.iter().zip(&phi.args) {
            if !loop_blocks.contains(&pred) {
                match entry {
                    None => entry = Some(arg),
                    Some(prev) if prev == arg => {}
                    Some(_) => return Some(phi_val),
                }
            }
        }
        entry
    }
}

fn const_u32(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Literal(k) => Some(k),
        Operand::Const(c @ 128..=192) => Some(u32::from(c - 128)),
        Operand::Const(c @ 193..=208) => Some((-(i32::from(c - 192))) as u32),
        Operand::Const(240) => Some(0.5f32.to_bits()),
        Operand::Const(241) => Some((-0.5f32).to_bits()),
        Operand::Const(242) => Some(1.0f32.to_bits()),
        Operand::Const(243) => Some((-1.0f32).to_bits()),
        Operand::Const(244) => Some(2.0f32.to_bits()),
        Operand::Const(245) => Some((-2.0f32).to_bits()),
        Operand::Const(246) => Some(4.0f32.to_bits()),
        Operand::Const(247) => Some((-4.0f32).to_bits()),
        Operand::Scalar { code, .. } if code == crate::gfx10::NULL => Some(0),
        _ => None,
    }
}

fn read_op_word(inst: &Inst, op: &Operand, word: u8) -> Option<Value> {
    match *op {
        Operand::Scalar { code, .. } if code != crate::gfx10::NULL => {
            inst.read(Reg::S(code + word))
        }
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg + u16::from(word))),
        _ => None,
    }
}

fn read_op(inst: &Inst, op: &Operand) -> Option<Value> {
    read_op_word(inst, op, 0)
}

fn primary_write(inst: &Inst) -> Option<Value> {
    match &inst.fields {
        Fields::Valu(v) => match v.dst {
            Some(Operand::Vector { reg, .. }) => inst.write(Reg::V(reg)),
            Some(Operand::Scalar { code, .. }) if code != crate::gfx10::NULL => {
                inst.write(Reg::S(code))
            }
            _ => None,
        },
        Fields::Sop { dst, .. } => match dst {
            Some(Operand::Scalar { code, .. }) if *code != crate::gfx10::NULL => {
                inst.write(Reg::S(*code))
            }
            _ => None,
        },
        Fields::Flat { dst: Some(Operand::Vector { reg, .. }), .. } => inst.write(Reg::V(*reg)),
        _ => None,
    }
}

pub(super) fn analyze(parts: &Parts<'_>) -> Plan {
    let mut plan = Plan::default();
    if !super::super::hw_rt()
        || parts.native.stage != HwStage::Cs
        || parts.res.bvh.is_empty()
    {
        return plan;
    }

    let ir = IrIndex::build(parts.p);
    let why = why_enabled();

    let mut bvh64_sites: Vec<Site> = Vec::new();
    let mut bvh32_sites: Vec<Site> = Vec::new();
    for (b, block) in parts.p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            match inst.name() {
                "image_bvh64_intersect_ray" => bvh64_sites.push((b, i)),
                "image_bvh_intersect_ray" => bvh32_sites.push((b, i)),
                _ => {}
            }
        }
    }

    plan.found[0] = u16::try_from(bvh64_sites.len()).unwrap_or(u16::MAX);

    let mut candidates: Vec<LoopCandidate> = Vec::new();
    let mut claimed_blocks: HashSet<usize> = HashSet::new();
    for bvh_site in bvh64_sites {
        match analyze_bvh64_structure(parts, &ir, bvh_site, &claimed_blocks) {
            Ok(cand) => {
                claimed_blocks.extend(cand.loop_blocks.iter().copied());
                candidates.push(cand);
            }
            Err(reason) => {
                plan.skipped("bvh64", &reason);
                if why {
                    let off = parts.p.blocks[bvh_site.0].insts[bvh_site.1].machine.offset;
                    eprintln!(
                        "HWRT-SKIP bvh64 at B{}:{} ({off:#x}): {reason}",
                        bvh_site.0, bvh_site.1
                    );
                }
            }
        }
    }

    let mut bvh32_outer_candidates: Vec<(Site, usize, HashSet<usize>)> = Vec::new();
    let mut bvh32_other: Vec<Site> = Vec::new();
    for bvh_site in bvh32_sites {
        if let Some((h, body)) = ir.innermost_loop_containing(bvh_site.0) {
            let cnt = body
                .iter()
                .flat_map(|&b| parts.p.blocks[b].insts.iter())
                .filter(|i| i.name().starts_with("image_bvh"))
                .count();
            if cnt == 2 {
                bvh32_outer_candidates.push((bvh_site, h, body));
                continue;
            }
        }
        bvh32_other.push(bvh_site);
    }
    plan.found[1] = u16::try_from(bvh32_outer_candidates.len()).unwrap_or(u16::MAX);
    for (outer_bvh, outer_header, outer_blocks) in bvh32_outer_candidates {
        match analyze_bvh32_structure(
            parts,
            &ir,
            outer_bvh,
            outer_header,
            outer_blocks,
            &claimed_blocks,
        ) {
            Ok(cand) => {
                claimed_blocks.extend(cand.loop_blocks.iter().copied());
                candidates.push(cand);
            }
            Err(reason) => {
                plan.skipped("bvh32", &reason);
                if why {
                    let off = parts.p.blocks[outer_bvh.0].insts[outer_bvh.1].machine.offset;
                    eprintln!(
                        "HWRT-SKIP bvh32 at B{}:{} ({off:#x}): {reason}",
                        outer_bvh.0, outer_bvh.1
                    );
                }
            }
        }
    }
    for bvh_site in bvh32_other {
        if !claimed_blocks.contains(&bvh_site.0) {
            plan.found[1] = plan.found[1].saturating_add(1);
            plan.skipped("bvh32", "orphan inner/unpaired bvh32");
            if why {
                let off = parts.p.blocks[bvh_site.0].insts[bvh_site.1].machine.offset;
                eprintln!(
                    "HWRT-SKIP bvh32 at B{}:{} ({off:#x}): orphan inner/unpaired bvh32",
                    bvh_site.0, bvh_site.1
                );
            }
        }
    }

    if !super::super::hw_rt_lift() {
        plan.first_skip = Some("LEILA_HW_RT_LIFT=0: no loop lifted".to_owned());
        return plan;
    }

    let mut active: Vec<bool> = vec![true; candidates.len()];
    let mut final_results: Vec<Option<FinalizedCandidate>> = (0..candidates.len()).map(|_| None).collect();
    let mut skip_reasons: Vec<Option<String>> = vec![None; candidates.len()];

    loop {
        let mut dropped_any = false;
        for idx in 0..candidates.len() {
            if !active[idx] {
                continue;
            }
            let mut other_skipped: HashSet<usize> = HashSet::new();
            let mut other_dead_sites: HashSet<Site> = HashSet::new();
            let mut other_seeds: Vec<(Value, usize)> = Vec::new();
            let mut all_active_blocks: HashSet<usize> = HashSet::new();
            for (j, other) in candidates.iter().enumerate() {
                if active[j] {
                    all_active_blocks.extend(other.loop_blocks.iter().copied());
                }
            }
            for (j, other) in candidates.iter().enumerate() {
                if j == idx || !active[j] {
                    continue;
                }
                let cb_blocks: HashSet<usize> = match &other.tri_info.callback {
                    Some(cb) => match &cb.kind {
                        CallbackKind::Blocks { blocks, .. } => blocks.iter().copied().collect(),
                        CallbackKind::Inline { .. } => HashSet::new(),
                    },
                    None => HashSet::new(),
                };
                for &b in &other.loop_blocks {
                    if !cb_blocks.contains(&b) {
                        other_skipped.insert(b);
                    }
                }
                for &ds in &other.bvh32_preloop_dead {
                    other_dead_sites.insert(ds);
                }
                let seed_input = |other_seeds: &mut Vec<(Value, usize)>, v: Value| {
                    if ir.def_phi.get(&v).is_some_and(|&(b, _)| b == other.header) {
                        if let Some(ev) = ir.header_phi_entry_val(v, &other.loop_blocks) {
                            other_seeds.push((ev, other.header));
                        } else {
                            for &ep in &other.entry_preds {
                                if let Some(pos) = parts.p.blocks[other.header].preds.iter().position(|&x| x == ep)
                                    && let Some(&(_, pi)) = ir.def_phi.get(&v)
                                {
                                    other_seeds.push((parts.p.blocks[other.header].phis[pi].args[pos], ep));
                                }
                            }
                        }
                    } else {
                        other_seeds.push((v, other.header));
                    }
                };
                for c in 0..3 {
                    seed_input(&mut other_seeds, other.origin_vals[c]);
                    seed_input(&mut other_seeds, other.dir_vals[c]);
                }
                seed_input(&mut other_seeds, other.tmax_val);
                if let TMin::Value(v) = other.tri_info.tmin {
                    other_seeds.push((v, other.header));
                }
                match other.inst_block_info.mask {
                    InstanceMask::Const(_) => {}
                    InstanceMask::Value(v) | InstanceMask::ValueShr24(v) => {
                        other_seeds.push((v, other.header));
                    }
                }
                if let Some(df) = other.inst_block_info.dyn_ray_flags {
                    other_seeds.push((df, other.header));
                }
                if let TlasKind::Heap { dynamic: Some(v), .. } = other.tlas_info.kind {
                    other_seeds.push((v, other.header));
                }
                if let Some(cb) = &other.tri_info.callback {
                    let cb_sites_set: HashSet<Site> = callback_sites(parts.p, cb).into_iter().collect();
                    for phi in &parts.p.blocks[other.header].phis {
                        if matches!(phi.reg, Reg::V(_))
                            && other.tri_info.flags_phi != Some(phi.value)
                        {
                            let expanded = expand_forward_in_loop(&ir, phi.value, other.header, &other.loop_blocks);
                            let explicitly_read_in_cb = expanded.iter().any(|&v| {
                                ir.inst_uses.get(&v).is_some_and(|us| {
                                    us.iter().any(|&u| {
                                        cb_sites_set.contains(&u)
                                            && ir.inst(u).reads.iter().any(|&(reg, rv)| {
                                                rv == v && is_explicit_read(ir.inst(u), reg)
                                            })
                                    })
                                })
                            });
                            if explicitly_read_in_cb {
                                seed_input(&mut other_seeds, phi.value);
                            }
                        }
                    }
                    for &(_, src_v) in &cb.forwarded_in_loop_vals {
                        seed_input(&mut other_seeds, src_v);
                    }
                }
                if other.active_mask.is_some() {
                    for hp in [
                        other.tri_info.hit_tri_phi,
                        other.tri_info.hit_inst_phi,
                        other.tri_info.hit_u_phi,
                        other.tri_info.hit_v_phi,
                        other.tri_info.hit_ff_phi,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        seed_input(&mut other_seeds, hp);
                    }
                }
            }
            let _ = &all_active_blocks;

            match finalize_candidate(
                parts,
                &ir,
                &candidates[idx],
                &other_skipped,
                &other_dead_sites,
                &other_seeds,
            ) {
                Ok(fin) => {
                    final_results[idx] = Some(fin);
                }
                Err(reason) => {
                    active[idx] = false;
                    final_results[idx] = None;
                    skip_reasons[idx] = Some(reason);
                    dropped_any = true;
                }
            }
        }
        if !dropped_any {
            break;
        }
    }

    let mut tlas_slot_map: BTreeMap<(u8, u32), u8> = BTreeMap::new();
    let mut next_tlas_slot = SLOT_TLAS_BASE;
    let mut all_lifted_blocks: HashSet<usize> = HashSet::new();
    let mut surviving_bvh32: Vec<(usize, Option<Site>, Vec<Value>)> = Vec::new();
    let mut surviving_meta: Vec<SurvivingMeta> = Vec::new();

    for (idx, cand) in candidates.into_iter().enumerate() {
        let tag = if cand.is_bvh32 { "bvh32" } else { "bvh64" };
        let Some(mut fin) = final_results[idx].take() else {
            plan.skipped(tag, skip_reasons[idx].as_deref().unwrap_or("skipped"));
            if why {
                let off = parts.p.blocks[cand.bvh_site.0].insts[cand.bvh_site.1].machine.offset;
                let reason = skip_reasons[idx].as_deref().unwrap_or("skipped");
                eprintln!(
                    "HWRT-SKIP {tag} at B{}:{} ({off:#x}): {reason}",
                    cand.bvh_site.0, cand.bvh_site.1
                );
            }
            continue;
        };

        let tlas = match cand.tlas_info.kind {
            TlasKind::Table(table) => {
                let tlas_slot = if let Some(&slot) = tlas_slot_map.get(&table) {
                    slot
                } else {
                    if next_tlas_slot > SLOT_TLAS_MAX {
                        plan.skipped(tag, "more than 12 TLAS root SRV slots");
                        if why {
                            let off = parts.p.blocks[cand.bvh_site.0].insts[cand.bvh_site.1].machine.offset;
                            eprintln!(
                                "HWRT-SKIP {tag} at B{}:{} ({off:#x}): exceeded maximum TLAS root SRV slots (12)",
                                cand.bvh_site.0, cand.bvh_site.1
                            );
                        }
                        continue;
                    }
                    let slot = next_tlas_slot;
                    next_tlas_slot += 1;
                    tlas_slot_map.insert(table, slot);
                    slot
                };
                TlasSource::RootTable { tlas_slot }
            }
            TlasKind::Heap { const_off, dynamic } => {
                fin.dead_sites.push((cand.tlas_info.load_site, 0));
                TlasSource::Heap { const_off, dynamic }
            }
        };

        let qidx = plan.query_list.len();
        let kind = usize::from(cand.is_bvh32);
        plan.lifted[kind] = plan.lifted[kind].saturating_add(1);
        all_lifted_blocks.extend(cand.loop_blocks.iter().copied());
        if cand.is_bvh32 {
            surviving_bvh32.push((cand.header, cand.tlas_root_load, cand.bvh32_preloop_regs));
        }

        let query = Query {
            header: cand.header,
            latch: cand.latch,
            exit: cand.exit,
            loop_blocks: cand.loop_blocks,
            entry_preds: cand.entry_preds,
            tlas,
            origin_vals: cand.origin_vals,
            dir_vals: cand.dir_vals,
            tmax_val: cand.tmax_val,
            active_mask: cand.active_mask,
            tmin: cand.tri_info.tmin,
            instance_mask: cand.inst_block_info.mask,
            const_ray_flags: cand.const_ray_flags,
            dyn_ray_flags: cand.inst_block_info.dyn_ray_flags,
            callback: cand.tri_info.callback,
            accumulators: fin.accumulators,
            live_outs: fin.live_outs,
        };

        if why {
            eprintln!(
                "HWRT-LIFT {tag} Q{qidx}: header=B{} latch=B{} exit=B{} tlas={:?} flags={:#x} mask={:?} active={} cb={} live_outs={} attrs={} dead={}",
                query.header,
                query.latch,
                query.exit,
                query.tlas,
                query.const_ray_flags,
                query.instance_mask,
                query.active_mask.is_some(),
                query.callback.is_some(),
                query.live_outs.len(),
                fin.attr_loads.len(),
                fin.dead_sites.len(),
            );
        }

        plan.by_header.insert(query.header, qidx);
        for &b in &query.loop_blocks {
            if b != query.header {
                plan.skipped_blocks.insert(b);
            }
        }
        if let Some(cb) = &query.callback {
            match &cb.kind {
                CallbackKind::Blocks { blocks, .. } => {
                    plan.callback_blocks.extend(blocks.iter().copied());
                }
                CallbackKind::Inline { .. } => {}
            }
        }
        for (site, val) in fin.dead_sites {
            plan.dead_sites.insert(site, val);
        }
        for (site, mut al) in fin.attr_loads {
            al.source = AttrSource::Single(qidx);
            plan.attr_loads.insert(site, al);
        }
        surviving_meta.push(SurvivingMeta {
            tlas_shr8_lo_vals: cand.tlas_info.tlas_shr8_lo_vals,
            tlas_lo_vals: cand.tlas_info.tlas_lo_vals,
            committed_inst_vals: fin.committed_inst_vals,
            committed_tri_vals: fin.committed_tri_vals,
        });
        plan.query_list.push(query);
    }

    if plan.query_list.len() >= 2 {
        find_merged_attr_loads(parts, &ir, &surviving_meta, &mut plan, why);
    }

    for (_hdr, root_load, preloop_regs) in surviving_bvh32 {
        if let Some(rl) = root_load {
            plan.dead_sites.insert(rl, 1);
        }
        collect_dead_preloop_bvh32_sites(&ir, &preloop_regs, &all_lifted_blocks, &mut plan.dead_sites);
    }

    plan.tlas_bindings = tlas_slot_map
        .into_iter()
        .map(|((table_slot, table_dword), tlas_slot)| (tlas_slot, table_slot, table_dword))
        .collect();
    plan.tlas_bindings.sort_unstable();
    #[cfg(test)]
    TEST_MIN_T.with_borrow_mut(|m| {
        *m = plan
            .query_list
            .iter()
            .map(|q| q.accumulators.iter().map(|a| a.min_t).collect())
            .collect();
    });
    plan
}

#[cfg(test)]
thread_local! {
    pub(in crate::emit) static TEST_MIN_T: std::cell::RefCell<Vec<Vec<bool>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct SurvivingMeta {
    tlas_shr8_lo_vals: HashSet<Value>,
    tlas_lo_vals: HashSet<Value>,
    committed_inst_vals: HashSet<Value>,
    committed_tri_vals: HashSet<Value>,
}

struct LoopCandidate {
    is_bvh32: bool,
    bvh_site: Site,
    header: usize,
    latch: usize,
    exit: usize,
    loop_blocks: HashSet<usize>,
    entry_preds: Vec<usize>,
    origin_vals: [Value; 3],
    dir_vals: [Value; 3],
    tmax_val: Value,
    tmax_phi: Option<Value>,
    active_mask: Option<Value>,
    tlas_info: TlasInfo,
    inst_block_info: InstanceBlockInfo,
    tri_info: TriHitInfo,
    const_ray_flags: u32,
    tlas_root_load: Option<Site>,
    bvh32_preloop_regs: Vec<Value>,
    bvh32_preloop_dead: Vec<Site>,
}

struct FinalizedCandidate {
    live_outs: Vec<(Value, LiveOutKind, Option<Value>)>,
    accumulators: Vec<Accumulator>,
    attr_loads: Vec<(Site, AttrLoad)>,
    dead_sites: Vec<(Site, u32)>,
    committed_inst_vals: HashSet<Value>,
    committed_tri_vals: HashSet<Value>,
}

fn analyze_bvh64_structure(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    bvh_site: Site,
    claimed_blocks: &HashSet<usize>,
) -> Result<LoopCandidate, String> {
    let p = parts.p;
    let st = parts.st;

    let (header, loop_blocks) = ir
        .innermost_loop_containing(bvh_site.0)
        .ok_or_else(|| "not inside a natural loop".to_owned())?;
    if loop_blocks.iter().any(|b| claimed_blocks.contains(b)) {
        return Err("overlaps an already-lifted loop".to_owned());
    }
    let bvh_count = loop_blocks
        .iter()
        .flat_map(|&b| p.blocks[b].insts.iter())
        .filter(|i| i.name().starts_with("image_bvh"))
        .count();
    if bvh_count != 1 {
        return Err(format!("loop contains {bvh_count} image_bvh instructions"));
    }

    let entry_preds: Vec<usize> = p.blocks[header]
        .preds
        .iter()
        .copied()
        .filter(|q| !loop_blocks.contains(q) && ir.rpo[*q] != usize::MAX)
        .collect();
    if entry_preds.is_empty() {
        return Err("no reachable entry predecessor outside loop".to_owned());
    }

    let mut exit_edges: Vec<(usize, usize)> = Vec::new();
    for &b in &loop_blocks {
        match st.exits[b] {
            LaneExit::Jump(t) if !loop_blocks.contains(&t) => exit_edges.push((b, t)),
            LaneExit::Branch { taken, not_taken, .. } => {
                if !loop_blocks.contains(&taken) {
                    exit_edges.push((b, taken));
                }
                if !loop_blocks.contains(&not_taken) {
                    exit_edges.push((b, not_taken));
                }
            }
            LaneExit::End | LaneExit::Indirect => {
                return Err(format!("block B{b} exits function directly inside BVH loop"));
            }
            _ => {}
        }
    }
    if exit_edges.len() != 1 {
        return Err(format!("expected 1 loop exit edge, found {exit_edges:?}"));
    }
    let (latch, exit) = exit_edges[0];
    let latch_succs = match st.exits[latch] {
        LaneExit::Branch { taken, not_taken, .. } => [taken, not_taken],
        _ => return Err("latch is not a conditional branch".to_owned()),
    };
    if !latch_succs.iter().any(|s| loop_blocks.contains(s)) {
        return Err("exit latch does not stay in loop".to_owned());
    }

    let bvh_inst = ir.inst(bvh_site);
    let Fields::Image { data, addr, .. } = &bvh_inst.fields else {
        return Err("not an image instruction".to_owned());
    };
    let mut addr_regs = Vec::new();
    for a in addr {
        if let Operand::Vector { reg, dwords } = *a {
            addr_regs.extend((0..dwords).map(|k| reg + u16::from(k)));
        }
    }
    if addr_regs.len() != 12 {
        return Err(format!("expected 12 addr VGPRs, got {}", addr_regs.len()));
    }
    let Operand::Vector { reg: bvh_dst_reg, .. } = *data else {
        return Err("bvh result is not vector".to_owned());
    };
    let bvh_addr: Vec<Value> = addr_regs
        .iter()
        .map(|&r| bvh_inst.read(Reg::V(r)).ok_or_else(|| format!("missing v{r} read")))
        .collect::<Result<_, _>>()?;
    let bvh_res: [Value; 4] = [0, 1, 2, 3]
        .map(|k| bvh_inst.write(Reg::V(bvh_dst_reg + k)).ok_or("missing bvh dst"))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|s| s.to_owned())?
        .try_into()
        .unwrap();

    let (tmax_val, tmax_is_phi) = ir
        .trace_ray_input(bvh_addr[2], header, &loop_blocks)
        .ok_or_else(|| "cannot trace tmax to header PHI".to_owned())?;
    let tmax_phi = tmax_is_phi.then_some(tmax_val);
    let mut origin_vals = [Value(0); 3];
    let mut dir_vals = [Value(0); 3];
    for c in 0..3 {
        origin_vals[c] = ir
            .trace_ray_input(bvh_addr[3 + c], header, &loop_blocks)
            .ok_or_else(|| format!("cannot trace origin[{c}] to header PHI"))?
            .0;
        dir_vals[c] = ir
            .trace_ray_input(bvh_addr[6 + c], header, &loop_blocks)
            .ok_or_else(|| format!("cannot trace dir[{c}] to header PHI"))?
            .0;
    }

    let tlas_info = trace_tlas_source(parts, ir, bvh_addr[0], header, &loop_blocks)?;

    let leaf_info = find_leaf_fetch_info(ir, bvh_site, header, &loop_blocks)?;

    let inst_block_info = find_instance_block_info(ir, &leaf_info, &loop_blocks)?;

    let tri_info = find_triangle_hit_info(
        parts,
        ir,
        header,
        latch,
        &loop_blocks,
        bvh_res,
        tmax_phi,
        &leaf_info,
        &inst_block_info,
    )?;

    let mut const_ray_flags = inst_block_info.cull_flags;
    if tri_info.callback.is_none() {
        const_ray_flags |= if tri_info.cull_non_opaque {
            ray_flag::CULL_NON_OPAQUE
        } else if tri_info.cull_opaque {
            ray_flag::CULL_OPAQUE
        } else {
            ray_flag::FORCE_OPAQUE
        };
    } else {
        const_ray_flags |= inst_block_info.opacity_flags;
    }
    if tri_info.accept_first_hit {
        const_ray_flags |= ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH;
    }

    Ok(LoopCandidate {
        is_bvh32: false,
        bvh_site,
        header,
        latch,
        exit,
        loop_blocks,
        entry_preds,
        origin_vals,
        dir_vals,
        tmax_val,
        tmax_phi,
        active_mask: None,
        tlas_info,
        inst_block_info,
        tri_info,
        const_ray_flags,
        tlas_root_load: None,
        bvh32_preloop_regs: Vec::new(),
        bvh32_preloop_dead: Vec::new(),
    })
}

fn analyze_bvh32_structure(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    outer_bvh: Site,
    outer_header: usize,
    outer_blocks: HashSet<usize>,
    claimed_blocks: &HashSet<usize>,
) -> Result<LoopCandidate, String> {
    let p = parts.p;
    let st = parts.st;

    if outer_blocks.iter().any(|b| claimed_blocks.contains(b)) {
        return Err("overlaps an already-lifted loop".to_owned());
    }
    let mut inner_bvh_opt = None;
    for &b in &outer_blocks {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if inst.name() == "image_bvh_intersect_ray" && (b, i) != outer_bvh {
                inner_bvh_opt = Some((b, i));
            }
        }
    }
    let inner_bvh = inner_bvh_opt.ok_or("cannot find inner image_bvh_intersect_ray")?;
    let (_inner_header, inner_blocks) = ir
        .innermost_loop_containing(inner_bvh.0)
        .ok_or("inner image_bvh_intersect_ray not inside a natural loop")?;
    if !inner_blocks.is_subset(&outer_blocks) || inner_blocks.len() >= outer_blocks.len() {
        return Err("inner bvh32 loop is not strictly nested inside outer loop".to_owned());
    }

    let mut outer_blocks = outer_blocks;
    loop {
        let mut to_add = Vec::new();
        for &b in &outer_blocks {
            let succs: Vec<usize> = match st.exits[b] {
                LaneExit::Jump(t) => vec![t],
                LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
                _ => vec![],
            };
            for t in succs {
                if outer_blocks.contains(&t) || claimed_blocks.contains(&t) {
                    continue;
                }
                if let LaneExit::Jump(next) = st.exits[t]
                    && next != t
                    && !outer_blocks.contains(&next)
                    && p.blocks[t].preds.iter().all(|pr| outer_blocks.contains(pr))
                    && p.blocks[t]
                        .insts
                        .iter()
                        .all(|inst| matches!(inst.name(), "s_branch" | "s_nop"))
                {
                    to_add.push(t);
                }
            }
        }
        if to_add.is_empty() {
            break;
        }
        for t in to_add {
            outer_blocks.insert(t);
        }
    }

    let entry_preds: Vec<usize> = p.blocks[outer_header]
        .preds
        .iter()
        .copied()
        .filter(|q| !outer_blocks.contains(q) && ir.rpo[*q] != usize::MAX)
        .collect();
    if entry_preds.is_empty() {
        return Err("no reachable entry predecessor outside outer loop".to_owned());
    }

    let mut exit_edges: Vec<(usize, usize)> = Vec::new();
    for &b in &outer_blocks {
        match st.exits[b] {
            LaneExit::Jump(t) if !outer_blocks.contains(&t) => exit_edges.push((b, t)),
            LaneExit::Branch { taken, not_taken, .. } => {
                if !outer_blocks.contains(&taken) {
                    exit_edges.push((b, taken));
                }
                if !outer_blocks.contains(&not_taken) {
                    exit_edges.push((b, not_taken));
                }
            }
            LaneExit::End | LaneExit::Indirect => {
                return Err(format!("block B{b} exits function directly inside bvh32 loop"));
            }
            _ => {}
        }
    }
    if exit_edges.is_empty() {
        return Err("outer bvh32 loop has no exit edge".to_owned());
    }
    let exit = exit_edges[0].1;
    if !exit_edges.iter().all(|&(_, t)| t == exit) {
        return Err(format!("outer bvh32 loop exits to multiple targets: {exit_edges:?}"));
    }
    let latch = exit_edges
        .iter()
        .map(|&(b, _)| b)
        .max_by_key(|&b| ir.rpo[b])
        .unwrap();

    let outer_inst = ir.inst(outer_bvh);
    let Fields::Image { addr: outer_addr_ops, rsrc: outer_rsrc, .. } = &outer_inst.fields else {
        return Err("outer bvh32 not an image instruction".to_owned());
    };
    let mut outer_addr_regs = Vec::new();
    for a in outer_addr_ops {
        if let Operand::Vector { reg, dwords } = *a {
            outer_addr_regs.extend((0..dwords).map(|k| reg + u16::from(k)));
        }
    }
    if outer_addr_regs.len() != 11 {
        return Err(format!("expected 11 outer bvh32 addr VGPRs, got {}", outer_addr_regs.len()));
    }
    let outer_addr: Vec<Value> = outer_addr_regs
        .iter()
        .map(|&r| outer_inst.read(Reg::V(r)).ok_or_else(|| format!("missing outer v{r} read")))
        .collect::<Result<_, _>>()?;
    let outer_rsrc_lo = read_op_word(outer_inst, outer_rsrc, 0)
        .ok_or("missing outer bvh32 rsrc word 0")?;

    let inner_inst = ir.inst(inner_bvh);
    let Fields::Image { data: inner_data, addr: inner_addr_ops, .. } = &inner_inst.fields else {
        return Err("inner bvh32 not an image instruction".to_owned());
    };
    let Operand::Vector { reg: inner_dst_reg, .. } = *inner_data else {
        return Err("inner bvh32 result is not vector".to_owned());
    };
    let inner_bvh_res: [Value; 4] = [0, 1, 2, 3]
        .map(|k| inner_inst.write(Reg::V(inner_dst_reg + k)).ok_or("missing inner bvh32 dst"))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|s| s.to_owned())?
        .try_into()
        .unwrap();
    let mut inner_addr_regs = Vec::new();
    for a in inner_addr_ops {
        if let Operand::Vector { reg, dwords } = *a {
            inner_addr_regs.extend((0..dwords).map(|k| reg + u16::from(k)));
        }
    }
    if inner_addr_regs.len() != 11 {
        return Err(format!("expected 11 inner bvh32 addr VGPRs, got {}", inner_addr_regs.len()));
    }
    let inner_v_node = inner_inst
        .read(Reg::V(inner_addr_regs[0]))
        .ok_or("missing inner v_node read")?;

    let (tmax_val, tmax_is_phi) = ir
        .trace_ray_input(outer_addr[1], outer_header, &outer_blocks)
        .ok_or("cannot trace outer bvh32 tmax")?;
    let tmax_phi = tmax_is_phi.then_some(tmax_val);
    let mut origin_vals = [Value(0); 3];
    let mut dir_vals = [Value(0); 3];
    for c in 0..3 {
        origin_vals[c] = ir
            .trace_ray_input(outer_addr[2 + c], outer_header, &outer_blocks)
            .ok_or_else(|| format!("cannot trace outer bvh32 origin[{c}]"))?
            .0;
        dir_vals[c] = ir
            .trace_ray_input(outer_addr[5 + c], outer_header, &outer_blocks)
            .ok_or_else(|| format!("cannot trace outer bvh32 dir[{c}]"))?
            .0;
    }

    let s_node_raw = ir.strip_mov(outer_addr[0]);
    let s_node_phi = ir
        .trace_to_header_phi(s_node_raw, outer_header, &outer_blocks)
        .ok_or("cannot trace outer bvh32 s_node to outer_header PHI")?;

    let (active_mask, mut bvh32_preloop_regs) =
        find_bvh32_active_mask_and_preloop(ir, st, outer_header, &outer_blocks);

    let (tlas_info, tlas_root_load) =
        trace_tlas_source_bvh32(parts, ir, outer_rsrc_lo, s_node_phi, outer_header, &outer_blocks)?;

    let mut bvh32_preloop_dead: Vec<Site> = Vec::new();
    let mut wl_seen: HashSet<Site> = HashSet::new();
    for phi in &p.blocks[outer_header].phis {
        if matches!(phi.reg, Reg::V(_))
            && let Some(ev) = ir.header_phi_entry_val(phi.value, &outer_blocks)
        {
            bvh32_preloop_regs.push(ev);
            let mut wl_work = vec![ev];
            while let Some(v) = wl_work.pop() {
                if let Some(&s) = ir.def_inst.get(&v)
                    && !outer_blocks.contains(&s.0)
                    && ir.inst(s).name() == "v_writelane_b32"
                    && wl_seen.insert(s)
                {
                    let only_chain = ir.inst_uses.get(&v).is_none_or(|us| {
                        us.iter().all(|&u| {
                            outer_blocks.contains(&u.0)
                                || wl_seen.contains(&u)
                                || ir.inst(u).name() == "v_writelane_b32"
                        })
                    }) && ir.phi_uses.get(&v).is_none_or(|ps| {
                        ps.iter().all(|&(pb, _)| outer_blocks.contains(&pb))
                    });
                    if only_chain {
                        bvh32_preloop_dead.push(s);
                        for &(_, rv) in &ir.inst(s).reads {
                            wl_work.push(rv);
                        }
                    }
                }
            }
        }
    }

    let leaf_info = find_leaf_fetch_info_bvh32(
        ir,
        inner_bvh,
        inner_v_node,
        s_node_phi,
        outer_header,
        &outer_blocks,
        &inner_blocks,
    )?;

    let inst_block_info = find_instance_block_info_bvh32(ir, &leaf_info, &outer_blocks, &inner_blocks)?;

    let tri_info = find_triangle_hit_info(
        parts,
        ir,
        outer_header,
        latch,
        &outer_blocks,
        inner_bvh_res,
        tmax_phi,
        &leaf_info,
        &inst_block_info,
    )?;

    let mut const_ray_flags = inst_block_info.cull_flags;
    if tri_info.callback.is_none() {
        const_ray_flags |= if tri_info.cull_non_opaque {
            ray_flag::CULL_NON_OPAQUE
        } else if tri_info.cull_opaque {
            ray_flag::CULL_OPAQUE
        } else {
            ray_flag::FORCE_OPAQUE
        };
    } else {
        const_ray_flags |= inst_block_info.opacity_flags;
    }
    if tri_info.accept_first_hit {
        const_ray_flags |= ray_flag::ACCEPT_FIRST_HIT_AND_END_SEARCH;
    }

    Ok(LoopCandidate {
        is_bvh32: true,
        bvh_site: outer_bvh,
        header: outer_header,
        latch,
        exit,
        loop_blocks: outer_blocks,
        entry_preds,
        origin_vals,
        dir_vals,
        tmax_val,
        tmax_phi,
        active_mask,
        tlas_info,
        inst_block_info,
        tri_info,
        const_ray_flags,
        tlas_root_load,
        bvh32_preloop_regs,
        bvh32_preloop_dead,
    })
}

fn finalize_candidate(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    cand: &LoopCandidate,
    other_skipped: &HashSet<usize>,
    other_dead_sites: &HashSet<Site>,
    other_seeds: &[(Value, usize)],
) -> Result<FinalizedCandidate, String> {
    let p = parts.p;
    let st = parts.st;

    let (live_outs, accumulators, committed_inst_vals, committed_tri_vals) = classify_live_outs(
        ir,
        st,
        cand.header,
        cand.latch,
        cand.exit,
        &cand.loop_blocks,
        other_skipped,
        other_dead_sites,
        other_seeds,
        cand.tmax_phi,
        &cand.tri_info,
    )?;

    let mut attr_loads = Vec::new();
    let mut dead_sites_raw = Vec::new();

    if let Some(cb) = &cand.tri_info.callback {
        let cb_sites = callback_sites(p, cb);
        let cand_inst_set: HashSet<Value> = cb.cand_insts.iter().copied().collect();
        let cand_tri_set: HashSet<Value> = cb.cand_tris.iter().copied().collect();
        find_attr_loads(
            ir,
            st,
            &cb_sites,
            &cand.tlas_info,
            &cand_inst_set,
            &cand_tri_set,
            true,
            &mut attr_loads,
            &mut dead_sites_raw,
        )?;
    }

    let post_sites: Vec<Site> = (0..p.blocks.len())
        .filter(|b| !cand.loop_blocks.contains(b) && !other_skipped.contains(b))
        .flat_map(|b| (0..p.blocks[b].insts.len()).map(move |i| (b, i)))
        .collect();
    find_attr_loads(
        ir,
        st,
        &post_sites,
        &cand.tlas_info,
        &committed_inst_vals,
        &committed_tri_vals,
        false,
        &mut attr_loads,
        &mut dead_sites_raw,
    )?;

    if !cand.is_bvh32 {
        collect_dead_preloop_sites(ir, &cand.tlas_info, cand.header, &cand.loop_blocks, &mut dead_sites_raw);
    }

    let dead_sites = dead_sites_raw.into_iter().map(|s| (s, 0u32)).collect();
    Ok(FinalizedCandidate {
        live_outs,
        accumulators,
        attr_loads,
        dead_sites,
        committed_inst_vals,
        committed_tri_vals,
    })
}

enum TlasKind {
    Table((u8, u32)),
    Heap { const_off: u32, dynamic: Option<Value> },
}

struct TlasInfo {
    kind: TlasKind,
    load_site: Site,
    tlas_lo_vals: HashSet<Value>,
    tlas_shr8_lo_vals: HashSet<Value>,
}

fn trace_tlas_source(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    bvh_ptr_lo: Value,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> Result<TlasInfo, String> {
    let add_site = *ir
        .def_inst
        .get(&bvh_ptr_lo)
        .ok_or("bvh ptr_lo has no def inst")?;
    let add_inst = ir.inst(add_site);
    let Fields::Valu(add_v) = &add_inst.fields else {
        return Err("bvh ptr_lo def is not VALU".to_owned());
    };
    let mut cur_base_val = None;
    for op in &add_v.src {
        if let Some(sv) = read_op(add_inst, op)
            && let Some(&shl_site) = ir.def_inst.get(&sv)
        {
            let shl_inst = ir.inst(shl_site);
            if shl_inst.name() == "v_lshlrev_b64"
                && let Fields::Valu(shl_v) = &shl_inst.fields
                && shl_v.src.len() >= 2
                && const_u32(&shl_v.src[0]) == Some(5)
            {
                cur_base_val = read_op_word(shl_inst, &shl_v.src[1], 0);
            }
        }
    }
    let cur_base_val = cur_base_val.ok_or("cannot find v_lshlrev_b64(..., 5) feeding bvh ptr")?;
    let base_phi = ir
        .trace_to_header_phi(cur_base_val, header, loop_blocks)
        .ok_or("cannot trace cur_base to header PHI")?;
    let entry_base = ir
        .header_phi_entry_val(base_phi, loop_blocks)
        .ok_or("cur_base PHI has no entry value")?;
    let tlas_base_lo = ir.strip_mov(entry_base);

    let shr_site = *ir
        .def_inst
        .get(&tlas_base_lo)
        .ok_or("tlas_base_lo has no def")?;
    trace_tlas_from_shr(parts, ir, shr_site)
}

fn trace_tlas_source_bvh32(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    rsrc_lo: Value,
    s_node_phi: Value,
    outer_header: usize,
    outer_blocks: &HashSet<usize>,
) -> Result<(TlasInfo, Option<Site>), String> {
    let mut cur = rsrc_lo;
    let mut visited = HashSet::new();
    let mut shr_site = None;
    for _ in 0..32 {
        if !visited.insert(cur) {
            break;
        }
        if let Some(&(pb, pi)) = ir.def_phi.get(&cur) {
            if pb == outer_header {
                if let Some(ev) = ir.header_phi_entry_val(cur, outer_blocks) {
                    cur = ev;
                    continue;
                }
                break;
            }
            let blk = &ir.p.blocks[pb];
            if let Some(&arg) = blk
                .preds
                .iter()
                .zip(&blk.phis[pi].args)
                .find(|&(&pr, _)| ir.rpo[pr] < ir.rpo[pb])
                .map(|(_, a)| a)
            {
                cur = arg;
                continue;
            }
            break;
        }
        let Some(&site) = ir.def_inst.get(&cur) else {
            break;
        };
        let inst = ir.inst(site);
        match (inst.name(), &inst.fields) {
            ("s_lshr_b64", _) => {
                shr_site = Some(site);
                break;
            }
            ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                if let Some(n) = read_op(inst, &src[0]) {
                    cur = n;
                    continue;
                }
            }
            ("v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32", Fields::Valu(val))
                if !val.src.is_empty() =>
            {
                if let Some(n) = read_op(inst, &val.src[0]) {
                    cur = n;
                    continue;
                }
            }
            _ => {}
        }
        break;
    }
    let shr_site = shr_site.ok_or("cannot trace bvh32 rsrc[0] back to s_lshr_b64")?;
    let tlas_info = trace_tlas_from_shr(parts, ir, shr_site)?;

    let mut tlas_root_load = None;
    if let Some(entry_node) = ir.header_phi_entry_val(s_node_phi, outer_blocks) {
        let entry_node = ir.strip_mov(entry_node);
        if let Some(&ls) = ir.def_inst.get(&entry_node)
            && !outer_blocks.contains(&ls.0)
            && ir.inst(ls).name() == "s_load_dword"
        {
            let safe = ir.inst_uses.get(&entry_node).is_none_or(|us| {
                us.iter().all(|&u| {
                    if outer_blocks.contains(&u.0) {
                        return true;
                    }
                    let ui = ir.inst(u);
                    matches!(ui.name(), "s_cmp_gt_i32" | "s_cmp_lt_i32" | "s_cmp_le_i32" | "s_cmp_ge_i32")
                        && matches!(&ui.fields, Fields::Sop { src, .. } if src.iter().any(|o| const_u32(o) == Some(0)))
                })
            });
            if safe {
                tlas_root_load = Some(ls);
            }
        }
    }

    Ok((tlas_info, tlas_root_load))
}

fn trace_tlas_from_shr(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    shr_site: Site,
) -> Result<TlasInfo, String> {
    let shr_inst = ir.inst(shr_site);
    if shr_inst.name() != "s_lshr_b64" {
        return Err(format!("expected s_lshr_b64 for tlas_base, got {}", shr_inst.name()));
    }
    let Fields::Sop { src, dst, .. } = &shr_inst.fields else {
        return Err("s_lshr_b64 not Sop".to_owned());
    };
    let d0_raw = read_op_word(shr_inst, &src[0], 0).ok_or("missing s_lshr_b64 src lo")?;
    let d0 = ir.strip_mov(d0_raw);

    let load_site = *ir.def_inst.get(&d0).ok_or("tlas d0 has no def")?;
    let load_inst = ir.inst(load_site);
    if !load_inst.name().starts_with("s_load_dword") {
        return Err(format!("expected s_load_dword* for TLAS descriptor, got {}", load_inst.name()));
    }
    let addr = parts
        .res
        .scalar
        .iter()
        .find(|&&(s, _)| s == load_site)
        .map(|&(_, a)| a)
        .ok_or("TLAS s_load not in res.scalar")?;
    let rp = parts
        .native
        .layout
        .get(addr.param)
        .copied()
        .ok_or("TLAS address param out of range")?;
    let kind = if rp.root == RootType::Table && addr.dynamic.is_none() && addr.offset.is_multiple_of(4) {
        TlasKind::Table((rp.slot, addr.offset / 4))
    } else if rp.root == RootType::ResourceHeap {
        TlasKind::Heap {
            const_off: addr.offset,
            dynamic: addr.dynamic,
        }
    } else {
        return Err(format!(
            "TLAS load not a supported table/heap source: root={:?} off={} dyn={:?}",
            rp.root, addr.offset, addr.dynamic
        ));
    };

    let Fields::Smem { data: Some(Operand::Scalar { code: ld_reg, dwords: ld_dw }), .. } =
        load_inst.fields
    else {
        return Err("TLAS s_load has non-scalar data".to_owned());
    };
    if ld_dw < 2 {
        return Err("TLAS s_load < 2 dwords".to_owned());
    }
    let ld_d0 = load_inst.write(Reg::S(ld_reg)).ok_or("missing ld_d0")?;

    let mut tlas_lo_vals = HashSet::new();
    let mut d0_copies = vec![ld_d0];
    let mut idx = 0;
    while idx < d0_copies.len() {
        let v = d0_copies[idx];
        idx += 1;
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                let ui = ir.inst(u);
                if ui.name() == "s_mov_b32"
                    && let Some(w) = primary_write(ui)
                    && !d0_copies.contains(&w)
                {
                    d0_copies.push(w);
                }
            }
        }
    }
    for &v in &d0_copies {
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                let ui = ir.inst(u);
                if ui.name() == "s_and_b32"
                    && let Fields::Sop { src, .. } = &ui.fields
                    && src.iter().any(|o| const_u32(o) == Some(0xffff_ff00))
                    && let Some(w) = primary_write(ui)
                {
                    tlas_lo_vals.insert(w);
                }
            }
        }
    }

    let mut tlas_shr8_lo_vals = HashSet::new();
    if let Some(Operand::Scalar { code: shr_dst_reg, .. }) = *dst
        && let Some(base_lo0) = shr_inst.write(Reg::S(shr_dst_reg))
    {
        let mut shr_work = vec![base_lo0];
        tlas_shr8_lo_vals.insert(base_lo0);
        while let Some(bv) = shr_work.pop() {
            if let Some(uses) = ir.inst_uses.get(&bv) {
                for &u in uses {
                    let ui = ir.inst(u);
                    if matches!(ui.name(), "s_mov_b32" | "v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32")
                        && ui.reads.iter().any(|&(r, rv)| rv == bv && is_explicit_read(ui, r))
                        && let Some(w) = primary_write(ui)
                        && tlas_shr8_lo_vals.insert(w)
                    {
                        shr_work.push(w);
                    }
                }
            }
        }

        let mut base_copies = vec![base_lo0];
        let mut seen_base = HashSet::from([base_lo0]);
        let mut bi = 0;
        while bi < base_copies.len() {
            let bv = base_copies[bi];
            bi += 1;
            if let Some(uses) = ir.inst_uses.get(&bv) {
                for &u in uses {
                    let ui = ir.inst(u);
                    if matches!(ui.name(), "s_mov_b32" | "v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32")
                        && let Some(w) = primary_write(ui)
                        && seen_base.insert(w)
                    {
                        base_copies.push(w);
                    } else if ui.name() == "s_lshl_b64"
                        && let Fields::Sop { src: shl_src, dst: Some(Operand::Scalar { code: shl_dst, .. }), .. } = &ui.fields
                        && shl_src.len() >= 2
                        && const_u32(&shl_src[1]) == Some(8)
                        && read_op_word(ui, &shl_src[0], 0) == Some(bv)
                        && let Some(w) = ui.write(Reg::S(*shl_dst))
                    {
                        tlas_lo_vals.insert(w);
                    }
                }
            }
            if let Some(puses) = ir.phi_uses.get(&bv) {
                for &(pb, pi) in puses {
                    let pv = ir.p.blocks[pb].phis[pi].value;
                    if seen_base.insert(pv) {
                        base_copies.push(pv);
                    }
                }
            }
        }
    }

    let mut work: Vec<Value> = tlas_lo_vals.iter().copied().collect();
    while let Some(v) = work.pop() {
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                let ui = ir.inst(u);
                if matches!(ui.name(), "s_mov_b32" | "v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32")
                    && let Some(w) = primary_write(ui)
                    && tlas_lo_vals.insert(w)
                {
                    work.push(w);
                }
            }
        }
    }

    Ok(TlasInfo {
        kind,
        load_site,
        tlas_lo_vals,
        tlas_shr8_lo_vals,
    })
}

fn find_bvh32_active_mask_and_preloop(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    outer_header: usize,
    outer_blocks: &HashSet<usize>,
) -> (Option<Value>, Vec<Value>) {
    let mut preloop_regs = Vec::new();
    let blk = &ir.p.blocks[outer_header];
    let mut lane_bit_vals: HashSet<Value> = HashSet::new();
    for inst in &blk.insts {
        if inst.name() == "v_lshlrev_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
            && const_u32(&v.src[1]) == Some(1)
            && let Some(w) = primary_write(inst)
        {
            lane_bit_vals.insert(w);
            if let Some(mb) = read_op(inst, &v.src[0]) {
                preloop_regs.push(mb);
            }
        }
    }
    for inst in &blk.insts {
        if inst.name() == "v_and_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let a = read_op(inst, &v.src[0]);
            let b = read_op(inst, &v.src[1]);
            let s_act = if b.is_some_and(|x| lane_bit_vals.contains(&x)) {
                a
            } else if a.is_some_and(|x| lane_bit_vals.contains(&x)) {
                b
            } else {
                continue;
            };
            if let Some(sa) = s_act
                && let Some(sa_phi) = ir.trace_to_header_phi(sa, outer_header, outer_blocks)
                && let Some(entry_act) = ir.header_phi_entry_val(sa_phi, outer_blocks)
            {
                let m = if st.masks.contains_key(&entry_act) {
                    Some(entry_act)
                } else {
                    let s = ir.strip_mov(entry_act);
                    st.masks.contains_key(&s).then_some(s)
                };
                if m.is_some() {
                    return (m, preloop_regs);
                }
            }
        }
    }
    (None, preloop_regs)
}

struct LeafFetchInfo {
    dw0_vals: HashSet<Value>,
    cur_inst_vals: HashSet<Value>,
    cur_tri_vals: HashSet<Value>,
    tri_dw12_vals: HashSet<Value>,
}

fn expand_forward_in_loop(
    ir: &IrIndex<'_>,
    root: Value,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> HashSet<Value> {
    let mut set = HashSet::from([root]);
    let mut work = vec![root];
    while let Some(v) = work.pop() {
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                let is_mov = match (ui.name(), &ui.fields) {
                    ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                        read_op(ui, &val.src[0]) == Some(v)
                    }
                    ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                        read_op(ui, &src[0]) == Some(v)
                    }
                    _ => false,
                };
                if is_mov
                    && let Some(w) = primary_write(ui)
                    && set.insert(w)
                {
                    work.push(w);
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if pb != header && loop_blocks.contains(&pb) {
                    let pv = ir.p.blocks[pb].phis[pi].value;
                    if set.insert(pv) {
                        work.push(pv);
                    }
                }
            }
        }
    }
    set
}

fn find_leaf_fetch_info_bvh32(
    ir: &IrIndex<'_>,
    inner_bvh: Site,
    inner_v_node: Value,
    s_node_phi: Value,
    outer_header: usize,
    outer_blocks: &HashSet<usize>,
    inner_blocks: &HashSet<usize>,
) -> Result<LeafFetchInfo, String> {
    let mut dw0_vals = HashSet::new();
    for &b in outer_blocks {
        if inner_blocks.contains(&b) {
            continue;
        }
        for inst in &ir.p.blocks[b].insts {
            if inst.name() == "s_load_dwordx4"
                && let Fields::Smem { data: Some(Operand::Scalar { code, .. }), soffset, offset, .. } = &inst.fields
                && *offset == 0
                && const_u32(soffset) == Some(0)
                && let Some(d0) = inst.write(Reg::S(*code))
            {
                dw0_vals.extend(expand_forward_in_loop(ir, d0, outer_header, outer_blocks));
            }
        }
    }
    if dw0_vals.is_empty() {
        return Err("no outer s_load_dwordx4 instance fetch in bvh32 loop".to_owned());
    }

    let cur_inst_vals = expand_forward_in_loop(ir, s_node_phi, outer_header, outer_blocks);

    let mut cur_tri_val = None;
    let mut tri_dw12_val = None;
    for &b in inner_blocks {
        if !ir.dominates(inner_bvh.0, b) {
            continue;
        }
        let blk = &ir.p.blocks[b];
        let mut blk_has_tri_load = false;
        for inst in &blk.insts {
            if inst.name() == "global_load_dword"
                && let Fields::Flat { addr: Some(addr_op), .. } = &inst.fields
                && let Some(alo) = read_op_word(inst, addr_op, 0)
            {
                let (_, off) = strip_const_byte_offset(ir, alo, 0);
                if off == 48 {
                    blk_has_tri_load = true;
                    tri_dw12_val = primary_write(inst);
                }
            }
        }
        if blk_has_tri_load {
            for inst in &blk.insts {
                if inst.name() == "v_mov_b32"
                    && let Fields::Valu(v) = &inst.fields
                    && v.src.len() == 1
                    && read_op(inst, &v.src[0]) == Some(inner_v_node)
                {
                    cur_tri_val = primary_write(inst);
                    break;
                }
            }
            if cur_tri_val.is_some() {
                break;
            }
        }
    }
    let cur_tri_val = cur_tri_val.ok_or("cannot find inner bvh32 cur_tri copy beside [tri+48] load")?;
    let cur_tri_vals = expand_forward_in_loop(ir, cur_tri_val, outer_header, outer_blocks);
    let tri_dw12_vals = tri_dw12_val
        .map(|v| expand_forward_in_loop(ir, v, outer_header, outer_blocks))
        .unwrap_or_default();

    Ok(LeafFetchInfo {
        dw0_vals,
        cur_inst_vals,
        cur_tri_vals,
        tri_dw12_vals,
    })
}

fn find_leaf_fetch_info(
    ir: &IrIndex<'_>,
    bvh_site: Site,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> Result<LeafFetchInfo, String> {
    let mut found = None;
    for &b in loop_blocks {
        if !ir.dominates(bvh_site.0, b) {
            continue;
        }
        let block = &ir.p.blocks[b];
        for (i, inst) in block.insts.iter().enumerate() {
            if inst.name() == "global_load_dwordx4" {
                if found.is_some() {
                    return Err("multiple global_load_dwordx4 inside BVH loop".to_owned());
                }
                found = Some((b, i));
            }
        }
    }
    let load_site = found.ok_or("no global_load_dwordx4 leaf/instance fetch in BVH loop")?;
    let load_inst = ir.inst(load_site);
    let Fields::Flat { dst: Some(Operand::Vector { reg, .. }), .. } = load_inst.fields else {
        return Err("leaf global_load_dwordx4 has non-vector dst".to_owned());
    };
    let inst_dwords: [Value; 4] = [0, 1, 2, 3]
        .map(|k| load_inst.write(Reg::V(reg + k)).ok_or("missing dwordx4 dst"))
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|s| s.to_owned())?
        .try_into()
        .unwrap();

    let blk = &ir.p.blocks[load_site.0];
    let mut is_inst_mask = None;
    let mut cur_node_val = None;
    for inst in &blk.insts {
        if inst.name() == "v_lshrrev_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
            && const_u32(&v.src[0]) == Some(3)
        {
            cur_node_val = read_op(inst, &v.src[1]);
        }
        if inst.name() == "v_cmp_eq_u32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
            && (const_u32(&v.src[0]) == Some(6) || const_u32(&v.src[1]) == Some(6))
        {
            is_inst_mask = primary_write(inst);
        }
    }
    let is_inst_mask = is_inst_mask.ok_or("cannot find v_cmp_eq_u32(..., 6, kind) in leaf fetch block")?;
    let cur_node_val = cur_node_val.ok_or("cannot find cur_node in leaf fetch block")?;

    let mut cur_inst_val = None;
    let mut cur_tri_val = None;
    for inst in &blk.insts {
        if inst.name() == "v_cndmask_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 3
            && read_op(inst, &v.src[2]) == Some(is_inst_mask)
        {
            let s0 = read_op(inst, &v.src[0]);
            let s1 = read_op(inst, &v.src[1]);
            if s1 == Some(cur_node_val) {
                cur_inst_val = primary_write(inst);
            } else if s0 == Some(cur_node_val) {
                cur_tri_val = primary_write(inst);
            }
        }
    }
    let cur_inst_val = cur_inst_val.ok_or("cannot find cur_inst cndmask in leaf fetch block")?;
    let cur_tri_val = cur_tri_val.ok_or("cannot find cur_tri cndmask in leaf fetch block")?;
    let dw0_vals = expand_forward_in_loop(ir, inst_dwords[0], header, loop_blocks);
    let cur_inst_vals = expand_forward_in_loop(ir, cur_inst_val, header, loop_blocks);
    let cur_tri_vals = expand_forward_in_loop(ir, cur_tri_val, header, loop_blocks);

    Ok(LeafFetchInfo {
        tri_dw12_vals: dw0_vals.clone(),
        dw0_vals,
        cur_inst_vals,
        cur_tri_vals,
    })
}

struct InstanceBlockInfo {
    mask: InstanceMask,
    cull_flags: u32,
    opacity_flags: u32,
    dyn_ray_flags: Option<Value>,
    flags_bfi_val: Value,
}

fn find_instance_block_info(
    ir: &IrIndex<'_>,
    leaf: &LeafFetchInfo,
    loop_blocks: &HashSet<usize>,
) -> Result<InstanceBlockInfo, String> {
    let mut mask = None;
    'mask_search: for &dw0 in &leaf.dw0_vals {
        let Some(uses) = ir.inst_uses.get(&dw0) else { continue };
        for &u in uses {
            if !loop_blocks.contains(&u.0) {
                continue;
            }
            let inst = ir.inst(u);
            let Fields::Valu(v) = &inst.fields else {
                continue;
            };
            match inst.name() {
                "v_lshrrev_b32" if v.src.len() >= 2 => {
                    if let Some(shift) = const_u32(&v.src[0])
                        && (24..=31).contains(&shift)
                        && read_op(inst, &v.src[1]) == Some(dw0)
                    {
                        mask = Some(InstanceMask::Const(1u8 << (shift - 24)));
                        break 'mask_search;
                    }
                }
                "v_and_b32" if v.src.len() >= 2 => {
                    let other = if read_op(inst, &v.src[0]) == Some(dw0) {
                        &v.src[1]
                    } else if read_op(inst, &v.src[1]) == Some(dw0) {
                        &v.src[0]
                    } else {
                        continue;
                    };
                    let imm_opt = const_u32(other)
                        .or_else(|| read_op(inst, other).and_then(|x| ir.const_val(x)));
                    if let Some(imm) = imm_opt {
                        if imm != 0 && (imm & 0x00ff_ffff) == 0 {
                            mask = Some(InstanceMask::Const((imm >> 24) as u8));
                            break 'mask_search;
                        }
                    } else if let Some(sv) = read_op(inst, other) {
                        if let Some(&shl_site) = ir.def_inst.get(&sv) {
                            let shl_inst = ir.inst(shl_site);
                            let shifted = match (shl_inst.name(), &shl_inst.fields) {
                                ("s_lshl_b32", Fields::Sop { src, .. })
                                    if src.len() >= 2 && const_u32(&src[1]) == Some(24) =>
                                {
                                    read_op(shl_inst, &src[0])
                                }
                                ("v_lshlrev_b32", Fields::Valu(sv2))
                                    if sv2.src.len() >= 2 && const_u32(&sv2.src[0]) == Some(24) =>
                                {
                                    read_op(shl_inst, &sv2.src[1])
                                }
                                _ => None,
                            };
                            if let Some(raw) = shifted
                                && !ir.def_block.get(&raw).is_some_and(|b| loop_blocks.contains(b))
                            {
                                mask = Some(InstanceMask::Value(raw));
                                break 'mask_search;
                            }
                        }
                        if !ir.def_block.get(&sv).is_some_and(|b| loop_blocks.contains(b)) {
                            mask = Some(InstanceMask::ValueShr24(sv));
                            break 'mask_search;
                        }
                    }
                }
                "v_cmp_lt_u32" if v.src.len() >= 2 => {
                    if let Some(k) = const_u32(&v.src[0])
                        && read_op(inst, &v.src[1]) == Some(dw0)
                        && k >= 0x00ff_ffff
                        && k.wrapping_add(1).is_power_of_two()
                    {
                        let m = ((!k) >> 24) as u8;
                        if m != 0 {
                            mask = Some(InstanceMask::Const(m));
                            break 'mask_search;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mask = mask.ok_or("cannot determine instance mask in kind==6 block")?;
    let (cull_flags, opacity_flags, dyn_ray_flags, flags_bfi_val) =
        extract_cull_opacity_from_bfi60(ir, loop_blocks)?;

    Ok(InstanceBlockInfo {
        mask,
        cull_flags,
        opacity_flags,
        dyn_ray_flags,
        flags_bfi_val,
    })
}

fn find_instance_block_info_bvh32(
    ir: &IrIndex<'_>,
    leaf: &LeafFetchInfo,
    outer_blocks: &HashSet<usize>,
    inner_blocks: &HashSet<usize>,
) -> Result<InstanceBlockInfo, String> {
    let mut mask = None;
    'mask_search: for &dw0 in &leaf.dw0_vals {
        let Some(uses) = ir.inst_uses.get(&dw0) else { continue };
        for &u in uses {
            if !outer_blocks.contains(&u.0) || inner_blocks.contains(&u.0) {
                continue;
            }
            let inst = ir.inst(u);
            let Fields::Sop { src, .. } = &inst.fields else {
                continue;
            };
            match inst.name() {
                "s_and_b32" if src.len() >= 2 => {
                    let other = if read_op(inst, &src[0]) == Some(dw0) {
                        &src[1]
                    } else if read_op(inst, &src[1]) == Some(dw0) {
                        &src[0]
                    } else {
                        continue;
                    };
                    let imm_opt = const_u32(other)
                        .or_else(|| read_op(inst, other).and_then(|x| ir.const_val(x)));
                    if let Some(imm) = imm_opt {
                        if imm != 0 && (imm & 0x00ff_ffff) == 0 {
                            mask = Some(InstanceMask::Const((imm >> 24) as u8));
                            break 'mask_search;
                        }
                    } else if let Some(sv) = read_op(inst, other) {
                        if let Some(&shl_site) = ir.def_inst.get(&sv) {
                            let shl_inst = ir.inst(shl_site);
                            if shl_inst.name() == "s_lshl_b32"
                                && let Fields::Sop { src: ss, .. } = &shl_inst.fields
                                && ss.len() >= 2
                                && const_u32(&ss[1]) == Some(24)
                                && let Some(raw) = read_op(shl_inst, &ss[0])
                                && !ir.def_block.get(&raw).is_some_and(|b| outer_blocks.contains(b))
                            {
                                mask = Some(InstanceMask::Value(raw));
                                break 'mask_search;
                            }
                        }
                        if !ir.def_block.get(&sv).is_some_and(|b| outer_blocks.contains(b)) {
                            mask = Some(InstanceMask::ValueShr24(sv));
                            break 'mask_search;
                        }
                    }
                }
                "s_cmp_lt_i32" | "s_cmp_ge_i32"
                    if src.len() >= 2
                        && read_op(inst, &src[0]) == Some(dw0)
                        && const_u32(&src[1]) == Some(0) =>
                {
                    mask = Some(InstanceMask::Const(0x80));
                    break 'mask_search;
                }
                "s_cmp_gt_i32" | "s_cmp_le_i32"
                    if src.len() >= 2
                        && const_u32(&src[0]) == Some(0)
                        && read_op(inst, &src[1]) == Some(dw0) =>
                {
                    mask = Some(InstanceMask::Const(0x80));
                    break 'mask_search;
                }
                "s_lshr_b32"
                    if src.len() >= 2
                        && read_op(inst, &src[0]) == Some(dw0)
                        && const_u32(&src[1]).is_some_and(|s| (24..=31).contains(&s)) =>
                {
                    let shift = const_u32(&src[1]).unwrap();
                    let mut m = 1u32 << (shift - 24);
                    if let Some(w) = primary_write(inst)
                        && let Some(wuses) = ir.inst_uses.get(&w)
                    {
                        for &wu in wuses {
                            let wui = ir.inst(wu);
                            if wui.name() == "s_and_b32"
                                && let Fields::Sop { src: ws, .. } = &wui.fields
                                && ws.len() >= 2
                                && let Some(k) = const_u32(&ws[0]).or_else(|| const_u32(&ws[1]))
                            {
                                m = (k << (shift - 24)) & 0xff;
                                break;
                            }
                        }
                    }
                    if m != 0 {
                        mask = Some(InstanceMask::Const(m as u8));
                        break 'mask_search;
                    }
                }
                "s_bfe_u32" if src.len() >= 2 && read_op(inst, &src[0]) == Some(dw0) => {
                    if let Some(imm) = const_u32(&src[1]) {
                        let off = imm & 0x1f;
                        let width = (imm >> 16) & 0x7f;
                        if off >= 24 && (1..=8).contains(&width) {
                            let m = (((1u32 << width) - 1) << (off - 24)) & 0xff;
                            if m != 0 {
                                mask = Some(InstanceMask::Const(m as u8));
                                break 'mask_search;
                            }
                        }
                    }
                }
                "s_bitcmp1_b32" if src.len() >= 2 && read_op(inst, &src[0]) == Some(dw0) => {
                    if let Some(bit) = const_u32(&src[1])
                        && (24..=31).contains(&bit)
                    {
                        mask = Some(InstanceMask::Const(1u8 << (bit - 24)));
                        break 'mask_search;
                    }
                }
                "s_cmp_lt_u32" if src.len() >= 2 && read_op(inst, &src[1]) == Some(dw0) => {
                    let k_opt = const_u32(&src[0])
                        .or_else(|| read_op(inst, &src[0]).and_then(|x| ir.const_val(x)));
                    if let Some(k) = k_opt
                        && k >= 0x00ff_ffff
                        && k.wrapping_add(1).is_power_of_two()
                    {
                        let m = ((!k) >> 24) as u8;
                        if m != 0 {
                            mask = Some(InstanceMask::Const(m));
                            break 'mask_search;
                        }
                    }
                }
                "s_cmp_gt_u32" if src.len() >= 2 && read_op(inst, &src[0]) == Some(dw0) => {
                    let k_opt = const_u32(&src[1])
                        .or_else(|| read_op(inst, &src[1]).and_then(|x| ir.const_val(x)));
                    if let Some(k) = k_opt
                        && k >= 0x00ff_ffff
                        && k.wrapping_add(1).is_power_of_two()
                    {
                        let m = ((!k) >> 24) as u8;
                        if m != 0 {
                            mask = Some(InstanceMask::Const(m));
                            break 'mask_search;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mask = mask.ok_or("cannot determine scalar instance mask in bvh32 outer loop")?;
    let (cull_flags, opacity_flags, dyn_ray_flags, flags_bfi_val) =
        extract_cull_opacity_from_bfi60(ir, outer_blocks)?;

    Ok(InstanceBlockInfo {
        mask,
        cull_flags,
        opacity_flags,
        dyn_ray_flags,
        flags_bfi_val,
    })
}

fn extract_cull_opacity_from_bfi60(
    ir: &IrIndex<'_>,
    loop_blocks: &HashSet<usize>,
) -> Result<(u32, u32, Option<Value>, Value), String> {
    let mut bfi_site = None;
    for &b in loop_blocks {
        for (i, inst) in ir.p.blocks[b].insts.iter().enumerate() {
            if inst.name() == "v_bfi_b32"
                && let Fields::Valu(v) = &inst.fields
                && v.src.len() >= 3
                && const_u32(&v.src[0]) == Some(60)
            {
                bfi_site = Some((b, i));
                break;
            }
        }
    }
    let bfi_site = bfi_site.ok_or("cannot find v_bfi_b32(..., 60, ...) in instance block")?;
    let bfi_inst = ir.inst(bfi_site);
    let Fields::Valu(bfi_v) = &bfi_inst.fields else {
        unreachable!()
    };
    let flags_bfi_val = primary_write(bfi_inst).ok_or("missing bfi dst")?;
    let shl2_val = read_op(bfi_inst, &bfi_v.src[1]).ok_or("missing bfi src1")?;
    let shl2_site = *ir.def_inst.get(&shl2_val).ok_or("no def for bfi src1")?;
    let shl2_inst = ir.inst(shl2_site);
    if shl2_inst.name() != "v_lshlrev_b32" {
        return Err(format!("expected v_lshlrev_b32 feeding bfi 60, got {}", shl2_inst.name()));
    }
    let Fields::Valu(shl2_v) = &shl2_inst.fields else {
        unreachable!()
    };
    let packed_val = read_op(shl2_inst, &shl2_v.src[1]).ok_or("missing shl2 src1")?;
    let packed_site = *ir.def_inst.get(&packed_val).ok_or("no def for packed flags")?;
    let packed_inst = ir.inst(packed_site);

    let (cull_val, opacity_op) = match (packed_inst.name(), &packed_inst.fields) {
        ("v_and_or_b32", Fields::Valu(v)) if v.src.len() >= 3 && const_u32(&v.src[1]) == Some(3) => {
            (read_op(packed_inst, &v.src[0]).ok_or("missing and_or src0")?, v.src[2])
        }
        ("v_or_b32", Fields::Valu(v)) if v.src.len() >= 2 => {
            let mut found = None;
            for (a, b) in [(0, 1), (1, 0)] {
                if let Some(av) = read_op(packed_inst, &v.src[a])
                    && let Some(&and_site) = ir.def_inst.get(&av)
                    && ir.inst(and_site).name() == "v_and_b32"
                    && let Fields::Valu(av2) = &ir.inst(and_site).fields
                    && av2.src.len() >= 2
                {
                    if const_u32(&av2.src[0]) == Some(3)
                        && let Some(cv) = read_op(ir.inst(and_site), &av2.src[1])
                    {
                        found = Some((cv, v.src[b]));
                    } else if const_u32(&av2.src[1]) == Some(3)
                        && let Some(cv) = read_op(ir.inst(and_site), &av2.src[0])
                    {
                        found = Some((cv, v.src[b]));
                    }
                }
            }
            found.ok_or("cannot parse v_or_b32 opacity/cull pattern")?
        }
        _ => return Err(format!("unexpected packed flags op: {}", packed_inst.name())),
    };

    let mut dyn_ray_flags = None;
    let opacity_flags = if let Some(c) = const_u32(&opacity_op) {
        match c {
            0 => ray_flag::NONE,
            4 => ray_flag::FORCE_OPAQUE,
            8 => ray_flag::FORCE_NON_OPAQUE,
            other => return Err(format!("unknown constant opacity bits {other}")),
        }
    } else {
        if let Some(ov) = read_op(packed_inst, &opacity_op)
            && let Some(&cm_site) = ir.def_inst.get(&ov)
            && ir.inst(cm_site).name() == "v_cndmask_b32"
            && let Fields::Valu(cm_v) = &ir.inst(cm_site).fields
            && cm_v.src.len() >= 2
        {
            for op in [&cm_v.src[0], &cm_v.src[1]] {
                if let Some(av) = read_op(ir.inst(cm_site), op)
                    && let Some(&asite) = ir.def_inst.get(&av)
                    && ir.inst(asite).name() == "v_and_b32"
                    && let Fields::Valu(av2) = &ir.inst(asite).fields
                    && av2.src.len() >= 2
                {
                    let inner = if const_u32(&av2.src[0]) == Some(12) {
                        read_op(ir.inst(asite), &av2.src[1])
                    } else if const_u32(&av2.src[1]) == Some(12) {
                        read_op(ir.inst(asite), &av2.src[0])
                    } else {
                        None
                    };
                    if let Some(shv) = inner
                        && let Some(&ssite) = ir.def_inst.get(&shv)
                        && ir.inst(ssite).name() == "v_lshlrev_b32"
                        && let Fields::Valu(sv2) = &ir.inst(ssite).fields
                        && sv2.src.len() >= 2
                        && const_u32(&sv2.src[0]) == Some(2)
                        && let Some(df) = read_op(ir.inst(ssite), &sv2.src[1])
                        && !ir.def_block.get(&df).is_some_and(|b| loop_blocks.contains(b))
                    {
                        dyn_ray_flags = Some(df);
                    }
                }
            }
        }
        ray_flag::NONE
    };

    let cull_site = *ir.def_inst.get(&cull_val).ok_or("no def for cull_val")?;
    let cull_inst = ir.inst(cull_site);
    if cull_inst.name() != "v_mul_i32_i24" {
        return Err(format!("expected v_mul_i32_i24 for cull, got {}", cull_inst.name()));
    }
    let Fields::Valu(cv) = &cull_inst.fields else {
        unreachable!()
    };
    let cull_flags = if let Some(k) = const_u32(&cv.src[0]).or_else(|| const_u32(&cv.src[1])) {
        match k as i32 {
            0 => ray_flag::NONE,
            1 => ray_flag::CULL_BACK_FACING_TRIANGLES,
            -1 => ray_flag::CULL_FRONT_FACING_TRIANGLES,
            other => return Err(format!("unexpected cull multiplier {other}")),
        }
    } else if dyn_ray_flags.is_some() {
        ray_flag::NONE
    } else {
        let mut dyn_cull_flags = None;
        for op in [&cv.src[0], &cv.src[1]] {
            if let Some(mv) = read_op(cull_inst, op)
                && let Some(&msite) = ir.def_inst.get(&mv)
                && ir.inst(msite).name() == "v_max_i32"
                && let Fields::Valu(mv2) = &ir.inst(msite).fields
                && mv2.src.len() >= 2
            {
                let inner = if const_u32(&mv2.src[0]) == Some(u32::MAX) {
                    read_op(ir.inst(msite), &mv2.src[1])
                } else if const_u32(&mv2.src[1]) == Some(u32::MAX) {
                    read_op(ir.inst(msite), &mv2.src[0])
                } else {
                    None
                };
                if let Some(bv) = inner
                    && let Some(&bsite) = ir.def_inst.get(&bv)
                    && ir.inst(bsite).name() == "v_bfe_i32"
                    && let Fields::Valu(bv2) = &ir.inst(bsite).fields
                    && bv2.src.len() >= 3
                    && const_u32(&bv2.src[1]) == Some(4)
                    && const_u32(&bv2.src[2]) == Some(2)
                    && let Some(df) = read_op(ir.inst(bsite), &bv2.src[0])
                    && !ir.def_block.get(&df).is_some_and(|b| loop_blocks.contains(b))
                {
                    dyn_cull_flags = Some(df);
                }
            }
        }
        if let Some(df) = dyn_cull_flags {
            dyn_ray_flags = Some(df);
            ray_flag::NONE
        } else {
            return Err("dynamic cull multiplier not yet supported".to_owned());
        }
    };

    Ok((cull_flags, opacity_flags, dyn_ray_flags, flags_bfi_val))
}

struct TriHitInfo {
    tmin: TMin,
    accept_first_hit: bool,
    cull_non_opaque: bool,
    cull_opaque: bool,
    hit_tri_phi: Option<Value>,
    hit_inst_phi: Option<Value>,
    hit_u_phi: Option<Value>,
    hit_v_phi: Option<Value>,
    hit_ff_phi: Option<Value>,
    callback: Option<Callback>,
    flags_phi: Option<Value>,
    hit_and_cb_blocks: HashSet<usize>,
}

#[allow(clippy::too_many_arguments)]
fn find_triangle_hit_info(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    header: usize,
    _latch: usize,
    loop_blocks: &HashSet<usize>,
    bvh_res: [Value; 4],
    tmax_phi: Option<Value>,
    leaf: &LeafFetchInfo,
    inst_info: &InstanceBlockInfo,
) -> Result<TriHitInfo, String> {
    let p = parts.p;
    let st = parts.st;

    let num_vals = expand_forward_in_loop(ir, bvh_res[0], header, loop_blocks);
    let denom_vals = expand_forward_in_loop(ir, bvh_res[1], header, loop_blocks);
    let u_num_vals = expand_forward_in_loop(ir, bvh_res[2], header, loop_blocks);
    let v_num_vals = expand_forward_in_loop(ir, bvh_res[3], header, loop_blocks);
    let rcp_site = denom_vals
        .iter()
        .find_map(|dv| {
            ir.inst_uses.get(dv).and_then(|uses| {
                uses.iter()
                    .copied()
                    .find(|&s| loop_blocks.contains(&s.0) && ir.inst(s).name() == "v_rcp_f32")
            })
        })
        .ok_or("cannot find v_rcp_f32 of bvh denom in triangle block")?;
    let tri_block = rcp_site.0;
    let rcp_inst = ir.inst(rcp_site);
    let inv_d = primary_write(rcp_inst).ok_or("missing rcp dst")?;

    let mut v_t = None;
    let mut flags_vals_roots: Vec<Value> = Vec::new();
    let mut flags_phi = None;
    for (ii, inst) in p.blocks[tri_block].insts.iter().enumerate() {
        let name = inst.name();
        if matches!(name, "v_mul_legacy_f32" | "v_mul_f32")
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let a = read_op(inst, &v.src[0]);
            let b = read_op(inst, &v.src[1]);
            if (a == Some(inv_d) && b.is_some_and(|x| num_vals.contains(&x)))
                || (b == Some(inv_d) && a.is_some_and(|x| num_vals.contains(&x)))
            {
                v_t = primary_write(inst);
            }
        }
        if name == "v_bfe_i32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 3
            && const_u32(&v.src[1]) == Some(2)
            && const_u32(&v.src[2]) == Some(2)
            && let Some(fv) = read_op(inst, &v.src[0])
        {
            flags_vals_roots.push(fv);
            flags_phi = ir.trace_to_header_phi(fv, header, loop_blocks);
            if let Some(fp) = flags_phi {
                flags_vals_roots.push(fp);
            }
            let _ = ii;
        }
    }
    let v_t = v_t.ok_or("cannot find t = inv_d * num in triangle block")?;
    flags_vals_roots.push(inst_info.flags_bfi_val);

    let is_tmax_val = |tv: Value| {
        tmax_phi.is_some() && ir.trace_to_header_phi(tv, header, loop_blocks) == tmax_phi
    };
    let mut tmin = None;
    let mut tmax_in_tri = None;
    for inst in &p.blocks[tri_block].insts {
        let name = inst.name();
        if !name.starts_with("v_cmp_") || !name.ends_with("_f32") {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else {
            continue;
        };
        if v.src.len() < 2 {
            continue;
        }
        let s0 = read_op(inst, &v.src[0]);
        let s1 = read_op(inst, &v.src[1]);
        match name {
            "v_cmp_gt_f32" if s1 == Some(v_t) => {
                if const_u32(&v.src[0]) == Some(0) {
                    tmin = Some(TMin::Zero);
                } else if let Some(tv) = s0
                    && is_tmax_val(tv)
                {
                    tmax_in_tri = Some(tv);
                }
            }
            "v_cmp_le_f32" if const_u32(&v.src[0]) == Some(0) && s1 == Some(v_t) => {
                tmin = Some(TMin::Zero);
            }
            "v_cmp_lt_f32" if s0 == Some(v_t) => {
                if let Some(tv) = s1 {
                    if is_tmax_val(tv) {
                        tmax_in_tri = Some(tv);
                    } else if !ir.def_block.get(&tv).is_some_and(|b| loop_blocks.contains(b)) {
                        tmin = Some(TMin::Value(tv));
                    }
                } else if const_u32(&v.src[1]) == Some(0) {
                    tmin = Some(TMin::Zero);
                }
            }
            "v_cmp_ge_f32" if s0 == Some(v_t) => {
                if let Some(tv) = s1 {
                    if is_tmax_val(tv) {
                        tmax_in_tri = Some(tv);
                    } else if !ir.def_block.get(&tv).is_some_and(|b| loop_blocks.contains(b)) {
                        tmin = Some(TMin::Value(tv));
                    }
                }
            }
            _ => {}
        }
    }
    let tmin = tmin.ok_or("cannot determine TMin in triangle block")?;

    let tri_accept_block = match st.exits[tri_block] {
        LaneExit::Branch { taken, not_taken, .. } => {
            let is_accept = |b: usize| {
                loop_blocks.contains(&b)
                    && p.blocks[b].insts.iter().any(|inst| {
                        inst.name() == "v_cmpx_ne_u32"
                            || (inst.name() == "v_cmp_lt_f32"
                                && matches!(&inst.fields, Fields::Valu(v) if v.src.len() >= 2 && read_op(inst, &v.src[1]) == Some(inv_d)))
                            || (matches!(inst.name(), "v_mul_f32" | "v_mul_legacy_f32")
                                && matches!(&inst.fields, Fields::Valu(v) if v.src.len() >= 2
                                    && (read_op(inst, &v.src[0]) == Some(inv_d)
                                        || read_op(inst, &v.src[1]) == Some(inv_d))))
                            || (inst.name() == "v_mov_b32"
                                && matches!(&inst.fields, Fields::Valu(v) if v.src.len() == 1 && read_op(inst, &v.src[0]) == Some(v_t)))
                    })
            };
            if is_accept(not_taken) {
                Some(not_taken)
            } else if is_accept(taken) {
                Some(taken)
            } else {
                None
            }
        }
        _ => None,
    };

    let search_blk = tri_accept_block.unwrap_or(tri_block);
    let nonop_idx = p.blocks[search_blk].insts.iter().position(|inst| {
        inst.name() == "v_cmpx_ne_u32"
            && matches!(&inst.fields, Fields::Valu(v) if v.src.len() >= 2 && const_u32(&v.src[0]) == Some(1))
    });

    let scan_end = nonop_idx.unwrap_or(p.blocks[search_blk].insts.len());
    let mut cand_u = None;
    let mut cand_v = None;
    let mut cand_ff = None;
    let mut opaque_sets_state_zero = false;
    for inst in &p.blocks[search_blk].insts[..scan_end] {
        let name = inst.name();
        if matches!(name, "v_mul_legacy_f32" | "v_mul_f32")
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let a = read_op(inst, &v.src[0]);
            let b = read_op(inst, &v.src[1]);
            if (a == Some(inv_d) && b.is_some_and(|x| u_num_vals.contains(&x)))
                || (b == Some(inv_d) && a.is_some_and(|x| u_num_vals.contains(&x)))
            {
                cand_u = primary_write(inst);
            } else if (a == Some(inv_d) && b.is_some_and(|x| v_num_vals.contains(&x)))
                || (b == Some(inv_d) && a.is_some_and(|x| v_num_vals.contains(&x)))
            {
                cand_v = primary_write(inst);
            }
        }
        if name == "v_xor_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
        {
            let is_fe_ff = |op: &Operand| {
                read_op(inst, op)
                    .and_then(|val| ir.def_inst.get(&val).copied())
                    .is_some_and(|s| {
                        let di = ir.inst(s);
                        di.name() == "v_cndmask_b32"
                            && matches!(&di.fields, Fields::Valu(dv) if dv.src.len() >= 2
                                && (const_u32(&dv.src[0]) == Some(0xff)
                                    || const_u32(&dv.src[1]) == Some(0xff)))
                    })
            };
            if is_fe_ff(&v.src[0]) || is_fe_ff(&v.src[1]) {
                cand_ff = primary_write(inst);
            }
        }
        if name == "v_cndmask_b32"
            && let Fields::Valu(v) = &inst.fields
            && v.src.len() >= 2
            && ((const_u32(&v.src[0]) == Some(0) && const_u32(&v.src[1]) == Some(3))
                || (const_u32(&v.src[0]) == Some(3) && const_u32(&v.src[1]) == Some(0)))
            && let Some(w) = primary_write(inst)
            && feeds_latch_state_check(ir, w, loop_blocks)
        {
            opaque_sets_state_zero = true;
        }
    }
    if let Some(ni) = nonop_idx
        && ni > 0
    {
        for inst in &p.blocks[search_blk].insts[ni.saturating_sub(4)..ni] {
            if inst.name() == "v_mov_b32"
                && let Fields::Valu(v) = &inst.fields
                && v.src.len() == 1
                && const_u32(&v.src[0]) == Some(0)
                && let Some(w) = primary_write(inst)
                && feeds_latch_state_check(ir, w, loop_blocks)
            {
                opaque_sets_state_zero = true;
            }
        }
    }

    if nonop_idx.is_none() {
        let mut cull_non_opaque = false;
        let mut cull_opaque = false;
        let check_blks: Vec<usize> = std::iter::once(tri_block)
            .chain(p.blocks[tri_block].preds.iter().copied().filter(|pr| loop_blocks.contains(pr)))
            .collect();
        for cb in check_blks {
            for inst in &p.blocks[cb].insts {
                if inst.name() == "v_and_or_b32"
                    && let Fields::Valu(v) = &inst.fields
                    && v.src.len() >= 3
                    && const_u32(&v.src[1]) == Some(1)
                    && read_op(inst, &v.src[0]).is_some_and(|x| leaf.tri_dw12_vals.contains(&x))
                    && let Some(op_v) = primary_write(inst)
                    && let Some(uses) = ir.inst_uses.get(&op_v)
                {
                    for &u in uses {
                        if u.0 != cb {
                            continue;
                        }
                        let ui = ir.inst(u);
                        if let Fields::Valu(uv) = &ui.fields
                            && uv.src.len() >= 2
                            && (const_u32(&uv.src[0]) == Some(1) || const_u32(&uv.src[1]) == Some(1))
                        {
                            if matches!(ui.name(), "v_cmp_eq_u32" | "v_cmpx_eq_u32") {
                                cull_non_opaque = true;
                            } else if matches!(ui.name(), "v_cmp_ne_u32" | "v_cmpx_ne_u32") {
                                cull_opaque = true;
                            }
                        }
                    }
                }
            }
        }

        let mut hit_tri_phi = None;
        let mut hit_inst_phi = None;
        let mut hit_u_phi = None;
        let mut hit_v_phi = None;
        let mut hit_ff_phi = None;

        for inst in &p.blocks[search_blk].insts {
            let Some(w) = primary_write(inst) else { continue };
            let target_phi = find_updated_header_phi(ir, w, header, loop_blocks);
            let Some(phi_v) = target_phi else { continue };
            if tmax_phi == Some(phi_v) {
                continue;
            }
            let assigned = match (inst.name(), &inst.fields) {
                ("v_mov_b32", Fields::Valu(v)) if v.src.len() == 1 => read_op(inst, &v.src[0]),
                ("v_cndmask_b32", Fields::Valu(v)) if v.src.len() >= 2 => {
                    let s0 = read_op(inst, &v.src[0]);
                    let s1 = read_op(inst, &v.src[1]);
                    if s0.and_then(|x| ir.trace_to_header_phi(x, header, loop_blocks)) == Some(phi_v) {
                        s1
                    } else {
                        s0
                    }
                }
                _ => Some(w),
            };
            let Some(a) = assigned else { continue };
            if leaf.cur_tri_vals.contains(&a) || leaf.cur_tri_vals.contains(&ir.strip_mov(a)) {
                hit_tri_phi = Some(phi_v);
            } else if leaf.cur_inst_vals.contains(&a) || leaf.cur_inst_vals.contains(&ir.strip_mov(a)) {
                hit_inst_phi = Some(phi_v);
            } else if cand_u.is_some_and(|u| a == u || w == u) {
                hit_u_phi = Some(phi_v);
            } else if cand_v.is_some_and(|vv| a == vv || w == vv) {
                hit_v_phi = Some(phi_v);
            } else if cand_ff.is_some_and(|ff| a == ff || w == ff) {
                hit_ff_phi = Some(phi_v);
            }
        }

        let mut hit_and_cb_blocks = HashSet::from([tri_block, search_blk]);
        if let Some(ab) = tri_accept_block {
            hit_and_cb_blocks.insert(ab);
        }
        return Ok(TriHitInfo {
            tmin,
            accept_first_hit: opaque_sets_state_zero,
            cull_non_opaque,
            cull_opaque,
            hit_tri_phi,
            hit_inst_phi,
            hit_u_phi,
            hit_v_phi,
            hit_ff_phi,
            callback: None,
            flags_phi,
            hit_and_cb_blocks,
        });
    }

    let ni = nonop_idx.unwrap();
    let (cb_kind, tri_merge_block, cb_inst_sites) =
        extract_callback_region(p, st, ir, search_blk, ni, loop_blocks)?;

    let mut hit_tri_phi = None;
    let mut hit_inst_phi = None;
    let mut hit_u_phi = None;
    let mut hit_v_phi = None;
    let mut hit_ff_phi = None;

    let merge_start = match &cb_kind {
        CallbackKind::Blocks { .. } => 0,
        CallbackKind::Inline { end, .. } => *end,
    };

    let mut commit_decision = None;
    let mut abort_on_commit = false;

    let tmax_old = tmax_in_tri.or(tmax_phi).unwrap_or(v_t);
    let mut committed_tri_old = None;
    let mut committed_inst_old = None;
    let mut committed_u_old = None;
    let mut committed_v_old = None;
    let mut committed_ff_old = None;

    for &site in cb_inst_sites.iter().rev() {
        let inst = ir.inst(site);
        if inst.name() != "v_cndmask_b32" {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else {
            continue;
        };
        if v.src.len() < 3 {
            continue;
        }
        let Some(w) = primary_write(inst) else { continue };
        let s0 = read_op(inst, &v.src[0]);
        let s1 = read_op(inst, &v.src[1]);
        let Some(mask_val) = read_op(inst, &v.src[2]) else { continue };

        let s0_is_t = s0 == Some(v_t);
        let s1_is_t = s1 == Some(v_t);
        let s0_is_old = s0.is_some_and(|x| x == tmax_old || is_tmax_val(x));
        let s1_is_old = s1.is_some_and(|x| x == tmax_old || is_tmax_val(x));
        if (s1_is_t && s0_is_old) || (s0_is_t && s1_is_old) {
            let invert = s0_is_t;
            commit_decision = Some(CommitDecision::Mask { mask_val, invert });
            break;
        }
        let _ = w;
    }

    let commit_decision = match commit_decision {
        Some(d) => d,
        None => {
            let direct_t = p.blocks[tri_merge_block].insts[merge_start..]
                .iter()
                .any(|inst| {
                    inst.name() == "v_mov_b32"
                        && matches!(&inst.fields, Fields::Valu(v) if v.src.len() == 1 && read_op(inst, &v.src[0]) == Some(v_t))
                });
            if direct_t {
                CommitDecision::Always
            } else {
                CommitDecision::Never
            }
        }
    };

    if let CommitDecision::Mask { mask_val, invert } = commit_decision {
        for &site in &cb_inst_sites {
            let inst = ir.inst(site);
            if inst.name() != "v_cndmask_b32" {
                continue;
            }
            let Fields::Valu(v) = &inst.fields else { continue };
            if v.src.len() < 3 || read_op(inst, &v.src[2]) != Some(mask_val) {
                continue;
            }
            let Some(w) = primary_write(inst) else { continue };
            let (old_op, new_op) = if !invert {
                (&v.src[0], &v.src[1])
            } else {
                (&v.src[1], &v.src[0])
            };
            if const_u32(old_op) == Some(3) && const_u32(new_op) == Some(0) {
                abort_on_commit = true;
                continue;
            }
            let Some(old_v) = read_op(inst, old_op) else { continue };
            let Some(new_v) = read_op(inst, new_op) else { continue };
            let Some(phi_v) = ir.trace_to_header_phi(old_v, header, loop_blocks) else {
                continue;
            };
            if tmax_phi == Some(phi_v) {
                continue;
            }
            let new_stripped = ir.strip_mov(new_v);
            if leaf.cur_tri_vals.contains(&new_v) || leaf.cur_tri_vals.contains(&new_stripped) {
                hit_tri_phi = Some(phi_v);
                committed_tri_old = Some(old_v);
            } else if leaf.cur_inst_vals.contains(&new_v) || leaf.cur_inst_vals.contains(&new_stripped) {
                hit_inst_phi = Some(phi_v);
                committed_inst_old = Some(old_v);
            } else if cand_u.is_some_and(|u| new_v == u || new_stripped == u) {
                hit_u_phi = Some(phi_v);
                committed_u_old = Some(old_v);
            } else if cand_v.is_some_and(|vv| new_v == vv || new_stripped == vv) {
                hit_v_phi = Some(phi_v);
                committed_v_old = Some(old_v);
            } else if cand_ff.is_some_and(|ff| new_v == ff || new_stripped == ff) {
                hit_ff_phi = Some(phi_v);
                committed_ff_old = Some(old_v);
            }
            let _ = w;
        }
    }

    for inst in &p.blocks[tri_merge_block].insts[merge_start..] {
        if inst.name() != "v_mov_b32" {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else { continue };
        if v.src.len() != 1 {
            continue;
        }
        let Some(w) = primary_write(inst) else { continue };
        let Some(phi_v) = find_updated_header_phi(ir, w, header, loop_blocks) else {
            continue;
        };
        if tmax_phi == Some(phi_v) {
            continue;
        }
        let Some(src_v) = read_op(inst, &v.src[0]) else { continue };
        let check_val = |x: Value| {
            let xs = ir.strip_mov(x);
            if leaf.cur_tri_vals.contains(&x) || leaf.cur_tri_vals.contains(&xs) {
                return Some(0u8);
            }
            if leaf.cur_inst_vals.contains(&x) || leaf.cur_inst_vals.contains(&xs) {
                return Some(1u8);
            }
            if cand_u.is_some_and(|u| xs == u) {
                return Some(2u8);
            }
            if cand_v.is_some_and(|vv| xs == vv) {
                return Some(3u8);
            }
            if cand_ff.is_some_and(|ff| xs == ff) {
                return Some(4u8);
            }
            None
        };
        let mut kind = check_val(src_v);
        if kind.is_none()
            && let Some(&(pb, pi)) = ir.def_phi.get(&src_v)
            && pb == tri_merge_block
        {
            for &arg in &p.blocks[pb].phis[pi].args {
                if let Some(k) = check_val(arg) {
                    kind = Some(k);
                    break;
                }
            }
        }
        match kind {
            Some(0) => {
                hit_tri_phi.get_or_insert(phi_v);
            }
            Some(1) => {
                hit_inst_phi.get_or_insert(phi_v);
            }
            Some(2) => {
                hit_u_phi.get_or_insert(phi_v);
            }
            Some(3) => {
                hit_v_phi.get_or_insert(phi_v);
            }
            Some(4) => {
                hit_ff_phi.get_or_insert(phi_v);
            }
            _ => {}
        }
    }

    let cb_block_set: HashSet<usize> = match &cb_kind {
        CallbackKind::Blocks { blocks, .. } => blocks.iter().copied().collect(),
        CallbackKind::Inline { block, .. } => HashSet::from([*block]),
    };
    let cb_site_set: HashSet<Site> = cb_inst_sites.iter().copied().collect();
    let mut prebound_lanes = Vec::new();
    let mut prebound_mask_phis = Vec::new();
    let mut seen_lanes = HashSet::new();
    let mut seen_phis = HashSet::new();
    let mut collect_bool_atoms = |b: Bool| {
        for atom in st.bools.support(b) {
            match atom {
                Atom::Lane(lv) => {
                    if seen_lanes.insert(lv)
                        && let Some(&site) = ir.def_inst.get(&lv)
                        && loop_blocks.contains(&site.0)
                        && !cb_site_set.contains(&site)
                    {
                        let val = eval_pre_callback_lane_bit(
                            ir,
                            site,
                            inv_d,
                            v_t,
                            tmax_phi,
                            header,
                            loop_blocks,
                        );
                        prebound_lanes.push((lv, val));
                    }
                }
                Atom::Phi(id) => {
                    if seen_phis.insert(id)
                        && let Some(&(pb, _)) = ir.def_phi.get(&id)
                        && loop_blocks.contains(&pb)
                        && (!cb_block_set.contains(&pb)
                            || matches!(cb_kind, CallbackKind::Inline { .. }))
                    {
                        prebound_mask_phis.push(id);
                    }
                }
                _ => {}
            }
        }
    };
    match &cb_kind {
        CallbackKind::Blocks { blocks, .. } => {
            for &b in blocks {
                for i in 0..p.blocks[b].insts.len() {
                    if let Some(g) = st.guards[b][i] {
                        collect_bool_atoms(g);
                    }
                }
                if let LaneExit::Branch { when, .. } = st.exits[b] {
                    collect_bool_atoms(when);
                }
                for phi in &p.blocks[b].phis {
                    if let Some(masks) = st.phi_masks.get(&phi.value) {
                        for &m in masks {
                            collect_bool_atoms(m);
                        }
                    }
                }
            }
        }
        CallbackKind::Inline { block, start, end } => {
            for i in *start..*end {
                if let Some(g) = st.guards[*block][i] {
                    collect_bool_atoms(g);
                }
            }
        }
    }
    for &site in &cb_inst_sites {
        let inst = ir.inst(site);
        for &(_, rv) in &inst.reads {
            if let Some(&b) = st.masks.get(&rv) {
                collect_bool_atoms(b);
            }
            if let Some(&lo) = st.highs.get(&rv)
                && let Some(&b) = st.masks.get(&lo)
            {
                collect_bool_atoms(b);
            }
        }
    }
    if let CommitDecision::Mask { mask_val, .. } = commit_decision
        && let Some(&b) = st.masks.get(&mask_val)
    {
        collect_bool_atoms(b);
    }

    let mut dead_old_dsts = Vec::new();
    let mut seen_old = HashSet::new();
    for &site in &cb_inst_sites {
        let inst = ir.inst(site);
        for &(reg, rv) in &inst.reads {
            if matches!(reg, Reg::S(_)) || reg == Reg::Scc || is_explicit_read(inst, reg) {
                continue;
            }
            if !seen_old.insert(rv) {
                continue;
            }
            let in_skipped_loop = ir
                .def_inst
                .get(&rv)
                .is_some_and(|s| loop_blocks.contains(&s.0) && !cb_site_set.contains(s))
                || ir.def_phi.get(&rv).is_some_and(|&(pb, _)| {
                    loop_blocks.contains(&pb)
                        && (!cb_block_set.contains(&pb)
                            || matches!(cb_kind, CallbackKind::Inline { .. }))
                });
            if in_skipped_loop {
                dead_old_dsts.push(rv);
            }
        }
    }

    let mut cand_flags_set: HashSet<Value> = HashSet::new();
    for root in flags_vals_roots {
        cand_flags_set.extend(expand_forward_in_loop(ir, root, header, loop_blocks));
    }

    let mut already_bound: HashSet<Value> = HashSet::new();
    already_bound.insert(v_t);
    already_bound.insert(inv_d);
    already_bound.insert(tmax_old);
    for v in [
        cand_u,
        cand_v,
        cand_ff,
        committed_tri_old,
        committed_inst_old,
        committed_u_old,
        committed_v_old,
        committed_ff_old,
        tmax_phi,
        hit_tri_phi,
        hit_inst_phi,
        hit_u_phi,
        hit_v_phi,
        hit_ff_phi,
        flags_phi,
    ]
    .into_iter()
    .flatten()
    {
        already_bound.insert(v);
    }
    already_bound.extend(leaf.cur_tri_vals.iter().copied());
    already_bound.extend(leaf.cur_inst_vals.iter().copied());
    already_bound.extend(cand_flags_set.iter().copied());

    let mut forwarded_in_loop_vals = Vec::new();
    let mut seen_fwd = HashSet::new();
    for &site in &cb_inst_sites {
        let inst = ir.inst(site);
        for &(reg, rv) in &inst.reads {
            if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1)
                || reg == Reg::Scc
                || !is_explicit_read(inst, reg)
                || st.masks.contains_key(&rv)
                || st.highs.contains_key(&rv)
                || already_bound.contains(&rv)
            {
                continue;
            }
            if !seen_fwd.insert(rv) {
                continue;
            }
            let is_inner_phi = ir.def_phi.get(&rv).is_some_and(|&(pb, _)| {
                loop_blocks.contains(&pb)
                    && pb != header
                    && (!cb_block_set.contains(&pb)
                        || matches!(cb_kind, CallbackKind::Inline { .. }))
            });
            if !is_inner_phi {
                continue;
            }
            if let Some((src_v, _)) = ir.trace_ray_input(rv, header, loop_blocks)
                && src_v != rv
                && !already_bound.contains(&src_v)
            {
                forwarded_in_loop_vals.push((rv, src_v));
            }
        }
    }

    let cand_flags: Vec<Value> = cand_flags_set.into_iter().collect();
    let callback = Callback {
        kind: cb_kind,
        cand_t: v_t,
        cand_inv_d: Some(inv_d),
        cand_u,
        cand_v,
        cand_ff,
        cand_tris: leaf.cur_tri_vals.iter().copied().collect(),
        cand_insts: leaf.cur_inst_vals.iter().copied().collect(),
        cand_flags,
        committed_t_old: tmax_old,
        committed_tri_old,
        committed_inst_old,
        committed_u_old,
        committed_v_old,
        committed_ff_old,
        commit_decision,
        abort_on_commit,
        prebound_lanes,
        prebound_mask_phis,
        dead_old_dsts,
        forwarded_in_loop_vals,
    };

    let mut hit_and_cb_blocks = HashSet::from([tri_block, search_blk, tri_merge_block]);
    if let Some(ab) = tri_accept_block {
        hit_and_cb_blocks.insert(ab);
    }
    hit_and_cb_blocks.extend(cb_block_set.iter().copied());

    Ok(TriHitInfo {
        tmin,
        accept_first_hit: opaque_sets_state_zero,
        cull_non_opaque: false,
        cull_opaque: false,
        hit_tri_phi,
        hit_inst_phi,
        hit_u_phi,
        hit_v_phi,
        hit_ff_phi,
        callback: Some(callback),
        flags_phi,
        hit_and_cb_blocks,
    })
}

fn eval_pre_callback_lane_bit(
    ir: &IrIndex<'_>,
    site: Site,
    inv_d: Value,
    v_t: Value,
    tmax_phi: Option<Value>,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> PreboundLane {
    let inst = ir.inst(site);
    let name = inst.name();
    let Fields::Valu(v) = &inst.fields else {
        return PreboundLane::Const(true);
    };
    let s0 = v.src.first().and_then(|o| read_op(inst, o));
    let s1 = v.src.get(1).and_then(|o| read_op(inst, o));
    let c0 = v.src.first().and_then(const_u32);
    let c1 = v.src.get(1).and_then(const_u32);
    let is_tmax_val = |x: Value| {
        tmax_phi.is_some() && ir.trace_to_header_phi(x, header, loop_blocks) == tmax_phi
    };
    match name {
        "v_cmp_lt_f32" if c0 == Some(0) && s1 == Some(inv_d) => PreboundLane::CandFrontFace,
        "v_cmpx_eq_u32" | "v_cmpx_gt_u32" | "v_cmpx_ne_u32" | "v_cmp_ne_u32" => {
            PreboundLane::Const(true)
        }
        "v_cmp_lt_i32" if c0 == Some(u32::MAX) => PreboundLane::Const(true),
        "v_cmp_ge_i32" if c1 == Some(0) => PreboundLane::Const(true),
        "v_cmp_gt_i32" => PreboundLane::Const(false),
        "v_cmp_gt_f32" => {
            if c0 == Some(0) && s1 == Some(v_t) {
                PreboundLane::Const(false)
            } else {
                PreboundLane::Const(true)
            }
        }
        "v_cmp_le_f32" => {
            if c0 == Some(0) && s1 == Some(v_t) {
                PreboundLane::Const(true)
            } else {
                PreboundLane::Const(false)
            }
        }
        "v_cmp_lt_f32" => {
            if s0 == Some(v_t) && s1.is_some_and(is_tmax_val) {
                PreboundLane::Const(true)
            } else {
                PreboundLane::Const(false)
            }
        }
        "v_cmp_ge_f32" => {
            if s0 == Some(v_t) && s1.is_some_and(is_tmax_val) {
                PreboundLane::Const(false)
            } else if c1 == Some(0) || s0 == Some(v_t) {
                PreboundLane::Const(true)
            } else {
                PreboundLane::Const(false)
            }
        }
        _ => PreboundLane::Const(true),
    }
}

fn feeds_latch_state_check(ir: &IrIndex<'_>, start: Value, loop_blocks: &HashSet<usize>) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if matches!(ui.name(), "v_cmpx_ne_u32" | "v_cmp_ne_u32")
                    && matches!(&ui.fields, Fields::Valu(val) if val.src.len() >= 2 && const_u32(&val.src[0]) == Some(3))
                {
                    return true;
                }
                if matches!(ui.name(), "v_mov_b32" | "v_cndmask_b32")
                    && let Some(w) = primary_write(ui)
                {
                    work.push(w);
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if loop_blocks.contains(&pb) {
                    work.push(ir.p.blocks[pb].phis[pi].value);
                }
            }
        }
    }
    false
}

fn find_updated_header_phi(
    ir: &IrIndex<'_>,
    start: Value,
    header: usize,
    loop_blocks: &HashSet<usize>,
) -> Option<Value> {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if pb == header {
                    return Some(ir.p.blocks[pb].phis[pi].value);
                }
                if loop_blocks.contains(&pb) {
                    work.push(ir.p.blocks[pb].phis[pi].value);
                }
            }
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if matches!(ui.name(), "v_mov_b32" | "v_cndmask_b32")
                    && let Some(w) = primary_write(ui)
                {
                    work.push(w);
                }
            }
        }
    }
    None
}

fn extract_callback_region(
    p: &Program,
    st: &crate::structure::Structured,
    ir: &IrIndex<'_>,
    search_blk: usize,
    ni: usize,
    loop_blocks: &HashSet<usize>,
) -> Result<(CallbackKind, usize, Vec<Site>), String> {
    let blk = &p.blocks[search_blk];
    if ni + 2 == blk.insts.len() && blk.insts[ni + 1].name() == "s_cbranch_execz" {
        let LaneExit::Branch { taken, not_taken, .. } = st.exits[search_blk] else {
            return Err("non-opaque branch exit is not LaneExit::Branch".to_owned());
        };
        let crate::ir::Exit::Branch { taken: raw_taken, not_taken: raw_not_taken } = blk.exit else {
            return Err("raw exit of non-opaque block is not Branch".to_owned());
        };
        let _ = (taken, not_taken);
        let merge_block = raw_taken;
        let cb_entry = raw_not_taken;
        if !loop_blocks.contains(&cb_entry) || !loop_blocks.contains(&merge_block) {
            return Err("callback entry or merge outside loop".to_owned());
        }
        let mut cb_set = HashSet::new();
        let mut work = vec![cb_entry];
        while let Some(b) = work.pop() {
            if b == merge_block || !cb_set.insert(b) {
                continue;
            }
            if !loop_blocks.contains(&b) {
                return Err(format!("callback block B{b} escapes loop"));
            }
            match st.exits[b] {
                LaneExit::Jump(t) => work.push(t),
                LaneExit::Branch { taken: t, not_taken: f, .. } => {
                    work.push(t);
                    work.push(f);
                }
                _ => return Err(format!("callback block B{b} has unsupported exit")),
            }
        }
        let mut blocks: Vec<usize> = cb_set.into_iter().collect();
        blocks.sort_by_key(|&b| ir.rpo[b]);
        let mut sites = Vec::new();
        for &b in &blocks {
            for i in 0..p.blocks[b].insts.len() {
                sites.push((b, i));
            }
        }
        return Ok((
            CallbackKind::Blocks {
                blocks,
                merge_block,
            },
            merge_block,
            sites,
        ));
    }

    if ni + 1 == blk.insts.len()
        && let crate::ir::Exit::Jump(cb_entry) = blk.exit
        && loop_blocks.contains(&cb_entry)
    {
        let saved_reg = blk.insts[..ni].iter().rev().find_map(|ins| {
            if matches!(
                ins.name(),
                "s_mov_b32" | "s_mov_b64" | "s_and_saveexec_b32" | "s_and_saveexec_b64"
            ) && ins.reads.iter().any(|&(r, _)| r == Reg::S(EXEC))
            {
                ins.writes.iter().find_map(|&(r, _)| match r {
                    Reg::S(sr) if sr != EXEC && sr != EXEC + 1 => Some(sr),
                    _ => None,
                })
            } else {
                None
            }
        });
        if let Some(saved_sr) = saved_reg {
            let is_restore_block = |b: usize| -> bool {
                p.blocks[b].insts.iter().any(|ins| {
                    matches!(ins.name(), "s_mov_b32" | "s_mov_b64")
                        && ins.writes.iter().any(|&(r, _)| r == Reg::S(EXEC))
                        && ins.reads.iter().any(|&(r, _)| r == Reg::S(saved_sr))
                })
            };
            let mut merge_found: Option<usize> = None;
            let mut cb_set = HashSet::new();
            let mut work = vec![cb_entry];
            let mut ok = true;
            while let Some(b) = work.pop() {
                if !loop_blocks.contains(&b) {
                    ok = false;
                    break;
                }
                if is_restore_block(b) {
                    match merge_found {
                        None => merge_found = Some(b),
                        Some(prev) if prev == b => {}
                        Some(_) => {
                            ok = false;
                            break;
                        }
                    }
                    continue;
                }
                if !cb_set.insert(b) {
                    continue;
                }
                match st.exits[b] {
                    LaneExit::Jump(t) => work.push(t),
                    LaneExit::Branch { taken: t, not_taken: f, .. } => {
                        work.push(t);
                        work.push(f);
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok
                && let Some(merge_block) = merge_found
                && !cb_set.is_empty()
            {
                let mut blocks: Vec<usize> = cb_set.into_iter().collect();
                blocks.sort_by_key(|&b| ir.rpo[b]);
                let mut sites = Vec::new();
                for &b in &blocks {
                    for i in 0..p.blocks[b].insts.len() {
                        sites.push((b, i));
                    }
                }
                return Ok((
                    CallbackKind::Blocks {
                        blocks,
                        merge_block,
                    },
                    merge_block,
                    sites,
                ));
            }
        }
    }

    let end = (ni + 1..blk.insts.len())
        .find(|&i| {
            let inst = &blk.insts[i];
            matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst.writes.iter().any(|&(r, _)| r == Reg::S(EXEC))
        })
        .ok_or("cannot find exec restore ending inline non-opaque callback")?;
    let sites: Vec<Site> = (ni + 1..end).map(|i| (search_blk, i)).collect();
    Ok((
        CallbackKind::Inline {
            block: search_blk,
            start: ni + 1,
            end,
        },
        search_blk,
        sites,
    ))
}

fn callback_sites(p: &Program, cb: &Callback) -> Vec<Site> {
    match &cb.kind {
        CallbackKind::Blocks { blocks, .. } => blocks
            .iter()
            .flat_map(|&b| (0..p.blocks[b].insts.len()).map(move |i| (b, i)))
            .collect(),
        CallbackKind::Inline { block, start, end } => {
            (*start..*end).map(|i| (*block, i)).collect()
        }
    }
}

fn is_explicit_read(inst: &Inst, reg: Reg) -> bool {
    let op_reads = |op: &Operand| match (*op, reg) {
        (Operand::Vector { reg: r, dwords }, Reg::V(q)) => q >= r && q < r + u16::from(dwords),
        (Operand::Scalar { code: c, dwords }, Reg::S(q)) if c != crate::gfx10::NULL => {
            q >= c && q < c + dwords
        }
        _ => false,
    };
    let name = inst.name();
    let rmw = matches!(
        name,
        "v_fmac_f32" | "v_mac_f32" | "v_fmac_f16" | "v_dot2c_f32_f16" | "v_dot4c_i32_i8"
    ) || name.contains("atomic")
        || name.contains("wrxchg")
        || name.contains("inc_rtn")
        || name.contains("dec_rtn")
        || name.contains("movrel")
        || name.contains("swaprel");
    match &inst.fields {
        Fields::Valu(v) => {
            v.src.iter().any(op_reads) || (rmw && v.dst.as_ref().is_some_and(op_reads))
        }
        Fields::Sop { src, .. } => src.iter().any(op_reads),
        Fields::Smem { base, soffset, data, .. } => {
            op_reads(base)
                || op_reads(soffset)
                || (name.contains("store") && data.as_ref().is_some_and(op_reads))
        }
        Fields::Flat { addr, data, saddr, .. } => {
            addr.as_ref().is_some_and(op_reads)
                || saddr.as_ref().is_some_and(op_reads)
                || data.as_ref().is_some_and(op_reads)
        }
        Fields::Buffer { data, addr, rsrc, soffset, .. } => {
            op_reads(addr)
                || op_reads(rsrc)
                || op_reads(soffset)
                || ((name.contains("store") || name.contains("atomic"))
                    && data.as_ref().is_some_and(op_reads))
        }
        Fields::Image { data, addr, rsrc, sampler, .. } => {
            addr.iter().any(op_reads)
                || op_reads(rsrc)
                || sampler.as_ref().is_some_and(op_reads)
                || ((name.contains("store") || name.contains("atomic")) && op_reads(data))
        }
        Fields::Ds { addr, data, .. } => {
            addr.as_ref().is_some_and(op_reads) || data.iter().any(op_reads)
        }
        Fields::Vintrp { src, .. } => op_reads(src),
        Fields::Exp { src, .. } => src.iter().flatten().any(op_reads),
        Fields::Sopp { .. } => false,
    }
}

fn is_lane_mask_only_read(
    st: &crate::structure::Structured,
    inst: &Inst,
    reg: Reg,
    val: Value,
) -> bool {
    let is_mask_val = st.masks.contains_key(&val) || st.highs.contains_key(&val);
    if !is_mask_val {
        return false;
    }
    let name = inst.name();
    if matches!(name, "v_cndmask_b32" | "v_add_co_ci_u32" | "v_sub_co_ci_u32" | "v_subrev_co_ci_u32")
        && let Fields::Valu(v) = &inst.fields
        && let Some(op) = v.src.get(2)
        && matches!((*op, reg), (Operand::Scalar { code, dwords }, Reg::S(q)) if q >= code && q < code + dwords)
    {
        return true;
    }
    if matches!(
        name,
        "s_mov_b32"
            | "s_mov_b64"
            | "s_and_b32"
            | "s_and_b64"
            | "s_or_b32"
            | "s_or_b64"
            | "s_xor_b32"
            | "s_xor_b64"
            | "s_andn2_b32"
            | "s_andn2_b64"
            | "s_orn2_b32"
            | "s_orn2_b64"
            | "s_nand_b32"
            | "s_nand_b64"
            | "s_nor_b32"
            | "s_nor_b64"
            | "s_xnor_b32"
            | "s_xnor_b64"
            | "s_not_b32"
            | "s_not_b64"
            | "s_and_saveexec_b32"
            | "s_and_saveexec_b64"
            | "s_or_saveexec_b32"
            | "s_or_saveexec_b64"
            | "s_xor_saveexec_b32"
            | "s_xor_saveexec_b64"
            | "s_andn2_saveexec_b32"
            | "s_andn2_saveexec_b64"
            | "s_andn2_wrexec_b32"
            | "s_andn2_wrexec_b64"
            | "s_cselect_b32"
            | "s_cselect_b64"
            | "s_wqm_b32"
            | "s_wqm_b64"
    ) {
        let all_mask_writes = inst.writes.iter().all(|&(r, w)| {
            matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1)
                || r == Reg::Scc
                || st.masks.contains_key(&w)
                || st.highs.contains_key(&w)
        });
        if all_mask_writes {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClauseSet(Vec<(Bool, bool)>);

impl ClauseSet {
    fn from_pair(a: Bool, b: Bool) -> Self {
        let mut v = Vec::with_capacity(2);
        if a != Bool::TRUE {
            v.push((a, true));
        }
        if b != Bool::TRUE && b != a {
            v.push((b, true));
        }
        Self(v)
    }

    fn with_lit(&self, b: Bool, pol: bool) -> Self {
        if b == Bool::TRUE && pol {
            return self.clone();
        }
        if self.0.contains(&(b, pol)) || self.0.len() >= 12 {
            return self.clone();
        }
        let mut v = self.0.clone();
        v.push((b, pol));
        Self(v)
    }

    fn meets_with(
        &self,
        st: &crate::structure::Structured,
        extra: &[(Bool, bool)],
        meets: &mut crate::structure::Meets,
    ) -> bool {
        let mut all = Vec::with_capacity(self.0.len() + extra.len());
        all.extend_from_slice(&self.0);
        for &(b, p) in extra {
            if !(b == Bool::TRUE && p) {
                all.push((b, p));
            }
        }
        if all.is_empty() {
            return true;
        }
        st.bools.meet_seen(&all, meets)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ObsState {
    Disj(Vec<ClauseSet>),
    Any,
}

impl ObsState {
    fn single(cs: ClauseSet) -> Self {
        if cs.0.is_empty() {
            Self::Any
        } else {
            Self::Disj(vec![cs])
        }
    }

    fn merge_clause(&mut self, cs: ClauseSet) -> bool {
        if cs.0.is_empty() {
            if matches!(self, Self::Any) {
                return false;
            }
            *self = Self::Any;
            return true;
        }
        match self {
            Self::Any => false,
            Self::Disj(sets) => {
                if sets.contains(&cs) {
                    return false;
                }
                if sets.len() >= 16 {
                    *self = Self::Any;
                    return true;
                }
                sets.push(cs);
                true
            }
        }
    }
}

fn compute_live_outside(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    loop_blocks: &HashSet<usize>,
    other_skipped: &HashSet<usize>,
    other_dead_sites: &HashSet<Site>,
    other_seeds: &[(Value, usize)],
) -> HashSet<Value> {
    let mut obs: HashMap<Value, ObsState> = HashMap::new();
    let mut work: Vec<Value> = Vec::new();
    let mut meets = crate::structure::Meets::default();

    let mark = |obs: &mut HashMap<Value, ObsState>, work: &mut Vec<Value>, val: Value, cs: ClauseSet| {
        match obs.get_mut(&val) {
            None => {
                obs.insert(val, ObsState::single(cs));
                work.push(val);
            }
            Some(prev) => {
                if prev.merge_clause(cs) {
                    work.push(val);
                }
            }
        }
    };

    for &(sv, sb) in other_seeds {
        if !loop_blocks.contains(&sb) && ir.rpo[sb] != usize::MAX {
            mark(&mut obs, &mut work, sv, ClauseSet::from_pair(st.reach[sb], Bool::TRUE));
        }
    }
    for (b, block) in ir.p.blocks.iter().enumerate() {
        if loop_blocks.contains(&b) || other_skipped.contains(&b) || ir.rpo[b] == usize::MAX {
            continue;
        }
        let reach = st.reach[b];
        for (i, inst) in block.insts.iter().enumerate() {
            if other_dead_sites.contains(&(b, i)) {
                continue;
            }
            if matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst.writes.iter().all(|&(r, _)| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1))
            {
                continue;
            }
            let guard = st.guards[b][i].unwrap_or(Bool::TRUE);
            let cs = ClauseSet::from_pair(reach, guard);
            for &(reg, val) in &inst.reads {
                if matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) || reg == Reg::Scc {
                    continue;
                }
                if is_lane_mask_only_read(st, inst, reg, val) {
                    continue;
                }
                if is_explicit_read(inst, reg) {
                    mark(&mut obs, &mut work, val, cs.clone());
                }
            }
        }
    }

    while let Some(v) = work.pop() {
        let Some(v_obs) = obs.get(&v).cloned() else { continue };
        if ir.def_block.get(&v).is_some_and(|b| loop_blocks.contains(b)) {
            continue;
        }
        if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            let block = &ir.p.blocks[pb];
            let phi = &block.phis[pi];
            if st.masks.contains_key(&v) || st.highs.contains_key(&v) {
                continue;
            }
            for (&pred, &arg) in block.preds.iter().zip(&phi.args) {
                if ir.rpo[pred] == usize::MAX {
                    continue;
                }
                let mut edge_extra = Vec::with_capacity(2);
                if st.reach[pred] != Bool::TRUE {
                    edge_extra.push((st.reach[pred], true));
                }
                match st.exits[pred] {
                    LaneExit::Branch { when, taken, not_taken } if taken == pb && not_taken != pb => {
                        if when != Bool::TRUE {
                            edge_extra.push((when, true));
                        }
                    }
                    LaneExit::Branch { when, taken, not_taken } if not_taken == pb && taken != pb => {
                        edge_extra.push((when, false));
                    }
                    _ => {}
                }
                let forward = ir.rpo[pred] < ir.rpo[pb];
                match &v_obs {
                    ObsState::Any => {
                        if edge_extra.is_empty() || st.bools.meet_seen(&edge_extra, &mut meets) {
                            mark(&mut obs, &mut work, arg, ClauseSet(edge_extra));
                        }
                    }
                    ObsState::Disj(sets) => {
                        for cs in sets {
                            if !cs.meets_with(st, &edge_extra, &mut meets) {
                                continue;
                            }
                            let prop = if forward {
                                cs.clone()
                            } else {
                                ClauseSet(edge_extra.clone())
                            };
                            mark(&mut obs, &mut work, arg, prop);
                        }
                    }
                }
            }
        } else if let Some(&site) = ir.def_inst.get(&v) {
            let Some(def_g) = st.guards[site.0][site.1] else {
                continue;
            };
            let inst = ir.inst(site);
            let mut old_vals = Vec::new();
            for &(wreg, wval) in &inst.writes {
                if wval == v
                    && let Some(old_v) = inst.read(wreg)
                    && !is_explicit_read(inst, wreg)
                {
                    old_vals.push(old_v);
                }
            }
            if old_vals.is_empty() {
                continue;
            }
            match &v_obs {
                ObsState::Any => {
                    let cs = ClauseSet(vec![(def_g, false)]);
                    for old_v in old_vals {
                        mark(&mut obs, &mut work, old_v, cs.clone());
                    }
                }
                ObsState::Disj(sets) => {
                    for cs in sets {
                        if !cs.meets_with(st, &[(def_g, false)], &mut meets) {
                            continue;
                        }
                        let next_cs = cs.with_lit(def_g, false);
                        for &old_v in &old_vals {
                            mark(&mut obs, &mut work, old_v, next_cs.clone());
                        }
                    }
                }
            }
        }
    }

    obs.into_keys().collect()
}

#[allow(clippy::too_many_arguments)]
fn classify_live_outs(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    header: usize,
    _latch: usize,
    _exit: usize,
    loop_blocks: &HashSet<usize>,
    other_skipped: &HashSet<usize>,
    other_dead_sites: &HashSet<Site>,
    other_seeds: &[(Value, usize)],
    tmax_phi: Option<Value>,
    tri: &TriHitInfo,
) -> Result<
    (
        Vec<(Value, LiveOutKind, Option<Value>)>,
        Vec<Accumulator>,
        HashSet<Value>,
        HashSet<Value>,
    ),
    String,
> {
    let p = ir.p;
    let live_outside = compute_live_outside(
        ir,
        st,
        loop_blocks,
        other_skipped,
        other_dead_sites,
        other_seeds,
    );

    let mut live_out_vals: BTreeSet<Value> = BTreeSet::new();
    let mut dead_phi_args: BTreeSet<Value> = BTreeSet::new();
    for &b in loop_blocks {
        for phi in &p.blocks[b].phis {
            if matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                continue;
            }
            if live_outside.contains(&phi.value) {
                live_out_vals.insert(phi.value);
            } else if is_used_outside(ir, phi.value, loop_blocks) {
                dead_phi_args.insert(phi.value);
            }
        }
        for inst in &p.blocks[b].insts {
            for &(r, w) in &inst.writes {
                if matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1) || r == Reg::Scc {
                    continue;
                }
                if live_outside.contains(&w) {
                    live_out_vals.insert(w);
                } else if is_used_outside(ir, w, loop_blocks) {
                    dead_phi_args.insert(w);
                }
            }
        }
    }

    let mut live_outs: Vec<(Value, LiveOutKind, Option<Value>)> = Vec::new();
    let mut accumulators: Vec<Accumulator> = Vec::new();
    let mut acc_by_phi: HashMap<Value, usize> = HashMap::new();
    let mut committed_inst_vals: HashSet<Value> = HashSet::new();
    let mut committed_tri_vals: HashSet<Value> = HashSet::new();

    let back_edge_indices: Vec<usize> = p.blocks[header]
        .preds
        .iter()
        .enumerate()
        .filter(|&(_, q)| loop_blocks.contains(q))
        .map(|(i, _)| i)
        .collect();
    if back_edge_indices.is_empty() {
        return Err("no back-edge pred in header preds".to_owned());
    }
    let mut back_to_header_phi: HashMap<Value, Value> = HashMap::new();
    for phi in &p.blocks[header].phis {
        for &bi in &back_edge_indices {
            back_to_header_phi.insert(phi.args[bi], phi.value);
        }
        back_to_header_phi.insert(phi.value, phi.value);
    }

    let is_iter_inst = |v: Value| -> bool {
        let vs = ir.strip_mov(v);
        let Some(&site) = ir.def_inst.get(&vs) else {
            return false;
        };
        let inst = ir.inst(site);
        if inst.name() == "v_cndmask_b32"
            && let Fields::Valu(val) = &inst.fields
            && val.src.len() >= 2
            && const_u32(&val.src[0]) == Some(0)
            && const_u32(&val.src[1]) == Some(u32::MAX)
        {
            return true;
        }
        if inst.name() == "s_add_i32"
            && let Fields::Sop { src, .. } = &inst.fields
            && src.len() >= 2
            && const_u32(&src[1]) == Some(1)
        {
            return true;
        }
        if inst.name() == "v_add_nc_u32"
            && let Fields::Valu(val) = &inst.fields
            && val.src.len() >= 2
            && (const_u32(&val.src[0]) == Some(1) || const_u32(&val.src[1]) == Some(1))
        {
            return true;
        }
        false
    };
    let cb_site_set: HashSet<Site> = tri
        .callback
        .as_ref()
        .map(|cb| callback_sites(p, cb).into_iter().collect())
        .unwrap_or_default();
    let mut iter_counter_phis: HashSet<Value> = HashSet::new();
    for phi in &p.blocks[header].phis {
        if back_edge_indices
            .iter()
            .any(|&bi| is_iter_inst(phi.args[bi]))
        {
            iter_counter_phis.insert(phi.value);
        }
    }
    for &b in loop_blocks {
        for (i, inst) in p.blocks[b].insts.iter().enumerate() {
            if cb_site_set.contains(&(b, i)) {
                continue;
            }
            let src_val = match (inst.name(), &inst.fields) {
                ("v_add_nc_u32", Fields::Valu(val)) if val.src.len() >= 2 => {
                    if const_u32(&val.src[0]) == Some(1) {
                        read_op(inst, &val.src[1])
                    } else if const_u32(&val.src[1]) == Some(1) {
                        read_op(inst, &val.src[0])
                    } else {
                        None
                    }
                }
                ("s_add_i32", Fields::Sop { src, .. }) if src.len() >= 2 => {
                    if const_u32(&src[1]) == Some(1) {
                        read_op(inst, &src[0])
                    } else if const_u32(&src[0]) == Some(1) {
                        read_op(inst, &src[1])
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(sv) = src_val
                && let Some(w) = primary_write(inst)
                && let Some(hp) = ir.trace_to_header_phi(sv, header, loop_blocks)
                && find_updated_header_phi(ir, w, header, loop_blocks) == Some(hp)
            {
                iter_counter_phis.insert(hp);
            }
        }
    }

    for v in live_out_vals {
        let header_phi = back_to_header_phi
            .get(&v)
            .copied()
            .or_else(|| {
                find_updated_header_phi(ir, v, header, loop_blocks)
            });

        if is_iter_inst(v) || header_phi.is_some_and(|hp| iter_counter_phis.contains(&hp)) {
            live_outs.push((v, LiveOutKind::IterOverflowZero, None));
            continue;
        }

        if let Some(hp) = header_phi {
            if tmax_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedRayT, Some(hp)));
                continue;
            }
            if tri.hit_tri_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedHitSentinel, Some(hp)));
                committed_tri_vals.insert(v);
                continue;
            }
            if tri.hit_inst_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedHitSentinel, Some(hp)));
                committed_inst_vals.insert(v);
                continue;
            }
            if tri.hit_u_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedBaryU, Some(hp)));
                continue;
            }
            if tri.hit_v_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedBaryV, Some(hp)));
                continue;
            }
            if tri.hit_ff_phi == Some(hp) {
                live_outs.push((v, LiveOutKind::CommittedFrontFace, Some(hp)));
                continue;
            }
            if tri.flags_phi == Some(hp)
                && is_only_implicit_old_dst_outside(ir, v, loop_blocks, other_skipped)
            {
                live_outs.push((v, LiveOutKind::DeadZero, None));
                continue;
            }
            if let Some(cb) = &tri.callback
                && let Some(next_val) = find_callback_accumulator_next(ir, hp, v, cb, loop_blocks)
            {
                let acc_idx = if let Some(&idx) = acc_by_phi.get(&hp) {
                    accumulators[idx].out_vals.push(v);
                    idx
                } else {
                    let idx = accumulators.len();
                    acc_by_phi.insert(hp, idx);
                    let in_loop_vals: Vec<Value> = expand_forward_in_loop(ir, hp, header, loop_blocks)
                        .into_iter()
                        .collect();
                    let min_t = accumulator_is_min_t(ir, hp, &in_loop_vals, next_val, cb, loop_blocks);
                    accumulators.push(Accumulator {
                        header_phi: hp,
                        in_loop_vals,
                        next_val,
                        out_vals: vec![v],
                        min_t,
                    });
                    idx
                };
                live_outs.push((v, LiveOutKind::Accumulator(acc_idx), Some(hp)));
                continue;
            }
        }

        if is_only_exec_or_dead_outside(ir, v, loop_blocks) {
            continue;
        }

        if is_pure_bvh_internal_scratch(ir, v, loop_blocks, &tri.hit_and_cb_blocks)
            || is_only_implicit_old_dst_outside(ir, v, loop_blocks, other_skipped)
        {
            live_outs.push((v, LiveOutKind::DeadZero, None));
            continue;
        }

        let def_desc = match ir.def_inst.get(&v) {
            Some(&s) => format!("B{}:{} ({})", s.0, s.1, ir.inst(s).name()),
            None => match ir.def_phi.get(&v) {
                Some(&(b, pi)) => format!("PHI B{b}:{pi} ({:?})", p.blocks[b].phis[pi].reg),
                None => "unknown".to_owned(),
            },
        };
        if std::env::var("LEILA_HW_RT_WHY").ok().as_deref() == Some("2") {
            let mut udesc = Vec::new();
            if let Some(us) = ir.inst_uses.get(&v) {
                for &(ub, ui) in us {
                    if !loop_blocks.contains(&ub) && !other_skipped.contains(&ub) {
                        udesc.push(format!("inst B{ub}:{ui}({})", ir.inst((ub, ui)).name()));
                    }
                }
            }
            if let Some(ps) = ir.phi_uses.get(&v) {
                for &(pb, pi) in ps {
                    if !loop_blocks.contains(&pb) && !other_skipped.contains(&pb) {
                        udesc.push(format!("phi B{pb}:{pi}({:?})", p.blocks[pb].phis[pi].reg));
                    }
                }
            }
            eprintln!("  HWRT-WHY2 live-out {v:?} ({def_desc}) outside uses: {udesc:?}");
        }
        return Err(format!("unrecognized live-out value {v:?} ({def_desc})"));
    }

    if let Some(cb) = &tri.callback {
        let cb_sites_set: HashSet<Site> = callback_sites(p, cb).into_iter().collect();
        for phi in &p.blocks[header].phis {
            let hp = phi.value;
            if tmax_phi == Some(hp)
                || tri.hit_tri_phi == Some(hp)
                || tri.hit_inst_phi == Some(hp)
                || tri.hit_u_phi == Some(hp)
                || tri.hit_v_phi == Some(hp)
                || tri.hit_ff_phi == Some(hp)
                || tri.flags_phi == Some(hp)
                || acc_by_phi.contains_key(&hp)
                || matches!(phi.reg, Reg::S(_))
            {
                continue;
            }
            let expanded = expand_forward_in_loop(ir, hp, header, loop_blocks);
            let read_in_cb = expanded.iter().any(|ev| {
                ir.inst_uses
                    .get(ev)
                    .is_some_and(|uses| uses.iter().any(|u| cb_sites_set.contains(u)))
            });
            if read_in_cb {
                for &bi in &back_edge_indices {
                    let back_val = phi.args[bi];
                    if let Some(next_val) = find_callback_accumulator_next(ir, hp, back_val, cb, loop_blocks) {
                        let idx = accumulators.len();
                        acc_by_phi.insert(hp, idx);
                        let in_loop_vals: Vec<Value> = expanded.into_iter().collect();
                        let min_t =
                            accumulator_is_min_t(ir, hp, &in_loop_vals, next_val, cb, loop_blocks);
                        accumulators.push(Accumulator {
                            header_phi: hp,
                            in_loop_vals,
                            next_val,
                            out_vals: Vec::new(),
                            min_t,
                        });
                        break;
                    }
                }
            }
        }
    }

    for dv in dead_phi_args {
        live_outs.push((dv, LiveOutKind::DeadZero, None));
    }

    Ok((live_outs, accumulators, committed_inst_vals, committed_tri_vals))
}

fn is_pure_bvh_internal_scratch(
    ir: &IrIndex<'_>,
    start: Value,
    loop_blocks: &HashSet<usize>,
    hit_and_cb_blocks: &HashSet<usize>,
) -> bool {
    let mut visited = HashSet::new();
    let mut work = vec![start];
    let mut saw_bvh_internal_def = false;
    while let Some(v) = work.pop() {
        if !visited.insert(v) {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&v) {
            if !loop_blocks.contains(&site.0) {
                continue;
            }
            if hit_and_cb_blocks.contains(&site.0) {
                return false;
            }
            saw_bvh_internal_def = true;
        } else if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            if !loop_blocks.contains(&pb) {
                continue;
            }
            if hit_and_cb_blocks.contains(&pb) {
                return false;
            }
            for &arg in &ir.p.blocks[pb].phis[pi].args {
                work.push(arg);
            }
        }
    }
    saw_bvh_internal_def
}

fn is_used_outside(ir: &IrIndex<'_>, v: Value, loop_blocks: &HashSet<usize>) -> bool {
    if let Some(uses) = ir.inst_uses.get(&v)
        && uses.iter().any(|&(b, _)| !loop_blocks.contains(&b))
    {
        return true;
    }
    if let Some(puses) = ir.phi_uses.get(&v)
        && puses.iter().any(|&(b, _)| !loop_blocks.contains(&b))
    {
        return true;
    }
    false
}

fn is_only_exec_or_dead_outside(
    ir: &IrIndex<'_>,
    v: Value,
    loop_blocks: &HashSet<usize>,
) -> bool {
    if let Some(uses) = ir.inst_uses.get(&v) {
        for &(b, i) in uses {
            if loop_blocks.contains(&b) {
                continue;
            }
            let inst = ir.inst((b, i));
            let is_exec_restore = matches!(inst.name(), "s_mov_b32" | "s_mov_b64")
                && inst.writes.iter().all(|&(r, _)| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1));
            if !is_exec_restore {
                return false;
            }
        }
    }
    if let Some(puses) = ir.phi_uses.get(&v) {
        for &(b, pi) in puses {
            if loop_blocks.contains(&b) {
                continue;
            }
            let phi = &ir.p.blocks[b].phis[pi];
            if ir.inst_uses.contains_key(&phi.value) || ir.phi_uses.contains_key(&phi.value) {
                return false;
            }
        }
    }
    true
}

fn find_callback_accumulator_next(
    ir: &IrIndex<'_>,
    hp: Value,
    out_v: Value,
    cb: &Callback,
    loop_blocks: &HashSet<usize>,
) -> Option<Value> {
    let cb_sites: HashSet<Site> = callback_sites(ir.p, cb).into_iter().collect();
    let cb_blocks: HashSet<usize> = match &cb.kind {
        CallbackKind::Blocks { blocks, .. } => blocks.iter().copied().collect(),
        CallbackKind::Inline { block, .. } => HashSet::from([*block]),
    };

    let mut visited = HashSet::new();
    let mut work = vec![out_v];
    let mut found = None;
    while let Some(v) = work.pop() {
        if !visited.insert(v) || v == hp {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&v) {
            if cb_sites.contains(&site) {
                found = Some(v);
                break;
            }
            if loop_blocks.contains(&site.0)
                && ir.inst(site).name() == "v_mov_b32"
                && let Fields::Valu(val) = &ir.inst(site).fields
                && val.src.len() == 1
                && let Some(src) = read_op(ir.inst(site), &val.src[0])
            {
                work.push(src);
            }
        } else if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            if cb_blocks.contains(&pb)
                && !matches!(cb.kind, CallbackKind::Inline { .. })
            {
                found = Some(v);
                break;
            }
            if loop_blocks.contains(&pb) {
                for &arg in &ir.p.blocks[pb].phis[pi].args {
                    if arg != hp {
                        work.push(arg);
                    }
                }
            }
        }
    }
    found
}

fn accumulator_is_min_t(
    ir: &IrIndex<'_>,
    hp: Value,
    old: &[Value],
    next_val: Value,
    cb: &Callback,
    loop_blocks: &HashSet<usize>,
) -> bool {
    let is_old = |v: Value| v == hp || old.contains(&v);
    let mut t_vals: HashSet<Value> = HashSet::from([cb.cand_t]);
    let (mut saw_t, mut saw_min) = (false, false);
    let mut seen = HashSet::new();
    let mut work = vec![next_val];
    while let Some(v) = work.pop() {
        if !seen.insert(v) || is_old(v) {
            continue;
        }
        if v == cb.cand_t {
            saw_t = true;
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&v) {
            let inst = ir.inst(site);
            let Fields::Valu(val) = &inst.fields else { return false };
            if !loop_blocks.contains(&site.0)
                || val.neg != 0
                || val.abs != 0
                || val.clamp
                || val.omod != 0
                || val.sdwa.is_some()
                || val.dpp.is_some()
            {
                return false;
            }
            let n = match inst.name() {
                "v_mov_b32" => 1,
                "v_cndmask_b32" => 2,
                "v_min_f32" => {
                    saw_min = true;
                    2
                }
                _ => return false,
            };
            if val.src.len() < n {
                return false;
            }
            for op in &val.src[..n] {
                let Some(x) = read_op(inst, op) else { return false };
                if inst.name() == "v_mov_b32" && x == cb.cand_t {
                    t_vals.insert(v);
                }
                work.push(x);
            }
        } else if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
            if !loop_blocks.contains(&pb) {
                return false;
            }
            work.extend(ir.p.blocks[pb].phis[pi].args.iter().copied());
        } else {
            return false;
        }
    }
    if !saw_t {
        return false;
    }
    if saw_min {
        return true;
    }
    callback_sites(ir.p, cb).into_iter().any(|site| {
        let inst = ir.inst(site);
        let Fields::Valu(val) = &inst.fields else { return false };
        if val.neg != 0 || val.abs != 0 || val.src.len() < 2 {
            return false;
        }
        let (a, b) = (read_op(inst, &val.src[0]), read_op(inst, &val.src[1]));
        let (Some(a), Some(b)) = (a, b) else { return false };
        match inst.name() {
            "v_cmp_lt_f32" | "v_cmpx_lt_f32" => t_vals.contains(&a) && is_old(b),
            "v_cmp_gt_f32" | "v_cmpx_gt_f32" => is_old(a) && t_vals.contains(&b),
            _ => false,
        }
    })
}

fn is_only_implicit_old_dst_outside(
    ir: &IrIndex<'_>,
    start: Value,
    loop_blocks: &HashSet<usize>,
    other_skipped: &HashSet<usize>,
) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(us) = ir.inst_uses.get(&v) {
            for &u in us {
                if loop_blocks.contains(&u.0) || other_skipped.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if ui
                    .reads
                    .iter()
                    .any(|&(reg, rv)| rv == v && is_explicit_read(ui, reg))
                {
                    return false;
                }
            }
        }
        if let Some(ps) = ir.phi_uses.get(&v) {
            for &(pb, pi) in ps {
                if loop_blocks.contains(&pb) || other_skipped.contains(&pb) {
                    continue;
                }
                work.push(ir.p.blocks[pb].phis[pi].value);
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn find_attr_loads(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    sites: &[Site],
    tlas: &TlasInfo,
    inst_ptr_roots: &HashSet<Value>,
    tri_ptr_roots: &HashSet<Value>,
    candidate: bool,
    attr_loads: &mut Vec<(Site, AttrLoad)>,
    dead_sites: &mut Vec<Site>,
) -> Result<(), String> {
    let site_blocks: HashSet<usize> = sites.iter().map(|&(b, _)| b).collect();
    let inst_ptrs = expand_ptr_vals(ir, inst_ptr_roots, &site_blocks);
    let tri_ptrs = expand_ptr_vals(ir, tri_ptr_roots, &site_blocks);
    let mut meets = crate::structure::Meets::default();

    let mut blas_base_loads: Vec<(Site, Value)> = Vec::new();
    let mut blas_base_vals: HashSet<Value> = HashSet::new();
    let mut handled_loads: HashSet<Site> = HashSet::new();

    for &site in sites {
        let inst = ir.inst(site);
        if !inst.name().starts_with("global_load_") {
            continue;
        }
        let Fields::Flat { addr: Some(addr_op), offset: inst_off, .. } = &inst.fields else {
            continue;
        };
        let Some(addr_lo) = read_op_word(inst, addr_op, 0) else { continue };
        let Some(addr_hi) = read_op_word(inst, addr_op, 1) else { continue };
        let load_cond = make_load_cond(st, site);

        if let Some(byte_off) = match_instance_addr(
            ir,
            st,
            addr_lo,
            addr_hi,
            *inst_off,
            tlas,
            &inst_ptrs,
            &site_blocks,
            &load_cond,
            &mut meets,
        ) {
            match (inst.name(), byte_off) {
                ("global_load_dword", 48) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::InstanceId }));
                    handled_loads.insert(site);
                }
                ("global_load_dword", 52) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::InstanceContribution }));
                    handled_loads.insert(site);
                }
                ("global_load_dword", 112) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::InstanceIndex }));
                    handled_loads.insert(site);
                }
                ("global_load_dword", 60) => {
                    if let Some(w) = primary_write(inst) {
                        blas_base_loads.push((site, w));
                        blas_base_vals.insert(w);
                    }
                    handled_loads.insert(site);
                }
                ("global_load_dwordx4", 0) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::ObjToWorldRow(0) }));
                    handled_loads.insert(site);
                }
                ("global_load_dwordx4", 16) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::ObjToWorldRow(1) }));
                    handled_loads.insert(site);
                }
                ("global_load_dwordx4", 32) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::ObjToWorldRow(2) }));
                    handled_loads.insert(site);
                }
                (op, off) => {
                    return Err(format!("unsupported instance node load {op} at offset {off}"));
                }
            }
        }
    }

    let mut vertex_loads_by_block: BTreeMap<usize, Vec<Site>> = BTreeMap::new();
    for &site in sites {
        if handled_loads.contains(&site) {
            continue;
        }
        let inst = ir.inst(site);
        if !inst.name().starts_with("global_load_") {
            continue;
        }
        let Fields::Flat { addr: Some(addr_op), offset: inst_off, .. } = &inst.fields else {
            continue;
        };
        let Some(addr_lo) = read_op_word(inst, addr_op, 0) else { continue };
        let Some(addr_hi) = read_op_word(inst, addr_op, 1) else { continue };
        let load_cond = make_load_cond(st, site);

        if let Some(tri_off) = match_blas_tri_addr(
            ir,
            st,
            addr_lo,
            addr_hi,
            *inst_off,
            &blas_base_vals,
            &tri_ptrs,
            &load_cond,
            &mut meets,
        ) {
            match (inst.name(), tri_off) {
                ("global_load_dword", TriNodeOff::Fixed(48)) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::GeometryIndexShl8 }));
                    handled_loads.insert(site);
                }
                ("global_load_dword", TriNodeOff::Fixed(52) | TriNodeOff::PrimIdDynamic) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::PrimitiveIndex }));
                    handled_loads.insert(site);
                }
                ("global_load_dword", TriNodeOff::Fixed(60)) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::ConstU32(0x0404_0404) }));
                    handled_loads.insert(site);
                }
                ("global_load_dword", TriNodeOff::BlasHeader(60)) => {
                    attr_loads.push((site, AttrLoad { source: AttrSource::Single(0), candidate, kind: AttrKind::ConstU32(0x00ff_ffff) }));
                    handled_loads.insert(site);
                }
                ("global_load_dwordx3", TriNodeOff::VertexDynamic) => {
                    vertex_loads_by_block.entry(site.0).or_default().push(site);
                    handled_loads.insert(site);
                }
                (op, off) => {
                    return Err(format!("unsupported BLAS triangle node load {op} at {off:?}"));
                }
            }
        }
    }

    for (_, v_sites) in vertex_loads_by_block {
        if v_sites.len() != 3 {
            return Err(format!(
                "expected 3 BLAS vertex loads in block B{}, found {}",
                v_sites[0].0,
                v_sites.len()
            ));
        }
        let roles = classify_tri_vertex_loads(ir, [v_sites[0], v_sites[1], v_sites[2]], &site_blocks);
        for (site, role) in v_sites.into_iter().zip(roles) {
            attr_loads.push((
                site,
                AttrLoad {
                    source: AttrSource::Single(0),
                    candidate,
                    kind: AttrKind::SynthTriVertex(role),
                },
            ));
        }
    }

    for (site, bv) in blas_base_loads {
        if blas_base_has_unhandled_load(ir, bv, &handled_loads, &site_blocks) {
            return Err(format!("BLAS base from B{}:{} feeds an unrecognized global_load (e.g. vertex fetch)", site.0, site.1));
        }
        dead_sites.push(site);
    }

    Ok(())
}

fn find_merged_attr_loads(
    parts: &Parts<'_>,
    ir: &IrIndex<'_>,
    surviving: &[SurvivingMeta],
    plan: &mut Plan,
    why: bool,
) {
    let p = parts.p;
    let st = parts.st;

    let mut inst_owner: HashMap<Value, usize> = HashMap::new();
    let mut inst_ambig: HashSet<Value> = HashSet::new();
    let mut tri_owner: HashMap<Value, usize> = HashMap::new();
    let mut tri_ambig: HashSet<Value> = HashSet::new();
    let mut tlas_shr8_owner: HashMap<Value, Vec<usize>> = HashMap::new();
    let mut tlas_lo_owner: HashMap<Value, Vec<usize>> = HashMap::new();

    for (qidx, meta) in surviving.iter().enumerate() {
        for &v in &meta.committed_inst_vals {
            if let Some(&prev) = inst_owner.get(&v)
                && prev != qidx
            {
                inst_ambig.insert(v);
            } else {
                inst_owner.insert(v, qidx);
            }
        }
        for &v in &meta.committed_tri_vals {
            if let Some(&prev) = tri_owner.get(&v)
                && prev != qidx
            {
                tri_ambig.insert(v);
            } else {
                tri_owner.insert(v, qidx);
            }
        }
        for &v in &meta.tlas_shr8_lo_vals {
            let e = tlas_shr8_owner.entry(v).or_default();
            if !e.contains(&qidx) {
                e.push(qidx);
            }
        }
        for &v in &meta.tlas_lo_vals {
            let e = tlas_lo_owner.entry(v).or_default();
            if !e.contains(&qidx) {
                e.push(qidx);
            }
        }
    }
    for v in inst_ambig {
        inst_owner.remove(&v);
    }
    for v in tri_ambig {
        tri_owner.remove(&v);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Resolved {
        Query(usize),
        Zero,
        Unknown,
    }

    let resolve_unique_query = |start: Value,
                                owner: &HashMap<Value, usize>,
                                merge_block: usize,
                                max_rpo: usize|
     -> Resolved {
        let mut seen = HashSet::new();
        let mut work = vec![start];
        let mut found: Option<usize> = None;
        let mut saw_zero = false;
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            if seen.len() > 24 {
                return Resolved::Unknown;
            }
            if let Some(&qidx) = owner.get(&v) {
                if ir.rpo[plan.query_list[qidx].header] >= max_rpo {
                    return Resolved::Unknown;
                }
                match found {
                    None => found = Some(qidx),
                    Some(prev) if prev == qidx => {}
                    Some(_) => return Resolved::Unknown,
                }
                continue;
            }
            if let Some(&site) = ir.def_inst.get(&v) {
                let inst = ir.inst(site);
                let is_guarded = st.guards[site.0][site.1].is_some();
                if is_guarded
                    && let Some(old_v) = inst.writes.iter().find_map(|&(wr, wv)| {
                        if wv == v && matches!(wr, Reg::V(_)) {
                            inst.read(wr)
                        } else {
                            None
                        }
                    })
                {
                    work.push(old_v);
                }
                match (inst.name(), &inst.fields) {
                    ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                        if const_u32(&val.src[0]) == Some(0) {
                            saw_zero = true;
                        } else if let Some(s) = read_op(inst, &val.src[0]) {
                            work.push(s);
                        } else {
                            return Resolved::Unknown;
                        }
                    }
                    ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                        if const_u32(&src[0]) == Some(0) {
                            saw_zero = true;
                        } else if let Some(s) = read_op(inst, &src[0]) {
                            work.push(s);
                        } else {
                            return Resolved::Unknown;
                        }
                    }
                    ("v_cndmask_b32", Fields::Valu(val)) if val.src.len() >= 2 => {
                        let mut handled = false;
                        if const_u32(&val.src[0]) == Some(0)
                            && let Some(s) = read_op(inst, &val.src[1])
                        {
                            saw_zero = true;
                            work.push(s);
                            handled = true;
                        } else if const_u32(&val.src[1]) == Some(0)
                            && let Some(s) = read_op(inst, &val.src[0])
                        {
                            saw_zero = true;
                            work.push(s);
                            handled = true;
                        }
                        if !handled {
                            return Resolved::Unknown;
                        }
                    }
                    _ => return Resolved::Unknown,
                }
            } else if let Some(&(pb, pi)) = ir.def_phi.get(&v) {
                if pb == merge_block || ir.rpo[pb] >= max_rpo {
                    return Resolved::Unknown;
                }
                for (&pr, &arg) in p.blocks[pb].preds.iter().zip(&p.blocks[pb].phis[pi].args) {
                    if ir.rpo[pr] != usize::MAX {
                        work.push(arg);
                    }
                }
            } else {
                return Resolved::Unknown;
            }
        }
        match (found, saw_zero) {
            (Some(q), _) => Resolved::Query(q),
            (None, true) => Resolved::Zero,
            (None, false) => Resolved::Unknown,
        }
    };

    let val_tlas_queries = |start: Value,
                            owner: &HashMap<Value, Vec<usize>>,
                            merge_block: usize,
                            max_rpo: usize|
     -> HashSet<usize> {
        let mut out = HashSet::new();
        let mut seen = HashSet::new();
        let mut work = vec![start];
        while let Some(v) = work.pop() {
            if !seen.insert(v) || seen.len() > 24 {
                continue;
            }
            if let Some(qs) = owner.get(&v) {
                for &q in qs {
                    if ir.rpo[plan.query_list[q].header] < max_rpo {
                        out.insert(q);
                    }
                }
                continue;
            }
            if let Some(&site) = ir.def_inst.get(&v) {
                let inst = ir.inst(site);
                if st.guards[site.0][site.1].is_some()
                    && let Some(old_v) = inst.writes.iter().find_map(|&(wr, wv)| {
                        if wv == v && matches!(wr, Reg::V(_)) {
                            inst.read(wr)
                        } else {
                            None
                        }
                    })
                {
                    work.push(old_v);
                }
                match (inst.name(), &inst.fields) {
                    ("v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32", Fields::Valu(val))
                        if !val.src.is_empty() =>
                    {
                        if let Some(s) = read_op(inst, &val.src[0]) {
                            work.push(s);
                        }
                    }
                    ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                        if let Some(s) = read_op(inst, &src[0]) {
                            work.push(s);
                        }
                    }
                    _ => {}
                }
            } else if let Some(&(pb, pi)) = ir.def_phi.get(&v)
                && pb != merge_block
                && ir.rpo[pb] < max_rpo
            {
                for (&pr, &arg) in p.blocks[pb].preds.iter().zip(&p.blocks[pb].phis[pi].args) {
                    if ir.rpo[pr] != usize::MAX {
                        work.push(arg);
                    }
                }
            }
        }
        out
    };

    for b in 0..p.blocks.len() {
        let max_rpo = ir.rpo[b];
        if max_rpo == usize::MAX
            || plan.skipped_blocks.contains(&b)
            || plan.by_header.contains_key(&b)
            || p.blocks[b].preds.len() < 2
        {
            continue;
        }
        let blk = &p.blocks[b];

        let mut inst_groups: BTreeMap<Vec<Option<usize>>, Vec<Value>> = BTreeMap::new();
        for phi in &blk.phis {
            if !matches!(phi.reg, Reg::V(_)) {
                continue;
            }
            let mut pred_q = Vec::with_capacity(blk.preds.len());
            let mut distinct = BTreeSet::new();
            let mut ok = true;
            for (&pr, &arg) in blk.preds.iter().zip(&phi.args) {
                if ir.rpo[pr] == usize::MAX {
                    pred_q.push(None);
                    continue;
                }
                match resolve_unique_query(arg, &inst_owner, b, max_rpo) {
                    Resolved::Query(q) => {
                        distinct.insert(q);
                        pred_q.push(Some(q));
                    }
                    Resolved::Zero => pred_q.push(None),
                    Resolved::Unknown => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok && distinct.len() >= 2 {
                inst_groups.entry(pred_q).or_default().push(phi.value);
            }
        }
        if inst_groups.is_empty() {
            continue;
        }

        for (pred_query, inst_vals) in inst_groups {
            let queries: Vec<usize> = pred_query
                .iter()
                .flatten()
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let query_set: HashSet<usize> = queries.iter().copied().collect();

            let mut tri_roots: HashSet<Value> = HashSet::new();
            for phi in &blk.phis {
                if !matches!(phi.reg, Reg::V(_)) {
                    continue;
                }
                let mut distinct = BTreeSet::new();
                let mut ok = true;
                for ((&pr, &arg), &expected) in
                    blk.preds.iter().zip(&phi.args).zip(&pred_query)
                {
                    if ir.rpo[pr] == usize::MAX {
                        continue;
                    }
                    match (resolve_unique_query(arg, &tri_owner, b, max_rpo), expected) {
                        (Resolved::Query(q), Some(eq)) if q == eq => {
                            distinct.insert(q);
                        }
                        (Resolved::Zero, _) => {}
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && distinct.len() >= 2 {
                    tri_roots.insert(phi.value);
                }
            }

            let mut tlas_shr8_phis: Vec<Value> = Vec::new();
            let mut tlas_lo_phis: Vec<Value> = Vec::new();
            for phi in &blk.phis {
                if !matches!(phi.reg, Reg::V(_)) {
                    continue;
                }
                let mut shr_matched = HashSet::new();
                let mut lo_matched = HashSet::new();
                for ((&pr, &arg), &expected) in
                    blk.preds.iter().zip(&phi.args).zip(&pred_query)
                {
                    if ir.rpo[pr] == usize::MAX {
                        continue;
                    }
                    let Some(eq) = expected else { continue };
                    if val_tlas_queries(arg, &tlas_shr8_owner, b, max_rpo).contains(&eq) {
                        shr_matched.insert(eq);
                    }
                    if val_tlas_queries(arg, &tlas_lo_owner, b, max_rpo).contains(&eq) {
                        lo_matched.insert(eq);
                    }
                }
                if shr_matched.len() >= 2 && shr_matched.is_subset(&query_set) {
                    tlas_shr8_phis.push(phi.value);
                }
                if lo_matched.len() >= 2 && lo_matched.is_subset(&query_set) {
                    tlas_lo_phis.push(phi.value);
                }
            }

            let mut merged_tlas_lo_vals: HashSet<Value> = tlas_lo_phis.into_iter().collect();
            let mut shr_seen: HashSet<Value> = tlas_shr8_phis.iter().copied().collect();
            let mut shr_work: Vec<Value> = tlas_shr8_phis;
            while let Some(v) = shr_work.pop() {
                if let Some(uses) = ir.inst_uses.get(&v) {
                    for &u in uses {
                        if !ir.dominates(b, u.0)
                            || plan.skipped_blocks.contains(&u.0)
                            || plan.by_header.contains_key(&u.0)
                        {
                            continue;
                        }
                        let ui = ir.inst(u);
                        match (ui.name(), &ui.fields) {
                            ("v_mov_b32" | "s_mov_b32", _)
                                if ui.reads.iter().any(|&(r, rv)| rv == v && is_explicit_read(ui, r)) =>
                            {
                                if let Some(w) = primary_write(ui)
                                    && shr_seen.insert(w)
                                {
                                    shr_work.push(w);
                                }
                            }
                            (
                                "v_lshlrev_b64",
                                Fields::Valu(val),
                            ) if val.src.len() >= 2
                                && const_u32(&val.src[0]) == Some(8)
                                && read_op_word(ui, &val.src[1], 0) == Some(v) =>
                            {
                                if let Some(Operand::Vector { reg, .. }) = val.dst
                                    && let Some(w) = ui.write(Reg::V(reg))
                                {
                                    merged_tlas_lo_vals.insert(w);
                                }
                            }
                            (
                                "s_lshl_b64",
                                Fields::Sop {
                                    src,
                                    dst: Some(Operand::Scalar { code, .. }),
                                    ..
                                },
                            ) if src.len() >= 2
                                && const_u32(&src[1]) == Some(8)
                                && read_op_word(ui, &src[0], 0) == Some(v) =>
                            {
                                if let Some(w) = ui.write(Reg::S(*code)) {
                                    merged_tlas_lo_vals.insert(w);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(puses) = ir.phi_uses.get(&v) {
                    for &(pb, pi) in puses {
                        if ir.dominates(b, pb)
                            && !plan.skipped_blocks.contains(&pb)
                            && !plan.by_header.contains_key(&pb)
                        {
                            let pv = p.blocks[pb].phis[pi].value;
                            if shr_seen.insert(pv) {
                                shr_work.push(pv);
                            }
                        }
                    }
                }
            }
            let mut lo_work: Vec<Value> = merged_tlas_lo_vals.iter().copied().collect();
            while let Some(v) = lo_work.pop() {
                if let Some(uses) = ir.inst_uses.get(&v) {
                    for &u in uses {
                        if !ir.dominates(b, u.0) {
                            continue;
                        }
                        let ui = ir.inst(u);
                        if matches!(ui.name(), "v_mov_b32" | "s_mov_b32")
                            && ui.reads.iter().any(|&(r, rv)| rv == v && is_explicit_read(ui, r))
                            && let Some(w) = primary_write(ui)
                            && merged_tlas_lo_vals.insert(w)
                        {
                            lo_work.push(w);
                        }
                    }
                }
            }
            if merged_tlas_lo_vals.is_empty() {
                continue;
            }

            let post_sites: Vec<Site> = (0..p.blocks.len())
                .filter(|&sb| {
                    ir.dominates(b, sb)
                        && !plan.skipped_blocks.contains(&sb)
                        && !plan.by_header.contains_key(&sb)
                })
                .flat_map(|sb| (0..p.blocks[sb].insts.len()).map(move |si| (sb, si)))
                .filter(|s| !plan.dead_sites.contains_key(s) && !plan.attr_loads.contains_key(s))
                .collect();

            let inst_roots: HashSet<Value> = inst_vals.into_iter().collect();
            let merged_tlas = TlasInfo {
                kind: TlasKind::Table((0, 0)),
                load_site: (b, 0),
                tlas_lo_vals: merged_tlas_lo_vals,
                tlas_shr8_lo_vals: HashSet::new(),
            };
            let mut merged_attrs = Vec::new();
            let mut merged_dead = Vec::new();
            match find_attr_loads(
                ir,
                st,
                &post_sites,
                &merged_tlas,
                &inst_roots,
                &tri_roots,
                false,
                &mut merged_attrs,
                &mut merged_dead,
            ) {
                Ok(()) if !merged_attrs.is_empty() || !merged_dead.is_empty() => {
                    let midx = plan.merged_queries.len();
                    if why {
                        eprintln!(
                            "HWRT-MERGE M{midx}: block=B{b} queries={queries:?} attrs={} dead={}",
                            merged_attrs.len(),
                            merged_dead.len(),
                        );
                    }
                    plan.merged_queries.push(MergedQuery {
                        merge_block: b,
                        queries,
                        pred_query,
                    });
                    plan.merged_by_block.entry(b).or_default().push(midx);
                    for ds in merged_dead {
                        plan.dead_sites.insert(ds, 0);
                    }
                    for (site, mut al) in merged_attrs {
                        al.source = AttrSource::Merged(midx);
                        plan.attr_loads.insert(site, al);
                    }
                }
                Ok(()) => {}
                Err(reason) => {
                    if why {
                        eprintln!("HWRT-MERGE-SKIP at B{b} queries={queries:?}: {reason}");
                    }
                }
            }
        }
    }
}

fn make_load_cond(st: &crate::structure::Structured, site: Site) -> Vec<(Bool, bool)> {
    let mut cond = Vec::with_capacity(2);
    let reach = st.reach[site.0];
    if reach != Bool::TRUE {
        cond.push((reach, true));
    }
    if let Some(g) = st.guards[site.0][site.1]
        && g != Bool::TRUE
        && g != reach
    {
        cond.push((g, true));
    }
    cond
}

fn guarded_vgpr_split(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    v: Value,
    load_cond: &[(Bool, bool)],
    meets: &mut crate::structure::Meets,
) -> (Option<Value>, bool) {
    let Some(&def_site) = ir.def_inst.get(&v) else {
        return (None, true);
    };
    let Some(def_g) = st.guards[def_site.0][def_site.1] else {
        return (None, true);
    };
    let inst = ir.inst(def_site);
    let old = inst.writes.iter().find_map(|&(wreg, wval)| {
        if wval == v && matches!(wreg, Reg::V(_)) {
            inst.read(wreg)
        } else {
            None
        }
    });
    let Some(old_v) = old else {
        return (None, true);
    };
    let mut c_false = load_cond.to_vec();
    c_false.push((def_g, false));
    if !st.bools.meet_seen(&c_false, meets) {
        return (None, true);
    }
    let mut c_true = load_cond.to_vec();
    c_true.push((def_g, true));
    let new_can_reach = st.bools.meet_seen(&c_true, meets);
    (Some(old_v), new_can_reach)
}

fn in_set_guarded(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    start: Value,
    set: &HashSet<Value>,
    load_cond: &[(Bool, bool)],
    meets: &mut crate::structure::Meets,
) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(cur) = work.pop() {
        if !seen.insert(cur) || seen.len() > 24 {
            continue;
        }
        if set.contains(&cur) {
            return true;
        }
        let (old_v, new_ok) = guarded_vgpr_split(ir, st, cur, load_cond, meets);
        if let Some(ov) = old_v {
            work.push(ov);
        }
        if !new_ok {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&cur) {
            let inst = ir.inst(site);
            match (inst.name(), &inst.fields) {
                ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                    if let Some(s) = read_op(inst, &val.src[0]) {
                        work.push(s);
                    }
                }
                ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                    if let Some(s) = read_op(inst, &src[0]) {
                        work.push(s);
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn classify_tri_vertex_loads(
    ir: &IrIndex<'_>,
    loads: [Site; 3],
    allowed_blocks: &HashSet<usize>,
) -> [u8; 3] {
    let mut sub_src1_count = [0usize; 3];
    let mut sub_dsts: [Vec<Value>; 3] = [Vec::new(), Vec::new(), Vec::new()];

    for (idx, &site) in loads.iter().enumerate() {
        let Some(w0) = primary_write(ir.inst(site)) else { continue };
        let mut seen = HashSet::new();
        let mut work = vec![w0];
        while let Some(v) = work.pop() {
            if !seen.insert(v) || seen.len() > 32 {
                continue;
            }
            if let Some(us) = ir.inst_uses.get(&v) {
                for &u in us {
                    if !allowed_blocks.contains(&u.0) {
                        continue;
                    }
                    let ui = ir.inst(u);
                    match (ui.name(), &ui.fields) {
                        ("v_sub_f32", Fields::Valu(val)) if val.src.len() >= 2 => {
                            if read_op(ui, &val.src[1]) == Some(v) {
                                sub_src1_count[idx] += 1;
                            } else if read_op(ui, &val.src[0]) == Some(v)
                                && let Some(dw) = primary_write(ui)
                            {
                                sub_dsts[idx].push(dw);
                            }
                        }
                        ("v_mul_f32" | "v_mov_b32", _) => {
                            if ui.reads.iter().any(|&(r, rv)| rv == v && is_explicit_read(ui, r))
                                && let Some(dw) = primary_write(ui)
                            {
                                work.push(dw);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(ps) = ir.phi_uses.get(&v) {
                for &(pb, pi) in ps {
                    if allowed_blocks.contains(&pb) {
                        work.push(ir.p.blocks[pb].phis[pi].value);
                    }
                }
            }
        }
    }

    let Some(v0_idx) = (0..3).max_by_key(|&i| sub_src1_count[i]).filter(|&i| sub_src1_count[i] >= 2) else {
        return [1, 0, 2];
    };
    let others: Vec<usize> = (0..3).filter(|&i| i != v0_idx).collect();
    let feeds_mad_src0 = |idx: usize| -> bool {
        let mut seen = HashSet::new();
        let mut work = sub_dsts[idx].clone();
        while let Some(v) = work.pop() {
            if !seen.insert(v) || seen.len() > 24 {
                continue;
            }
            if let Some(us) = ir.inst_uses.get(&v) {
                for &u in us {
                    if !allowed_blocks.contains(&u.0) {
                        continue;
                    }
                    let ui = ir.inst(u);
                    match (ui.name(), &ui.fields) {
                        ("v_mad_f32", Fields::Valu(val))
                            if val.neg == 4
                                && val.src.len() >= 2
                                && read_op(ui, &val.src[0]) == Some(v) =>
                        {
                            return true;
                        }
                        ("v_mul_f32" | "v_mov_b32", _) => {
                            if ui.reads.iter().any(|&(r, rv)| rv == v && is_explicit_read(ui, r))
                                && let Some(dw) = primary_write(ui)
                            {
                                work.push(dw);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        false
    };
    let (v1_idx, v2_idx) = if feeds_mad_src0(others[0]) {
        (others[0], others[1])
    } else if feeds_mad_src0(others[1]) {
        (others[1], others[0])
    } else {
        (others[0], others[1])
    };
    let mut roles = [0u8; 3];
    roles[v0_idx] = 0;
    roles[v1_idx] = 1;
    roles[v2_idx] = 2;
    roles
}

fn expand_ptr_vals(ir: &IrIndex<'_>, roots: &HashSet<Value>, allowed_blocks: &HashSet<usize>) -> HashSet<Value> {
    let mut set = roots.clone();
    let mut work: Vec<Value> = roots.iter().copied().collect();
    while let Some(v) = work.pop() {
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !allowed_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if matches!(ui.name(), "v_mov_b32" | "s_mov_b32")
                    && let Some(w) = primary_write(ui)
                    && set.insert(w)
                {
                    work.push(w);
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if allowed_blocks.contains(&pb) {
                    let pv = ir.p.blocks[pb].phis[pi].value;
                    if set.insert(pv) {
                        work.push(pv);
                    }
                }
            }
        }
    }
    set
}

fn match_node_byte_offset(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    start: Value,
    ptr_set: &HashSet<Value>,
    load_cond: &[(Bool, bool)],
    meets: &mut crate::structure::Meets,
) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) || seen.len() > 24 {
            continue;
        }
        let (old_v, new_ok) = guarded_vgpr_split(ir, st, v, load_cond, meets);
        if let Some(ov) = old_v {
            work.push(ov);
        }
        if !new_ok {
            continue;
        }
        let Some(&site) = ir.def_inst.get(&v) else {
            continue;
        };
        let inst = ir.inst(site);
        match (inst.name(), &inst.fields) {
            ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                if let Some(s) = read_op(inst, &val.src[0]) {
                    work.push(s);
                }
            }
            ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                if let Some(s) = read_op(inst, &src[0]) {
                    work.push(s);
                }
            }
            ("v_lshlrev_b64", Fields::Valu(val))
                if val.src.len() >= 2 && const_u32(&val.src[0]) == Some(6) =>
            {
                if let Some(src_lo0) = read_op_word(inst, &val.src[1], 0) {
                    let mut shr_seen = HashSet::new();
                    let mut shr_work = vec![src_lo0];
                    while let Some(src_lo) = shr_work.pop() {
                        if !shr_seen.insert(src_lo) || shr_seen.len() > 16 {
                            continue;
                        }
                        let (so, sn) = guarded_vgpr_split(ir, st, src_lo, load_cond, meets);
                        if let Some(ov) = so {
                            shr_work.push(ov);
                        }
                        if !sn {
                            continue;
                        }
                        if let Some(&shr_site) = ir.def_inst.get(&src_lo) {
                            let shr_inst = ir.inst(shr_site);
                            if shr_inst.name() == "v_mov_b32"
                                && let Fields::Valu(mv) = &shr_inst.fields
                                && mv.src.len() == 1
                                && let Some(ms) = read_op(shr_inst, &mv.src[0])
                            {
                                shr_work.push(ms);
                            } else if shr_inst.name() == "v_lshrrev_b32"
                                && let Fields::Valu(sv) = &shr_inst.fields
                                && sv.src.len() >= 2
                                && const_u32(&sv.src[0]) == Some(3)
                                && let Some(ptr) = read_op(shr_inst, &sv.src[1])
                                && in_set_guarded(ir, st, ptr, ptr_set, load_cond, meets)
                            {
                                return true;
                            }
                        }
                    }
                }
            }
            ("s_lshl_b64", Fields::Sop { src, .. })
                if src.len() >= 2 && const_u32(&src[1]) == Some(6) =>
            {
                if let Some(src_lo) = read_op_word(inst, &src[0], 0) {
                    let src_lo = ir.strip_mov(src_lo);
                    if let Some(&shr_site) = ir.def_inst.get(&src_lo) {
                        let shr_inst = ir.inst(shr_site);
                        if shr_inst.name() == "s_lshr_b32"
                            && let Fields::Sop { src: sv, .. } = &shr_inst.fields
                            && sv.len() >= 2
                            && const_u32(&sv[1]) == Some(3)
                            && let Some(ptr) = read_op(shr_inst, &sv[0])
                            && in_set_guarded(ir, st, ptr, ptr_set, load_cond, meets)
                        {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn peel_const_byte_offset_step(inst: &Inst) -> Option<(Value, u32)> {
    match (inst.name(), &inst.fields) {
        ("v_or_b32" | "v_add_co_u32" | "v_add_nc_u32", Fields::Valu(val)) if val.src.len() >= 2 => {
            if let Some(k) = const_u32(&val.src[0])
                && k < 256
                && let Some(r) = read_op(inst, &val.src[1])
            {
                return Some((r, k));
            }
            if let Some(k) = const_u32(&val.src[1])
                && k < 256
                && let Some(r) = read_op(inst, &val.src[0])
            {
                return Some((r, k));
            }
        }
        ("s_or_b32" | "s_add_u32", Fields::Sop { src, .. }) if src.len() >= 2 => {
            if let Some(k) = const_u32(&src[0])
                && k < 256
                && let Some(r) = read_op(inst, &src[1])
            {
                return Some((r, k));
            }
            if let Some(k) = const_u32(&src[1])
                && k < 256
                && let Some(r) = read_op(inst, &src[0])
            {
                return Some((r, k));
            }
        }
        _ => {}
    }
    None
}

fn strip_const_byte_offset(ir: &IrIndex<'_>, mut v: Value, initial_off: i16) -> (Value, u32) {
    let mut off = initial_off.max(0) as u32;
    for _ in 0..4 {
        v = ir.strip_mov(v);
        let Some(&site) = ir.def_inst.get(&v) else {
            break;
        };
        if let Some((next, k)) = peel_const_byte_offset_step(ir.inst(site)) {
            off += k;
            v = next;
            continue;
        }
        break;
    }
    (v, off)
}

fn match_tlas_base_with_off(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    start: Value,
    tlas_lo_vals: &HashSet<Value>,
    load_cond: &[(Bool, bool)],
    meets: &mut crate::structure::Meets,
) -> Option<u32> {
    let mut seen = HashSet::new();
    let mut work = vec![(start, 0u32)];
    while let Some((cur, off)) = work.pop() {
        if !seen.insert((cur, off)) || seen.len() > 24 {
            continue;
        }
        if tlas_lo_vals.contains(&cur) {
            return Some(off);
        }
        let (old_v, new_ok) = guarded_vgpr_split(ir, st, cur, load_cond, meets);
        if let Some(ov) = old_v {
            work.push((ov, off));
        }
        if !new_ok {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&cur) {
            let inst = ir.inst(site);
            if let Some((next, k)) = peel_const_byte_offset_step(inst) {
                work.push((next, off + k));
            } else if inst.name() == "v_mov_b32"
                && let Fields::Valu(val) = &inst.fields
                && val.src.len() == 1
                && let Some(s) = read_op(inst, &val.src[0])
            {
                work.push((s, off));
            } else if inst.name() == "s_mov_b32"
                && let Fields::Sop { src, .. } = &inst.fields
                && src.len() == 1
                && let Some(s) = read_op(inst, &src[0])
            {
                work.push((s, off));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn match_instance_addr(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    addr_lo: Value,
    _addr_hi: Value,
    inst_off: i16,
    tlas: &TlasInfo,
    inst_ptrs: &HashSet<Value>,
    site_blocks: &HashSet<usize>,
    load_cond: &[(Bool, bool)],
    meets: &mut crate::structure::Meets,
) -> Option<u32> {
    let off0 = inst_off.max(0) as u32;
    let mut seen = HashSet::new();
    let mut work = vec![(addr_lo, off0)];
    while let Some((cur, off)) = work.pop() {
        if !seen.insert((cur, off)) || seen.len() > 32 {
            continue;
        }
        let (old_v, new_ok) = guarded_vgpr_split(ir, st, cur, load_cond, meets);
        if let Some(ov) = old_v {
            work.push((ov, off));
        }
        if !new_ok {
            continue;
        }
        if let Some(&site) = ir.def_inst.get(&cur) {
            let inst = ir.inst(site);
            if let Some((next, k)) = peel_const_byte_offset_step(inst) {
                work.push((next, off + k));
            }
            match (inst.name(), &inst.fields) {
                ("v_mov_b32", Fields::Valu(val)) if val.src.len() == 1 => {
                    if let Some(s) = read_op(inst, &val.src[0]) {
                        work.push((s, off));
                    }
                    continue;
                }
                ("s_mov_b32", Fields::Sop { src, .. }) if src.len() == 1 => {
                    if let Some(s) = read_op(inst, &src[0]) {
                        work.push((s, off));
                    }
                    continue;
                }
                _ => {}
            }
            let pair = match (inst.name(), &inst.fields) {
                ("v_add_co_u32" | "v_add_nc_u32", Fields::Valu(v)) if v.src.len() >= 2 => {
                    read_op(inst, &v.src[0]).zip(read_op(inst, &v.src[1]))
                }
                ("s_add_u32", Fields::Sop { src, .. }) if src.len() >= 2 => {
                    read_op(inst, &src[0]).zip(read_op(inst, &src[1]))
                }
                _ => None,
            };
            if let Some((a, b)) = pair {
                for (x, y) in [(a, b), (b, a)] {
                    if match_node_byte_offset(ir, st, x, inst_ptrs, load_cond, meets)
                        && let Some(extra) = match_tlas_base_with_off(
                            ir,
                            st,
                            y,
                            &tlas.tlas_lo_vals,
                            load_cond,
                            meets,
                        )
                    {
                        return Some(off + extra);
                    }
                }
            }
        } else if let Some(&(pb, pi)) = ir.def_phi.get(&cur)
            && site_blocks.contains(&pb)
        {
            for &arg in &ir.p.blocks[pb].phis[pi].args {
                work.push((arg, off));
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy)]
enum TriNodeOff {
    Fixed(u32),
    PrimIdDynamic,
    BlasHeader(u32),
    VertexDynamic,
}

#[allow(clippy::too_many_arguments)]
fn match_blas_tri_addr(
    ir: &IrIndex<'_>,
    st: &crate::structure::Structured,
    addr_lo: Value,
    _addr_hi: Value,
    inst_off: i16,
    blas_bases: &HashSet<Value>,
    tri_ptrs: &HashSet<Value>,
    load_cond: &[(Bool, bool)],
    meets: &mut crate::structure::Meets,
) -> Option<TriNodeOff> {
    if blas_bases.is_empty() {
        return None;
    }
    let is_blas_shl8 = |start: Value, meets: &mut crate::structure::Meets| -> bool {
        let mut seen = HashSet::new();
        let mut work = vec![start];
        while let Some(x) = work.pop() {
            if !seen.insert(x) || seen.len() > 16 {
                continue;
            }
            let (ov, new_ok) = guarded_vgpr_split(ir, st, x, load_cond, meets);
            if let Some(o) = ov {
                work.push(o);
            }
            if !new_ok {
                continue;
            }
            let Some(&s) = ir.def_inst.get(&x) else { continue };
            let si = ir.inst(s);
            if si.name() == "v_mov_b32"
                && let Fields::Valu(mv) = &si.fields
                && mv.src.len() == 1
                && let Some(ms) = read_op(si, &mv.src[0])
            {
                work.push(ms);
                continue;
            }
            if si.name() == "v_lshlrev_b64"
                && let Fields::Valu(sv) = &si.fields
                && sv.src.len() >= 2
                && const_u32(&sv.src[0]) == Some(8)
                && read_op_word(si, &sv.src[1], 0)
                    .is_some_and(|bv| in_set_guarded(ir, st, bv, blas_bases, load_cond, meets))
            {
                return true;
            }
        }
        false
    };

    let is_tri_node_base = |v: Value, meets: &mut crate::structure::Meets| -> bool {
        let v = ir.strip_mov(v);
        let Some(&s) = ir.def_inst.get(&v) else { return false };
        let si = ir.inst(s);
        if !matches!(si.name(), "v_add_co_u32" | "v_add_nc_u32") {
            return false;
        }
        let Fields::Valu(sv) = &si.fields else { return false };
        if sv.src.len() < 2 {
            return false;
        }
        let (Some(sa), Some(sb)) = (read_op(si, &sv.src[0]), read_op(si, &sv.src[1])) else {
            return false;
        };
        (is_blas_shl8(sa, meets) && match_node_byte_offset(ir, st, sb, tri_ptrs, load_cond, meets))
            || (is_blas_shl8(sb, meets) && match_node_byte_offset(ir, st, sa, tri_ptrs, load_cond, meets))
    };

    let is_mul12 = |v: Value| -> bool {
        let v = ir.strip_mov(v);
        let Some(&s) = ir.def_inst.get(&v) else { return false };
        let si = ir.inst(s);
        matches!(si.name(), "v_mul_u32_u24" | "v_mul_lo_u32")
            && matches!(&si.fields, Fields::Valu(sv) if sv.src.len() >= 2 && (const_u32(&sv.src[0]) == Some(12) || const_u32(&sv.src[1]) == Some(12)))
    };

    let mut seen = HashSet::new();
    let mut work = vec![(addr_lo, inst_off.max(0) as u32)];
    while let Some((base_lo, off)) = work.pop() {
        if !seen.insert((base_lo, off)) || seen.len() > 24 {
            continue;
        }
        let (ov, new_ok) = guarded_vgpr_split(ir, st, base_lo, load_cond, meets);
        if let Some(o) = ov {
            work.push((o, off));
        }
        if !new_ok {
            continue;
        }
        if is_blas_shl8(base_lo, meets) {
            return Some(TriNodeOff::BlasHeader(off));
        }

        let Some(&site) = ir.def_inst.get(&base_lo) else { continue };
        let inst = ir.inst(site);
        if let Some((next, k)) = peel_const_byte_offset_step(inst) {
            work.push((next, off + k));
        }
        if inst.name() == "v_mov_b32"
            && let Fields::Valu(val) = &inst.fields
            && val.src.len() == 1
            && let Some(s) = read_op(inst, &val.src[0])
        {
            work.push((s, off));
            continue;
        }
        if !matches!(inst.name(), "v_add_co_u32" | "v_add_nc_u32") {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else { continue };
        if v.src.len() < 2 {
            continue;
        }
        let (Some(a), Some(b)) = (read_op(inst, &v.src[0]), read_op(inst, &v.src[1])) else {
            continue;
        };

        if off == 0
            && ((is_mul12(a) && is_tri_node_base(b, meets))
                || (is_mul12(b) && is_tri_node_base(a, meets)))
        {
            return Some(TriNodeOff::VertexDynamic);
        }

        for (x, y) in [(a, b), (b, a)] {
            if !is_blas_shl8(x, meets) {
                continue;
            }
            if match_node_byte_offset(ir, st, y, tri_ptrs, load_cond, meets) {
                return Some(TriNodeOff::Fixed(off));
            }
            let y = ir.strip_mov(y);
            if let Some(&ys) = ir.def_inst.get(&y) {
                let yi = ir.inst(ys);
                if matches!(yi.name(), "v_add_co_u32" | "v_add_nc_u32")
                    && let Fields::Valu(yv) = &yi.fields
                    && yv.src.len() >= 2
                    && let (Some(ya), Some(yb)) = (read_op(yi, &yv.src[0]), read_op(yi, &yv.src[1]))
                {
                    for (p1, p2) in [(ya, yb), (yb, ya)] {
                        if match_node_byte_offset(ir, st, p1, tri_ptrs, load_cond, meets)
                            && is_prim_id_subtri_offset(ir, p2)
                        {
                            return Some(TriNodeOff::PrimIdDynamic);
                        }
                    }
                }
            }
        }
    }
    None
}

fn is_prim_id_subtri_offset(ir: &IrIndex<'_>, v: Value) -> bool {
    let v = ir.strip_mov(v);
    let Some(&s) = ir.def_inst.get(&v) else { return false };
    let inst = ir.inst(s);
    match (inst.name(), &inst.fields) {
        ("v_lshl_add_u32", Fields::Valu(val))
            if val.src.len() >= 3
                && const_u32(&val.src[1]) == Some(2)
                && const_u32(&val.src[2]) == Some(52) =>
        {
            true
        }
        ("v_cndmask_b32", Fields::Valu(val)) if val.src.len() >= 2 => {
            if const_u32(&val.src[0]) == Some(52)
                && let Some(r) = read_op(inst, &val.src[1])
            {
                return is_prim_id_subtri_offset(ir, r);
            }
            if const_u32(&val.src[1]) == Some(52)
                && let Some(r) = read_op(inst, &val.src[0])
            {
                return is_prim_id_subtri_offset(ir, r);
            }
            false
        }
        _ => false,
    }
}

fn blas_base_has_unhandled_load(
    ir: &IrIndex<'_>,
    start: Value,
    handled_loads: &HashSet<Site>,
    allowed_blocks: &HashSet<usize>,
) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if !allowed_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                let explicitly_read = ui
                    .reads
                    .iter()
                    .any(|&(reg, rv)| rv == v && is_explicit_read(ui, reg));
                if !explicitly_read {
                    continue;
                }
                if ui.name().starts_with("global_load_") {
                    if !handled_loads.contains(&u) {
                        if std::env::var("LEILA_HW_RT_WHY").ok().as_deref() == Some("2") {
                            eprintln!(
                                "  HWRT-WHY2 unhandled BLAS load at B{}:{} ({:#x}) {}",
                                u.0, u.1, ui.machine.offset, ui.name()
                            );
                        }
                        return true;
                    }
                    continue;
                }
                let is_addr_op = matches!(
                    ui.name(),
                    "v_mov_b32"
                        | "v_cndmask_b32"
                        | "v_lshlrev_b64"
                        | "v_lshrrev_b64"
                        | "v_lshlrev_b32"
                        | "v_lshrrev_b32"
                        | "v_add_co_u32"
                        | "v_add_co_ci_u32"
                        | "v_add_nc_u32"
                        | "v_sub_co_u32"
                        | "v_sub_co_ci_u32"
                        | "v_sub_nc_u32"
                        | "v_add3_u32"
                        | "v_lshl_add_u32"
                        | "v_or_b32"
                        | "v_and_b32"
                        | "v_xor_b32"
                        | "v_and_or_b32"
                        | "v_or3_b32"
                        | "v_bfi_b32"
                        | "v_bfe_u32"
                );
                if !is_addr_op {
                    continue;
                }
                for &(wreg, w) in &ui.writes {
                    if matches!(wreg, Reg::V(_)) {
                        work.push(w);
                    }
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, pi) in puses {
                if allowed_blocks.contains(&pb) && matches!(ir.p.blocks[pb].phis[pi].reg, Reg::V(_)) {
                    work.push(ir.p.blocks[pb].phis[pi].value);
                }
            }
        }
    }
    false
}

fn collect_dead_preloop_sites(
    ir: &IrIndex<'_>,
    tlas: &TlasInfo,
    header: usize,
    loop_blocks: &HashSet<usize>,
    dead_sites: &mut Vec<Site>,
) {
    for &lo_v in &tlas.tlas_lo_vals {
        let Some(uses) = ir.inst_uses.get(&lo_v) else { continue };
        for &u in uses {
            if loop_blocks.contains(&u.0) {
                continue;
            }
            let ui = ir.inst(u);
            if ui.name() == "s_or_b32"
                && let Fields::Sop { src, .. } = &ui.fields
                && src.iter().any(|o| const_u32(o) == Some(48))
                && let Some(or_w) = primary_write(ui)
            {
                let mut cand = vec![or_w];
                let mut ci = 0;
                while ci < cand.len() {
                    let cv = cand[ci];
                    ci += 1;
                    if let Some(u2s) = ir.inst_uses.get(&cv) {
                        for &u2 in u2s {
                            if loop_blocks.contains(&u2.0) {
                                continue;
                            }
                            let u2i = ir.inst(u2);
                            if u2i.name() == "v_mov_b32"
                                && let Some(w2) = primary_write(u2i)
                                && !cand.contains(&w2)
                            {
                                cand.push(w2);
                            } else if u2i.name() == "global_load_dword"
                                && let Some(root_val) = primary_write(u2i)
                                && only_feeds_loop(ir, root_val, loop_blocks)
                            {
                                dead_sites.push(u2);
                            }
                        }
                    }
                }
            }
        }
    }

    for phi in &ir.p.blocks[header].phis {
        let Some(entry_v) = ir.header_phi_entry_val(phi.value, loop_blocks) else {
            continue;
        };
        let sp = ir.strip_mov(entry_v);
        let Some(&shl_site) = ir.def_inst.get(&sp) else { continue };
        let shl_inst = ir.inst(shl_site);
        if shl_inst.name() != "v_lshlrev_b32" {
            continue;
        }
        let Fields::Valu(sv) = &shl_inst.fields else { continue };
        if sv.src.len() < 2 || const_u32(&sv.src[0]) != Some(2) {
            continue;
        }
        let Some(mb_v) = read_op(shl_inst, &sv.src[1]) else { continue };
        let Some(&mb_site) = ir.def_inst.get(&mb_v) else { continue };
        let mb_name = ir.inst(mb_site).name();
        let mb_lo_pair = if mb_name == "v_mbcnt_lo_u32_b32" {
            None
        } else if mb_name == "v_mbcnt_hi_u32_b32" {
            if let Fields::Valu(mv) = &ir.inst(mb_site).fields
                && let Some(lo_op) = mv.src.get(1)
                && let Some(lo_v) = read_op(ir.inst(mb_site), lo_op)
                && let Some(&lo_site) = ir.def_inst.get(&lo_v)
                && ir.inst(lo_site).name() == "v_mbcnt_lo_u32_b32"
            {
                Some((lo_v, lo_site))
            } else {
                continue;
            }
        } else {
            continue;
        };
        let only_explicitly_used_by = |v: Value, allowed_site: Site| -> bool {
            let inst_ok = ir.inst_uses.get(&v).is_none_or(|us| {
                us.iter().all(|&s| {
                    if s == allowed_site || loop_blocks.contains(&s.0) {
                        return true;
                    }
                    let ui = ir.inst(s);
                    !ui.reads
                        .iter()
                        .any(|&(reg, rv)| rv == v && is_explicit_read(ui, reg))
                })
            });
            if !inst_ok {
                return false;
            }
            ir.phi_uses
                .get(&v)
                .is_none_or(|ps| ps.iter().all(|&(pb, _)| loop_blocks.contains(&pb)))
        };

        let mut ds_writes = Vec::new();
        let mut all_dead = true;
        if let Some(uses) = ir.inst_uses.get(&sp) {
            for &u in uses {
                if loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if !ui
                    .reads
                    .iter()
                    .any(|&(reg, rv)| rv == sp && is_explicit_read(ui, reg))
                {
                    continue;
                }
                if ui.name() == "ds_write_b32"
                    && let Fields::Ds { data, .. } = &ui.fields
                    && data.first().and_then(|d| read_op(ui, d)).and_then(|dv| ir.const_val(dv)) == Some(u32::MAX)
                {
                    ds_writes.push(u);
                } else if ui.name() == "v_mov_b32"
                    && let Some(w) = primary_write(ui)
                    && only_feeds_loop(ir, w, loop_blocks)
                {
                } else {
                    all_dead = false;
                }
            }
        }
        if all_dead && !ds_writes.is_empty() {
            dead_sites.extend(ds_writes);
            if only_explicitly_used_by(mb_v, shl_site) {
                dead_sites.push(mb_site);
                dead_sites.push(shl_site);
                if let Some((lo_v, lo_site)) = mb_lo_pair
                    && only_explicitly_used_by(lo_v, mb_site)
                {
                    dead_sites.push(lo_site);
                }
            }
        }
    }
}

fn collect_dead_preloop_bvh32_sites(
    ir: &IrIndex<'_>,
    preloop_regs: &[Value],
    all_lifted_blocks: &HashSet<usize>,
    dead_sites: &mut HashMap<Site, u32>,
) {
    let mut visited = HashSet::new();
    let mut work: Vec<Value> = preloop_regs.to_vec();
    while let Some(v) = work.pop() {
        if !visited.insert(v) {
            continue;
        }
        let Some(&site) = ir.def_inst.get(&v) else {
            continue;
        };
        if all_lifted_blocks.contains(&site.0) {
            continue;
        }
        let inst = ir.inst(site);
        let name = inst.name();
        if !matches!(name, "v_writelane_b32" | "v_mbcnt_lo_u32_b32" | "v_mbcnt_hi_u32_b32") {
            continue;
        }
        let only_dead = ir.inst_uses.get(&v).is_none_or(|us| {
            us.iter().all(|&u| {
                if all_lifted_blocks.contains(&u.0) || dead_sites.contains_key(&u) {
                    return true;
                }
                let ui = ir.inst(u);
                !ui.reads
                    .iter()
                    .any(|&(reg, rv)| rv == v && is_explicit_read(ui, reg))
            })
        }) && ir.phi_uses.get(&v).is_none_or(|ps| {
            ps.iter().all(|&(pb, _)| all_lifted_blocks.contains(&pb))
        });
        if only_dead {
            dead_sites.insert(site, 0);
            for &(_, rv) in &inst.reads {
                work.push(rv);
            }
        }
    }
}

fn only_feeds_loop(ir: &IrIndex<'_>, start: Value, loop_blocks: &HashSet<usize>) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![start];
    while let Some(v) = work.pop() {
        if !seen.insert(v) {
            continue;
        }
        if let Some(uses) = ir.inst_uses.get(&v) {
            for &u in uses {
                if loop_blocks.contains(&u.0) {
                    continue;
                }
                let ui = ir.inst(u);
                if !ui
                    .reads
                    .iter()
                    .any(|&(reg, rv)| rv == v && is_explicit_read(ui, reg))
                {
                    continue;
                }
                if ui.name() == "v_mov_b32"
                    && let Some(w) = primary_write(ui)
                {
                    work.push(w);
                } else {
                    return false;
                }
            }
        }
        if let Some(puses) = ir.phi_uses.get(&v) {
            for &(pb, _) in puses {
                if !loop_blocks.contains(&pb) {
                    return false;
                }
            }
        }
    }
    true
}

impl<'a> Lower<'a> {
    pub(super) fn emit_ray_query(&mut self, header_block: usize) -> Result<(), Stop> {
        let qidx = self.rq.by_header[&header_block];
        let q = self.rq.query_list[qidx].clone();
        let offset = self.x.p.blocks[header_block].offset;
        let fail = |w: Why| Stop::Fail(crate::ShaderError::Unsupported { offset, what: w });

        let p = self.x.p;
        if q.entry_preds.len() == 1 {
            let ep = q.entry_preds[0];
            let ep_idx = p.blocks[header_block]
                .preds
                .iter()
                .position(|&x| x == ep)
                .unwrap();
            for phi in &p.blocks[header_block].phis {
                if matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                    continue;
                }
                let arg = phi.args[ep_idx];
                let val = match self.get(arg) {
                    Ok(v) => v,
                    Err(w) => Val::Missing(w),
                };
                self.vals.insert(phi.value, val);
            }
        } else {
            for (pi, phi) in p.blocks[header_block].phis.iter().enumerate() {
                let val = match phi.reg {
                    Reg::S(c) if c == EXEC || c == EXEC + 1 => Val::Missing("a lane mask"),
                    _ if self.bad.contains_key(&phi.value) => Val::Missing(self.bad[&phi.value]),
                    Reg::Scc => {
                        let v = self.s.m.phi(self.cur, self.s.t.i1);
                        self.data_phis.push((v, header_block, pi));
                        Val::Bit(v)
                    }
                    _ => {
                        let v = self.s.m.phi(self.cur, self.s.t.i32);
                        self.data_phis.push((v, header_block, pi));
                        Val::I32(v)
                    }
                };
                self.vals.insert(phi.value, val);
            }
        }

        let rq = self.s.allocate_ray_query(self.s.entry, q.const_ray_flags);
        self.rq_handles.insert(qidx, rq);
        let tlas_handle = match q.tlas {
            TlasSource::RootTable { tlas_slot, .. } => self.s.root_tlas_handle(tlas_slot),
            TlasSource::Heap { const_off, dynamic } => {
                let c = self.cur;
                let mut byte = self.s.m.i32(const_off);
                if let Some(dv) = dynamic {
                    let d = self.i32_of(dv).map_err(fail)?;
                    byte = self.s.m.bin(c, Bin::Add, byte, d);
                }
                let k5 = self.s.m.i32(5);
                let idx = self.s.m.bin(c, Bin::LShr, byte, k5);
                self.s.heap_handle(c, idx, false, false, (16, 0))
            }
        };

        let mut origin = [rq; 3];
        let mut dir = [rq; 3];
        for c in 0..3 {
            let ov = self.i32_of(q.origin_vals[c]).map_err(fail)?;
            let dv = self.i32_of(q.dir_vals[c]).map_err(fail)?;
            origin[c] = self.as_float(ov);
            dir[c] = self.as_float(dv);
        }
        let tmax_i32 = self.i32_of(q.tmax_val).map_err(fail)?;
        let tmax = self.as_float(tmax_i32);
        let tmin = match q.tmin {
            TMin::Zero => self.s.m.f32(0.0f32.to_bits()),
            TMin::Value(v) => {
                let tv = self.i32_of(v).map_err(fail)?;
                self.as_float(tv)
            }
        };
        let entry_blk = self.cur;
        let instance_mask = match q.instance_mask {
            InstanceMask::Const(m) => self.s.m.i32(u32::from(m)),
            InstanceMask::Value(v) => {
                let mv = self.i32_of(v).map_err(fail)?;
                let kff = self.s.m.i32(0xFF);
                self.s.m.bin(entry_blk, Bin::And, mv, kff)
            }
            InstanceMask::ValueShr24(v) => {
                let mv = self.i32_of(v).map_err(fail)?;
                let k24 = self.s.m.i32(24);
                self.s.m.bin(entry_blk, Bin::LShr, mv, k24)
            }
        };
        let mut acc_inits = Vec::with_capacity(q.accumulators.len());
        for (ai, acc) in q.accumulators.iter().enumerate() {
            let iv = self.i32_of(acc.header_phi).map_err(|w| {
                if why_enabled() {
                    eprintln!("  HWRT-EMIT-ERR Q{qidx} at {offset:#x}: acc[{ai}].header_phi {:?}: {w}", acc.header_phi);
                }
                fail(w)
            })?;
            acc_inits.push(iv);
        }

        let zero = self.s.m.i32(0);
        let active_guard = if let Some(mask_v) = q.active_mask
            && let Some(&b_node) = self.x.st.masks.get(&mask_v)
            && self.x.st.bools.meet_seen(
                &[(self.x.st.reach[header_block], true), (b_node, false)],
                &mut crate::structure::Meets::default(),
            )
        {
            let active_cond = self.boolean(b_node, entry_blk).map_err(fail)?;
            let mut live_inits = Vec::with_capacity(q.live_outs.len());
            for &(_, kind, init_phi) in &q.live_outs {
                let iv = match kind {
                    LiveOutKind::IterOverflowZero | LiveOutKind::DeadZero => zero,
                    LiveOutKind::Accumulator(ai) => acc_inits[ai],
                    LiveOutKind::CommittedRayT => tmax_i32,
                    _ => init_phi
                        .and_then(|hp| self.i32_of(hp).ok())
                        .unwrap_or(zero),
                };
                live_inits.push(iv);
            }
            let trace_blk = self.s.m.new_block();
            let merge_blk = self.s.m.new_block();
            self.s
                .m
                .terminate(entry_blk, Term::CondBr(active_cond, trace_blk, merge_blk));
            self.cur = trace_blk;
            Some((trace_blk, merge_blk, live_inits))
        } else {
            None
        };

        let trace_c = self.cur;

        let dyn_flags = match q.dyn_ray_flags {
            Some(df) => self.i32_of(df).map_err(fail)?,
            None => self.s.m.i32(0),
        };
        self.s.ray_query_trace_inline(
            trace_c,
            rq,
            tlas_handle,
            dyn_flags,
            instance_mask,
            origin,
            tmin,
            dir,
            tmax,
        );

        let proceed_hdr = self.s.m.new_block();
        let done_blk = self.s.m.new_block();
        self.s.m.terminate(trace_c, Term::Br(proceed_hdr));

        let i32t = self.s.t.i32;
        let mut acc_phis = Vec::with_capacity(q.accumulators.len());
        for _ in &q.accumulators {
            acc_phis.push(self.s.m.phi(proceed_hdr, i32t));
        }

        let has_more = self.s.ray_query_proceed(proceed_hdr, rq);

        if let Some(cb) = &q.callback {
            let cb_check = self.s.m.new_block();
            let cb_body = self.s.m.new_block();
            let cb_latch = self.s.m.new_block();
            self.s
                .m
                .terminate(proceed_hdr, Term::CondBr(has_more, cb_check, done_blk));

            let ctype = self.s.ray_query_state_i32(cb_check, rq, rq_op::CANDIDATE_TYPE);
            let k0 = self.s.m.i32(0);
            let is_tri = self.s.m.cmp(cb_check, pred::EQ, ctype, k0);
            self.s
                .m
                .terminate(cb_check, Term::CondBr(is_tri, cb_body, cb_latch));

            self.cur = cb_body;
            let cand_t_f = self
                .s
                .ray_query_state_f32(cb_body, rq, rq_op::CANDIDATE_TRIANGLE_RAY_T);
            let cand_t_i = self.as_int(cand_t_f);
            self.vals.insert(cb.cand_t, Val::I32(cand_t_i));

            let cand_ff_b =
                self.s
                    .ray_query_state_i1(cb_body, rq, rq_op::CANDIDATE_TRIANGLE_FRONT_FACE);
            let k_fe = self.s.m.i32(0xfe);
            let k_ff = self.s.m.i32(0xff);
            let cand_ff_i = self.s.m.select(cb_body, cand_ff_b, k_fe, k_ff);
            if let Some(ff_v) = cb.cand_ff {
                self.vals.insert(ff_v, Val::I32(cand_ff_i));
            }
            if let Some(inv_v) = cb.cand_inv_d {
                let pos1 = self.s.m.i32(1.0f32.to_bits());
                let neg1 = self.s.m.i32((-1.0f32).to_bits());
                let synth_inv_d = self.s.m.select(cb_body, cand_ff_b, pos1, neg1);
                self.vals.insert(inv_v, Val::I32(synth_inv_d));
            }
            if let Some(u_v) = cb.cand_u {
                let u_f = self.s.ray_query_state_vec_f32(
                    cb_body,
                    rq,
                    rq_op::CANDIDATE_TRIANGLE_BARYCENTRICS,
                    0,
                );
                let u_i = self.as_int(u_f);
                self.vals.insert(u_v, Val::I32(u_i));
            }
            if let Some(v_v) = cb.cand_v {
                let v_f = self.s.ray_query_state_vec_f32(
                    cb_body,
                    rq,
                    rq_op::CANDIDATE_TRIANGLE_BARYCENTRICS,
                    1,
                );
                let v_i = self.as_int(v_f);
                self.vals.insert(v_v, Val::I32(v_i));
            }
            let k8 = self.s.m.i32(8);
            for &ct_v in &cb.cand_tris {
                self.vals.insert(ct_v, Val::I32(k8));
            }
            for &ci_v in &cb.cand_insts {
                self.vals.insert(ci_v, Val::I32(k8));
            }
            for &cf_v in &cb.cand_flags {
                self.vals.insert(cf_v, Val::I32(zero));
            }
            let old_t_f = self.s.ray_query_state_f32(cb_body, rq, rq_op::COMMITTED_RAY_T);
            let old_t_i = self.as_int(old_t_f);
            self.vals.insert(cb.committed_t_old, Val::I32(old_t_i));
            if cb.committed_tri_old.is_some() || cb.committed_inst_old.is_some() {
                let st_i = self
                    .s
                    .ray_query_state_i32(cb_body, rq, rq_op::COMMITTED_STATUS);
                let k1 = self.s.m.i32(1);
                let is_hit = self.s.m.cmp(cb_body, pred::EQ, st_i, k1);
                let sent = self.s.m.select(cb_body, is_hit, k8, zero);
                if let Some(v) = cb.committed_tri_old {
                    self.vals.insert(v, Val::I32(sent));
                }
                if let Some(v) = cb.committed_inst_old {
                    self.vals.insert(v, Val::I32(sent));
                }
            }
            if let Some(v) = cb.committed_u_old {
                let u_f = self.s.ray_query_state_vec_f32(
                    cb_body,
                    rq,
                    rq_op::COMMITTED_TRIANGLE_BARYCENTRICS,
                    0,
                );
                let u_i = self.as_int(u_f);
                self.vals.insert(v, Val::I32(u_i));
            }
            if let Some(v) = cb.committed_v_old {
                let v_f = self.s.ray_query_state_vec_f32(
                    cb_body,
                    rq,
                    rq_op::COMMITTED_TRIANGLE_BARYCENTRICS,
                    1,
                );
                let v_i = self.as_int(v_f);
                self.vals.insert(v, Val::I32(v_i));
            }
            if let Some(v) = cb.committed_ff_old {
                let ff_b =
                    self.s
                        .ray_query_state_i1(cb_body, rq, rq_op::COMMITTED_TRIANGLE_FRONT_FACE);
                let ff_i = self.s.m.select(cb_body, ff_b, k_fe, k_ff);
                self.vals.insert(v, Val::I32(ff_i));
            }
            for &(rv, src_v) in &cb.forwarded_in_loop_vals {
                if !self.vals.contains_key(&rv)
                    && let Ok(v) = self.get(src_v)
                {
                    self.vals.insert(rv, v);
                }
            }
            for (acc, &ap) in q.accumulators.iter().zip(&acc_phis) {
                self.vals.insert(acc.header_phi, Val::I32(ap));
                for &v in &acc.in_loop_vals {
                    self.vals.insert(v, Val::I32(ap));
                }
            }
            for &(lv, kind) in &cb.prebound_lanes {
                let bit = match kind {
                    PreboundLane::Const(truth) => self.s.m.bool(truth),
                    PreboundLane::CandFrontFace => cand_ff_b,
                };
                self.lane_bits.insert(lv, bit);
            }
            for &pid in &cb.prebound_mask_phis {
                self.mask_phis.insert(pid, self.s.m.bool(true));
            }
            for &old_v in &cb.dead_old_dsts {
                self.vals.entry(old_v).or_insert(Val::I32(zero));
            }

            let cb_end_dxil = match &cb.kind {
                CallbackKind::Inline { block, start, end } => {
                    self.cur_ir = *block;
                    for i in *start..*end {
                        self.inst(*block, i)?;
                    }
                    self.cur
                }
                CallbackKind::Blocks { blocks, merge_block } => {
                    let cb_commit_blk = self.s.m.new_block();
                    let saved_merge = self.block[*merge_block];
                    self.block[*merge_block] = Some(cb_commit_blk);

                    let cb_set: HashSet<usize> = blocks.iter().copied().collect();
                    for &b in blocks {
                        let is_hdr = p.blocks[b]
                            .preds
                            .iter()
                            .any(|&pr| cb_set.contains(&pr) && self.rpo[b] <= self.rpo[pr]);
                        if is_hdr {
                            let blk = self.block[b].expect("reachable");
                            let phi = self.s.m.phi(blk, self.s.t.i32);
                            self.counters.insert(b, (phi, Vec::new()));
                        }
                    }

                    let cb_entry_dxil = self.block[blocks[0]].expect("reachable");
                    self.enter_loop(header_block, blocks[0], cb_body);
                    self.s.m.terminate(cb_body, Term::Br(cb_entry_dxil));

                    for &b in blocks {
                        self.cur = self.block[b].expect("reachable");
                        self.cur_ir = b;
                        for (pi, phi) in p.blocks[b].phis.iter().enumerate() {
                            let val = match phi.reg {
                                Reg::S(c) if c == EXEC || c == EXEC + 1 => Val::Missing("a lane mask"),
                                _ if self.bad.contains_key(&phi.value) => {
                                    Val::Missing(self.bad[&phi.value])
                                }
                                Reg::Scc => {
                                    let v = self.s.m.phi(self.cur, self.s.t.i1);
                                    self.data_phis.push((v, b, pi));
                                    Val::Bit(v)
                                }
                                _ => {
                                    let v = self.s.m.phi(self.cur, self.s.t.i32);
                                    self.data_phis.push((v, b, pi));
                                    Val::I32(v)
                                }
                            };
                            self.vals.insert(phi.value, val);
                        }
                        self.lds_run = None;
                        let mut i = 0;
                        while i < p.blocks[b].insts.len() {
                            self.inst(b, i)?;
                            if let Some(end) =
                                self.sections.get(&b).and_then(|s| s.get(&i)).map(|s| s.end)
                            {
                                for j in i + 1..end {
                                    let inst = &p.blocks[b].insts[j];
                                    if super::whole_wave_side_effect(inst) {
                                        return Err(fail("a side effect in a whole-wave section"));
                                    }
                                    self.section_inst(b, j, i);
                                }
                                i = end;
                                continue;
                            }
                            i += 1;
                        }
                        self.exit(b)?;
                        self.tail[b] = Some(self.cur);
                    }

                    self.block[*merge_block] = saved_merge;
                    cb_commit_blk
                }
            };

            self.cur = cb_end_dxil;
            let mut acc_nexts = Vec::with_capacity(q.accumulators.len());
            for (ai, acc) in q.accumulators.iter().enumerate() {
                let nv = self.i32_of(acc.next_val).map_err(|w| {
                    if why_enabled() {
                        eprintln!("  HWRT-EMIT-ERR Q{qidx} at {offset:#x}: acc[{ai}].next_val {:?}: {w}", acc.next_val);
                    }
                    fail(w)
                })?;
                acc_nexts.push(nv);
            }

            let commit_cond = match cb.commit_decision {
                CommitDecision::Always => Some(self.s.m.bool(true)),
                CommitDecision::Never => None,
                CommitDecision::Mask { mask_val, invert } => {
                    let &b_node = self
                        .x
                        .st
                        .masks
                        .get(&mask_val)
                        .ok_or_else(|| fail("callback commit mask not tracked"))?;
                    let mut cond = self.boolean(b_node, cb_end_dxil).map_err(fail)?;
                    if invert {
                        let t = self.s.m.bool(true);
                        cond = self.s.m.bin(cb_end_dxil, Bin::Xor, cond, t);
                    }
                    Some(cond)
                }
            };

            if let Some(cond) = commit_cond {
                let do_commit = self.s.m.new_block();
                self.s
                    .m
                    .terminate(cb_end_dxil, Term::CondBr(cond, do_commit, cb_latch));
                self.s.ray_query_commit_non_opaque(do_commit, rq);
                if cb.abort_on_commit {
                    self.s.ray_query_abort(do_commit, rq);
                }
                self.s.m.terminate(do_commit, Term::Br(cb_latch));
                for ((acc_phi, &init), &next_v) in
                    acc_phis.iter().zip(&acc_inits).zip(&acc_nexts)
                {
                    let latch_phi = self.s.m.phi(cb_latch, i32t);
                    self.s.m.set_phi(
                        latch_phi,
                        vec![
                            (*acc_phi, cb_check),
                            (next_v, cb_end_dxil),
                            (next_v, do_commit),
                        ],
                    );
                    self.s
                        .m
                        .set_phi(*acc_phi, vec![(init, trace_c), (latch_phi, cb_latch)]);
                }
            } else {
                self.s.m.terminate(cb_end_dxil, Term::Br(cb_latch));
                for ((acc_phi, &init), &next_v) in
                    acc_phis.iter().zip(&acc_inits).zip(&acc_nexts)
                {
                    let latch_phi = self.s.m.phi(cb_latch, i32t);
                    self.s
                        .m
                        .set_phi(latch_phi, vec![(*acc_phi, cb_check), (next_v, cb_end_dxil)]);
                    self.s
                        .m
                        .set_phi(*acc_phi, vec![(init, trace_c), (latch_phi, cb_latch)]);
                }
            }
            self.s.m.terminate(cb_latch, Term::Br(proceed_hdr));
        } else {
            self.s
                .m
                .terminate(proceed_hdr, Term::CondBr(has_more, proceed_hdr, done_blk));
        }

        self.cur = done_blk;
        let mut cached_t: Option<V> = None;
        let mut cached_sent: Option<V> = None;
        let mut cached_u: Option<V> = None;
        let mut cached_v: Option<V> = None;
        let mut cached_ff: Option<V> = None;

        let mut acc_outs = acc_phis.clone();
        if min_t_clamp() && q.accumulators.iter().any(|a| a.min_t) {
            let t_f = self.s.ray_query_state_f32(done_blk, rq, rq_op::COMMITTED_RAY_T);
            cached_t = Some(self.as_int(t_f));
            for (i, a) in q.accumulators.iter().enumerate() {
                if a.min_t {
                    let acc_f = self.as_float(acc_phis[i]);
                    let nearer = self.s.m.cmp(done_blk, pred::OLT, acc_f, t_f);
                    acc_outs[i] = self.s.m.select(done_blk, nearer, acc_phis[i], acc_inits[i]);
                }
            }
        }

        let mut rq_live_vals = Vec::with_capacity(q.live_outs.len());
        for &(_, kind, _) in &q.live_outs {
            let v = match kind {
                LiveOutKind::CommittedRayT => *cached_t.get_or_insert_with(|| {
                    let f = self.s.ray_query_state_f32(done_blk, rq, rq_op::COMMITTED_RAY_T);
                    self.as_int(f)
                }),
                LiveOutKind::CommittedHitSentinel => *cached_sent.get_or_insert_with(|| {
                    let st_i = self
                        .s
                        .ray_query_state_i32(done_blk, rq, rq_op::COMMITTED_STATUS);
                    let k1 = self.s.m.i32(1);
                    let hit = self.s.m.cmp(done_blk, pred::EQ, st_i, k1);
                    let k8 = self.s.m.i32(8);
                    self.s.m.select(done_blk, hit, k8, zero)
                }),
                LiveOutKind::CommittedBaryU => *cached_u.get_or_insert_with(|| {
                    let f = self.s.ray_query_state_vec_f32(
                        done_blk,
                        rq,
                        rq_op::COMMITTED_TRIANGLE_BARYCENTRICS,
                        0,
                    );
                    self.as_int(f)
                }),
                LiveOutKind::CommittedBaryV => *cached_v.get_or_insert_with(|| {
                    let f = self.s.ray_query_state_vec_f32(
                        done_blk,
                        rq,
                        rq_op::COMMITTED_TRIANGLE_BARYCENTRICS,
                        1,
                    );
                    self.as_int(f)
                }),
                LiveOutKind::CommittedFrontFace => *cached_ff.get_or_insert_with(|| {
                    let ff = self.s.ray_query_state_i1(
                        done_blk,
                        rq,
                        rq_op::COMMITTED_TRIANGLE_FRONT_FACE,
                    );
                    let k_fe = self.s.m.i32(0xfe);
                    let k_ff = self.s.m.i32(0xff);
                    self.s.m.select(done_blk, ff, k_fe, k_ff)
                }),
                LiveOutKind::IterOverflowZero | LiveOutKind::DeadZero => zero,
                LiveOutKind::Accumulator(idx) => acc_outs[idx],
            };
            rq_live_vals.push(v);
        }

        let final_blk = if let Some((_, merge_blk, live_inits)) = active_guard {
            self.s.m.terminate(done_blk, Term::Br(merge_blk));
            self.cur = merge_blk;
            for ((&(val, kind, _), &rq_v), &init_v) in
                q.live_outs.iter().zip(&rq_live_vals).zip(&live_inits)
            {
                let merged = if matches!(kind, LiveOutKind::IterOverflowZero | LiveOutKind::DeadZero) {
                    zero
                } else {
                    let phi = self.s.m.phi(merge_blk, i32t);
                    self.s
                        .m
                        .set_phi(phi, vec![(rq_v, done_blk), (init_v, entry_blk)]);
                    phi
                };
                self.vals.insert(val, Val::I32(merged));
            }
            merge_blk
        } else {
            for (&(val, _, _), &rq_v) in q.live_outs.iter().zip(&rq_live_vals) {
                self.vals.insert(val, Val::I32(rq_v));
            }
            done_blk
        };

        self.tail[q.latch] = Some(final_blk);
        if self.rpo[q.exit] > self.rpo[q.latch] {
            self.enter_loop(q.latch, q.exit, final_blk);
        }
        let exit_dxil = self.block[q.exit].expect("reachable exit");
        self.s.m.terminate(final_blk, Term::Br(exit_dxil));
        Ok(())
    }

    fn emit_rq_attr_words(&mut self, rq: V, candidate: bool, kind: AttrKind) -> Vec<V> {
        let c = self.cur;
        match kind {
            AttrKind::InstanceId => {
                let op = if candidate {
                    rq_op::CANDIDATE_INSTANCE_ID
                } else {
                    rq_op::COMMITTED_INSTANCE_ID
                };
                vec![self.s.ray_query_state_i32(c, rq, op)]
            }
            AttrKind::InstanceContribution => {
                let op = if candidate {
                    rq_op::CANDIDATE_INSTANCE_CONTRIBUTION
                } else {
                    rq_op::COMMITTED_INSTANCE_CONTRIBUTION
                };
                vec![self.s.ray_query_state_i32(c, rq, op)]
            }
            AttrKind::InstanceIndex => {
                let op = if candidate {
                    rq_op::CANDIDATE_INSTANCE_INDEX
                } else {
                    rq_op::COMMITTED_INSTANCE_INDEX
                };
                vec![self.s.ray_query_state_i32(c, rq, op)]
            }
            AttrKind::GeometryIndexShl8 => {
                let op = if candidate {
                    rq_op::CANDIDATE_GEOMETRY_INDEX
                } else {
                    rq_op::COMMITTED_GEOMETRY_INDEX
                };
                let g = self.s.ray_query_state_i32(c, rq, op);
                let k8 = self.s.m.i32(8);
                vec![self.s.m.bin(c, Bin::Shl, g, k8)]
            }
            AttrKind::PrimitiveIndex => {
                let op = if candidate {
                    rq_op::CANDIDATE_PRIMITIVE_INDEX
                } else {
                    rq_op::COMMITTED_PRIMITIVE_INDEX
                };
                vec![self.s.ray_query_state_i32(c, rq, op)]
            }
            AttrKind::ObjToWorldRow(row) => {
                let op = if candidate {
                    rq_op::CANDIDATE_OBJ_TO_WORLD_3X4
                } else {
                    rq_op::COMMITTED_OBJ_TO_WORLD_3X4
                };
                (0..4u8)
                    .map(|col| {
                        let f = self.s.ray_query_state_matrix_f32(c, rq, op, row, col);
                        self.as_int(f)
                    })
                    .collect()
            }
            AttrKind::ConstU32(k) => vec![self.s.m.i32(k)],
            AttrKind::SynthTriVertex(0) => {
                let z = self.s.m.i32(0);
                vec![z, z, z]
            }
            AttrKind::SynthTriVertex(idx) => {
                let (dir_op, ff_op) = if candidate {
                    (rq_op::CANDIDATE_OBJECT_RAY_DIR, rq_op::CANDIDATE_TRIANGLE_FRONT_FACE)
                } else {
                    (rq_op::COMMITTED_OBJECT_RAY_DIR, rq_op::COMMITTED_TRIANGLE_FRONT_FACE)
                };
                let dx = self.s.ray_query_state_vec_f32(c, rq, dir_op, 0);
                let dy = self.s.ray_query_state_vec_f32(c, rq, dir_op, 1);
                let dz = self.s.ray_query_state_vec_f32(c, rq, dir_op, 2);
                let ff = self.s.ray_query_state_i1(c, rq, ff_op);

                let xx = self.s.m.bin(c, Bin::Mul, dx, dx);
                let yy = self.s.m.bin(c, Bin::Mul, dy, dy);
                let zz = self.s.m.bin(c, Bin::Mul, dz, dz);
                let xy = self.s.m.bin(c, Bin::Add, xx, yy);
                let len_sq = self.s.m.bin(c, Bin::Add, xy, zz);
                let eps = self.s.m.f32(1e-12f32.to_bits());
                let k_one = self.s.m.f32(1.0f32.to_bits());
                let k_neg1 = self.s.m.f32((-1.0f32).to_bits());
                let k_zero = self.s.m.f32(0.0f32.to_bits());
                let ok_len = self.s.m.cmp(c, pred::OGE, len_sq, eps);
                let safe_len_sq = self.s.m.select(c, ok_len, len_sq, k_one);
                let inv_len = self.unary(25, safe_len_sq);
                let flip = self.s.m.select(c, ff, k_neg1, k_one);
                let scale = self.s.m.bin(c, Bin::Mul, inv_len, flip);
                let nx = self.s.m.bin(c, Bin::Mul, dx, scale);
                let ny = self.s.m.bin(c, Bin::Mul, dy, scale);
                let nz = self.s.m.bin(c, Bin::Mul, dz, scale);

                let nz_ge0 = self.s.m.cmp(c, pred::OGE, nz, k_zero);
                let s = self.s.m.select(c, nz_ge0, k_one, k_neg1);
                let s_plus_nz = self.s.m.bin(c, Bin::Add, s, nz);
                let a = self.s.m.bin(c, Bin::SDiv, k_neg1, s_plus_nz);
                let nxy = self.s.m.bin(c, Bin::Mul, nx, ny);
                let b = self.s.m.bin(c, Bin::Mul, nxy, a);

                let (vx, vy, vz) = if idx == 1 {
                    let nx2 = self.s.m.bin(c, Bin::Mul, nx, nx);
                    let snx2 = self.s.m.bin(c, Bin::Mul, s, nx2);
                    let snx2a = self.s.m.bin(c, Bin::Mul, snx2, a);
                    let x = self.s.m.bin(c, Bin::Add, k_one, snx2a);
                    let y = self.s.m.bin(c, Bin::Mul, s, b);
                    let snx = self.s.m.bin(c, Bin::Mul, s, nx);
                    let z = self.s.m.bin(c, Bin::Sub, k_zero, snx);
                    (x, y, z)
                } else {
                    let ny2 = self.s.m.bin(c, Bin::Mul, ny, ny);
                    let ny2a = self.s.m.bin(c, Bin::Mul, ny2, a);
                    let y = self.s.m.bin(c, Bin::Add, s, ny2a);
                    let z = self.s.m.bin(c, Bin::Sub, k_zero, ny);
                    (b, y, z)
                };
                vec![self.as_int(vx), self.as_int(vy), self.as_int(vz)]
            }
        }
    }

    pub(super) fn emit_rq_attr_load(&mut self, b: usize, i: usize) -> Result<(), Why> {
        let al = self.rq.attr_loads[&(b, i)];
        let inst = &self.x.p.blocks[b].insts[i];
        let Fields::Flat { dst: Some(Operand::Vector { reg, .. }), .. } = inst.fields else {
            return Err("attr load without vector dst");
        };
        let guard = self.guard(b, i)?;

        match al.kind {
            AttrKind::ConstU32(k) => {
                let v = self.s.m.i32(k);
                self.write(inst, Reg::V(reg), v, guard);
                return Ok(());
            }
            AttrKind::SynthTriVertex(0) => {
                let z = self.s.m.i32(0);
                for comp in 0..3u8 {
                    self.write(inst, Reg::V(reg + u16::from(comp)), z, guard);
                }
                return Ok(());
            }
            _ => {}
        }

        match al.source {
            AttrSource::Single(qidx) => {
                let rq = *self
                    .rq_handles
                    .get(&qidx)
                    .ok_or("RayQuery handle not yet allocated for attribute load")?;
                let words = self.emit_rq_attr_words(rq, al.candidate, al.kind);
                for (comp, w) in words.into_iter().enumerate() {
                    self.write(inst, Reg::V(reg + comp as u16), w, guard);
                }
            }
            AttrSource::Merged(midx) => {
                let sel_phi = *self
                    .rq_merge_phis
                    .get(&midx)
                    .ok_or("RayQuery merge selector PHI not yet created")?;
                let queries = self.rq.merged_queries[midx].queries.clone();
                let has_none = self.rq.merged_queries[midx]
                    .pred_query
                    .iter()
                    .any(|x| x.is_none());
                let word_count = match al.kind {
                    AttrKind::ObjToWorldRow(_) => 4,
                    AttrKind::SynthTriVertex(_) => 3,
                    _ => 1,
                };
                let zero = self.s.m.i32(0);
                let join_blk = self.s.m.new_block();
                let mut incoming: Vec<Vec<(V, usize)>> = vec![Vec::new(); word_count];

                if let Some(g) = guard {
                    let pre_blk = self.cur;
                    let dispatch_blk = self.s.m.new_block();
                    self.s
                        .m
                        .terminate(pre_blk, Term::CondBr(g, dispatch_blk, join_blk));
                    for inc in &mut incoming {
                        inc.push((zero, pre_blk));
                    }
                    self.cur = dispatch_blk;
                }

                for (pos, &qidx) in queries.iter().enumerate() {
                    let rq = *self
                        .rq_handles
                        .get(&qidx)
                        .ok_or("RayQuery handle not yet allocated for merged attribute load")?;
                    let is_last = pos + 1 == queries.len() && !has_none;
                    if is_last {
                        let words = self.emit_rq_attr_words(rq, false, al.kind);
                        let end_blk = self.cur;
                        self.s.m.terminate(end_blk, Term::Br(join_blk));
                        for (c, w) in words.into_iter().enumerate() {
                            incoming[c].push((w, end_blk));
                        }
                    } else {
                        let cur_blk = self.cur;
                        let hit_blk = self.s.m.new_block();
                        let next_blk = self.s.m.new_block();
                        let tag = self.s.m.i32(qidx as u32);
                        let eq = self.s.m.cmp(cur_blk, pred::EQ, sel_phi, tag);
                        self.s
                            .m
                            .terminate(cur_blk, Term::CondBr(eq, hit_blk, next_blk));
                        self.cur = hit_blk;
                        let words = self.emit_rq_attr_words(rq, false, al.kind);
                        let end_blk = self.cur;
                        self.s.m.terminate(end_blk, Term::Br(join_blk));
                        for (c, w) in words.into_iter().enumerate() {
                            incoming[c].push((w, end_blk));
                        }
                        self.cur = next_blk;
                    }
                }
                if has_none {
                    let end_blk = self.cur;
                    self.s.m.terminate(end_blk, Term::Br(join_blk));
                    for inc in &mut incoming {
                        inc.push((zero, end_blk));
                    }
                }

                self.cur = join_blk;
                let mut phis = Vec::with_capacity(word_count);
                for inc in incoming {
                    let phi = self.s.m.phi(join_blk, self.s.t.i32);
                    self.s.m.set_phi(phi, inc);
                    phis.push(phi);
                }
                for (comp, phi) in phis.into_iter().enumerate() {
                    self.write(inst, Reg::V(reg + comp as u16), phi, guard);
                }
            }
        }
        Ok(())
    }
}

fn min_t_clamp() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_HWRT_MIN_T").is_ok_and(|v| v.trim() == "1"))
}
