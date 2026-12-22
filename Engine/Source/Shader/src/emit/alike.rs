use std::collections::{HashMap, HashSet};

use super::wave::{self, Shape};
use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::structure::{Atom, Bool, LaneExit, Structured};

struct Loop {
    header: usize,
    blocks: Vec<bool>,
    exits: Vec<usize>,
}

pub(super) struct Alike {
    same: HashSet<Value>,
    def: HashMap<Value, usize>,
    loops: Vec<Loop>,
    inside: Vec<Vec<usize>>,
    left_together: Vec<bool>,
    pub together: Vec<bool>,
    regions: Vec<(usize, Vec<bool>)>,
    pub all: Vec<bool>,
    own: Vec<Value>,
}

impl Alike {
    pub(super) fn holds(&self, v: Value, at: usize) -> bool {
        self.same.contains(&v) && self.one_round(v, at)
    }

    fn one_round(&self, v: Value, at: usize) -> bool {
        match self.def.get(&v) {
            None => true,
            Some(&d) => self.inside[d].iter().all(|&l| self.loops[l].blocks[at] || self.left_together[l]),
        }
    }

    pub(super) fn branches_around(
        &self,
        p: &Program,
        st: &Structured,
        needs: &[usize],
    ) -> Option<Vec<usize>> {
        let wave_any = |d: usize| st.wave_any.get(d).copied().flatten().is_some();
        let mut out = Vec::new();
        let mut made = vec![false; p.blocks.len()];
        let mut seen = HashSet::new();
        for (d, region) in &self.regions {
            if self.together[*d]
                || !needs
                    .iter()
                    .any(|&b| region.get(b).copied().unwrap_or(false))
            {
                continue;
            }
            if wave_any(*d) {
                out.push(*d);
            } else if let LaneExit::Branch { when, .. } = st.exits[*d] {
                for atom in st.bools.support(when) {
                    if let Atom::Uniform(v) | Atom::Lane(v) = atom
                        && !self.holds(v, *d)
                    {
                        self.makers(p, st, v, &mut made, &mut seen);
                    }
                }
            }
        }
        for (d, region) in &self.regions {
            if !self.together[*d]
                && wave_any(*d)
                && !out.contains(d)
                && region.iter().zip(&made).any(|(&inside, &m)| inside && m)
            {
                out.push(*d);
            }
        }
        Some(out)
    }

    fn makers(
        &self,
        p: &Program,
        st: &Structured,
        v: Value,
        made: &mut [bool],
        seen: &mut HashSet<Value>,
    ) {
        let is_mask = |x: Value| st.masks.contains_key(&x) || st.highs.contains_key(&x);
        let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
        let mut mark = |b: usize| {
            if !self.all[b] {
                made[b] = true;
            }
        };
        let mut sections: HashMap<usize, HashMap<usize, wave::Section>> = HashMap::new();
        let mut work = vec![v];
        while let Some(v) = work.pop() {
            if !seen.insert(v) {
                continue;
            }
            let Some(&d) = self.def.get(&v) else { continue };
            let block = &p.blocks[d];
            if let Some(phi) = block.phis.iter().find(|ph| ph.value == v) {
                for (&q, &arg) in block.preds.iter().zip(&phi.args) {
                    mark(q);
                    if !self.holds(arg, q) {
                        work.push(arg);
                    }
                }
                continue;
            }
            let Some(i) = block
                .insts
                .iter()
                .position(|i| i.writes.iter().any(|w| w.1 == v))
            else {
                continue;
            };
            let inst = &block.insts[i];
            let mut from = Vec::new();
            let in_block = sections.entry(d).or_insert_with(|| wave::sections(p, d));
            if let Some((_, sec)) = in_block.iter().find(|(s, sec)| i > **s && i < sec.end) {
                match sec.shapes.get(&v) {
                    Some(&Shape::Value(x)) => from.push(x),
                    Some(Shape::Active(..) | Shape::ActiveF64(..)) => mark(d),
                    _ => {}
                }
                work.extend(from.into_iter().filter(|&x| !self.holds(x, d)));
                continue;
            }
            if alike_nowhere(inst) {
                continue;
            }
            match (&inst.fields, inst.name()) {
                (Fields::Valu(_), "v_readfirstlane_b32") => {
                    if !self.own.contains(&v) {
                        mark(d);
                    }
                    continue;
                }
                (Fields::Valu(_), "v_readlane_b32") => {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _)
                    if inst
                        .writes
                        .iter()
                        .any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r))) =>
                {
                    mark(d);
                    continue;
                }
                (Fields::Sop { .. }, _) if super::lower::reads_mask_as_data(st, inst) => {
                    for &(r, x) in &inst.reads {
                        if exec(r) || is_mask(x) {
                            let lo = st.highs.get(&x).copied().unwrap_or(x);
                            if let Some(&w) = self.def.get(&lo) {
                                mark(w);
                            }
                        } else {
                            from.push(x);
                        }
                    }
                }
                _ => {
                    for &(r, x) in inst.reads.iter().filter(|r| !exec(r.0)) {
                        let lo = st.highs.get(&x).copied().unwrap_or(x);
                        match st.masks.get(&lo) {
                            Some(&m) if matches!(r, Reg::S(_)) && is_mask(x) => {
                                from.extend(st.bools.support(m).into_iter().filter_map(
                                    |a| match a {
                                        Atom::Uniform(u) | Atom::Lane(u) => Some(u),
                                        _ => None,
                                    },
                                ));
                            }
                            _ => from.push(x),
                        }
                    }
                }
            }
            work.extend(from.into_iter().filter(|&x| !self.holds(x, d)));
        }
    }
}

thread_local! {
    #[cfg(test)]
    pub(super) static FIND_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn find(p: &Program, st: &Structured, own_reads: &[Value]) -> Option<Alike> {
    #[cfg(test)]
    FIND_HITS.set(FIND_HITS.get() + 1);
    let n = p.blocks.len();
    let regions = super::lower::branch_regions(st, true)?;
    let order = crate::ir::reverse_postorder(&p.blocks);
    let mut index = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        index[b] = k;
    }
    let idom = crate::ir::idoms(&p.blocks, &order, &index);
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            break true;
        }
        let d = idom.get(b).copied().unwrap_or(usize::MAX);
        if d == b || d == usize::MAX {
            break false;
        }
        b = d;
    };
    let succ = |b: usize| -> Vec<usize> {
        match st.exits[b] {
            LaneExit::Jump(t) => vec![t],
            LaneExit::Branch { taken, not_taken, .. } => vec![taken, not_taken],
            LaneExit::End | LaneExit::Indirect => Vec::new(),
        }
    };
    let reached = |b: usize| index[b] != usize::MAX;
    let mut loops: Vec<Loop> = Vec::new();
    for &h in &order {
        let mut work: Vec<usize> = p.blocks[h].preds.iter().copied().filter(|&q| reached(q) && dominates(h, q)).collect();
        if work.is_empty() {
            continue;
        }
        let mut blocks = vec![false; n];
        blocks[h] = true;
        while let Some(b) = work.pop() {
            if !blocks[b] {
                blocks[b] = true;
                work.extend(p.blocks[b].preds.iter().copied().filter(|&q| reached(q)));
            }
        }
        let exits = (0..n)
            .filter(|&b| blocks[b] && matches!(st.exits[b], LaneExit::Branch { .. }) && succ(b).iter().any(|&t| !blocks[t]))
            .collect();
        loops.push(Loop { header: h, blocks, exits });
    }
    let inside: Vec<Vec<usize>> = (0..n).map(|b| (0..loops.len()).filter(|&l| loops[l].blocks[b]).collect()).collect();
    let between = |b: usize| -> Vec<usize> {
        let d = idom[b];
        if d == usize::MAX || d == b {
            return Vec::new();
        }
        let mut fwd = vec![false; n];
        let mut work = vec![d];
        while let Some(x) = work.pop() {
            if fwd[x] || x == b {
                continue;
            }
            fwd[x] = true;
            work.extend(succ(x));
        }
        let mut back = vec![false; n];
        let mut work: Vec<usize> = p.blocks[b].preds.clone();
        while let Some(x) = work.pop() {
            if back[x] || !reached(x) {
                continue;
            }
            back[x] = true;
            if x != d {
                work.extend(p.blocks[x].preds.iter().copied());
            }
        }
        (0..n).filter(|&x| fwd[x] && back[x]).collect()
    };
    let joins: HashMap<usize, Vec<usize>> =
        (0..n).filter(|&b| reached(b) && !p.blocks[b].phis.is_empty()).map(|b| (b, between(b))).collect();
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let mut def: HashMap<Value, usize> = HashMap::new();
    let mut same: HashSet<Value> = HashSet::new();
    for &(reg, v) in &p.inputs {
        if matches!(reg, Reg::S(c) if c != EXEC && c != EXEC + 1) {
            same.insert(v);
        }
    }
    let operand_regs: Vec<Vec<Vec<Reg>>> = p
        .blocks
        .iter()
        .map(|block| block.insts.iter().map(|inst| crate::ir::operand_reads(p, inst)).collect())
        .collect();
    let mut sections: Vec<Option<HashMap<usize, wave::Section>>> = (0..n).map(|_| None).collect();
    for (b, block) in p.blocks.iter().enumerate() {
        for phi in &block.phis {
            def.insert(phi.value, b);
            if reached(b) && !matches!(phi.reg, Reg::S(c) if c == EXEC || c == EXEC + 1) && !is_mask(phi.value) {
                same.insert(phi.value);
            }
        }
        for inst in &block.insts {
            for &(reg, w) in &inst.writes {
                def.insert(w, b);
                let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                if reached(b) && (compare || !is_mask(w)) && !matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1) {
                    same.insert(w);
                }
            }
        }
    }
    let mut a = Alike {
        same,
        def,
        left_together: vec![true; loops.len()],
        loops,
        inside,
        together: vec![true; n],
        regions,
        all: vec![true; n],
        own: own_reads.to_vec(),
    };
    let bool_support: std::cell::RefCell<HashMap<Bool, Vec<Atom>>> = std::cell::RefCell::new(HashMap::new());
    loop {
        let bool_alike = |a: &Alike, b: Bool, at: usize| {
            let check = |atoms: &[Atom]| {
                atoms.iter().all(|atom| match *atom {
                    Atom::Uniform(v) | Atom::Lane(v) => a.holds(v, at),
                    _ => false,
                })
            };
            if let Some(atoms) = bool_support.borrow().get(&b) {
                return check(atoms);
            }
            let atoms = st.bools.support(b);
            let result = check(&atoms);
            bool_support.borrow_mut().insert(b, atoms);
            result
        };
        let together: Vec<bool> = (0..n)
            .map(|b| match st.exits[b] {
                LaneExit::Branch { when, .. } => st.wide.contains(&b) || bool_alike(&a, when, b),
                _ => true,
            })
            .collect();
        a.together = together;
        a.left_together = a.loops.iter().map(|l| l.exits.iter().all(|&e| a.together[e])).collect();
        let mut all = vec![true; n];
        for (d, region) in &a.regions {
            if !a.together[*d] {
                for b in (0..n).filter(|&b| region[b]) {
                    all[b] = false;
                }
            }
        }
        a.all = all;
        let mut struck: Vec<Value> = Vec::new();
        for &b in &order {
            let block = &p.blocks[b];
            if !block.phis.is_empty() {
                let lp = a.loops.iter().position(|l| l.header == b);
                let latches = block.preds.iter().filter(|&&q| reached(q) && dominates(b, q)).count();
                let arrive = match lp {
                    Some(l) => {
                        let lo = &a.loops[l];
                        let entries = block.preds.iter().filter(|&&q| reached(q)).count() - latches;
                        let inner = latches <= 1
                            || (0..n).all(|x| !lo.blocks[x] || a.together[x]);
                        let outer = entries <= 1 || joins[&b].iter().all(|&x| lo.blocks[x] || a.together[x]);
                        inner && outer
                    }
                    None => joins[&b].iter().all(|&x| a.together[x]),
                };
                for phi in &block.phis {
                    if !a.same.contains(&phi.value) {
                        continue;
                    }
                    let ok = arrive
                        && block.preds.iter().zip(&phi.args).all(|(&q, &arg)| !reached(q) || a.holds(arg, q));
                    if !ok {
                        struck.push(phi.value);
                    }
                }
            }
            for (i, inst) in block.insts.iter().enumerate() {
                if !inst.writes.iter().any(|w| a.same.contains(&w.1)) {
                    continue;
                }
                let secs = sections[b].get_or_insert_with(|| wave::sections(p, b));
                if let Some((_, sec)) = secs.iter().find(|(s, sec)| i > **s && i < sec.end) {
                    for &(_, w) in &inst.writes {
                        let ok = match sec.shapes.get(&w) {
                            Some(&Shape::K(_)) => true,
                            Some(&Shape::Value(v)) => a.holds(v, b),
                            Some(&Shape::Active(..) | &Shape::ActiveF64(..)) => a.all[b],
                            _ => false,
                        };
                        if !ok && a.same.contains(&w) {
                            struck.push(w);
                        }
                    }
                    continue;
                }
                let (numbers, bits) = rule(st, &a, b, i, inst, &operand_regs[b][i], own_reads, &bool_alike);
                for &(reg, w) in &inst.writes {
                    let compare = matches!(inst.fields, Fields::Valu(_)) && matches!(reg, Reg::S(_)) && is_mask(w);
                    let ok = if compare { bits } else { numbers };
                    if !ok && a.same.contains(&w) {
                        struck.push(w);
                    }
                }
            }
        }
        if struck.is_empty() {
            return Some(a);
        }
        for v in struck {
            a.same.remove(&v);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rule(
    st: &Structured,
    a: &Alike,
    b: usize,
    i: usize,
    inst: &Inst,
    regs: &[Reg],
    own_reads: &[Value],
    bool_alike: &dyn Fn(&Alike, Bool, usize) -> bool,
) -> (bool, bool) {
    let name = inst.name();
    let is_mask = |v: Value| st.masks.contains_key(&v) || st.highs.contains_key(&v);
    let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
    let mask_alike = |v: Value| {
        let lo = st.highs.get(&v).copied().unwrap_or(v);
        st.masks.get(&lo).is_some_and(|&m| bool_alike(a, m, b))
    };
    let operands = || {
        inst.reads.iter().filter(|r| regs.contains(&r.0) && !exec(r.0)).all(|&(reg, x)| match reg {
            Reg::S(_) if is_mask(x) => mask_alike(x),
            _ => a.holds(x, b),
        })
    };
    let guard = || match st.guards[b][i] {
        None => true,
        Some(g) => {
            bool_alike(a, g, b)
                && inst.writes.iter().filter(|w| matches!(w.0, Reg::V(_))).all(|w| inst.read(w.0).is_none_or(|old| a.holds(old, b)))
        }
    };
    match &inst.fields {
        Fields::Sop { .. } => {
            let masky = inst.writes.iter().any(|&(r, w)| matches!(r, Reg::S(_)) && (is_mask(w) || exec(r)));
            if masky {
                (a.all[b], false)
            } else if super::lower::reads_mask_as_data(st, inst) {
                let ok = inst.reads.iter().all(|&(reg, x)| {
                    if exec(reg) || is_mask(x) {
                        let lo = st.highs.get(&x).copied().unwrap_or(x);
                        a.def.get(&lo).is_none_or(|&d| a.all[d])
                    } else {
                        a.holds(x, b)
                    }
                });
                (ok, false)
            } else {
                (inst.reads.iter().all(|&(_, x)| a.holds(x, b)), false)
            }
        }
        Fields::Smem { .. } => (inst.reads.iter().all(|&(_, x)| a.holds(x, b)), false),
        Fields::Valu(v) => {
            match name {
                "v_readfirstlane_b32" => {
                    if inst.writes.iter().any(|w| own_reads.contains(&w.1)) {
                        return (false, false);
                    }
                    let src = match v.src.first() {
                        Some(&Operand::Vector { reg, .. }) => inst.read(Reg::V(reg)),
                        _ => None,
                    };
                    return (src.is_some_and(|x| a.holds(x, b)) || a.all[b], false);
                }
                "v_readlane_b32" => return (a.all[b], false),
                _ => {}
            }
            if alike_nowhere(inst) {
                return (false, false);
            }
            let ops = operands();
            (ops && guard(), ops)
        }
        Fields::Buffer { .. } | Fields::Image { .. } if !alike_nowhere(inst) => {
            (operands() && guard(), false)
        }
        _ => (false, false),
    }
}

fn alike_nowhere(inst: &Inst) -> bool {
    let name = inst.name();
    match &inst.fields {
        Fields::Sop { .. } | Fields::Smem { .. } => false,
        Fields::Valu(v) => {
            let reads_exec = v.src.iter().any(
                |o| matches!(*o, Operand::Scalar { code, .. } if code == EXEC || code == EXEC + 1),
            );
            !matches!(name, "v_readfirstlane_b32" | "v_readlane_b32")
                && (v.dpp.is_some()
                    || v.sdwa.is_some()
                    || name.starts_with("v_mbcnt")
                    || name.starts_with("v_cmpx")
                    || name.contains("lane")
                    || reads_exec)
        }
        Fields::Buffer { .. } => !name.starts_with("buffer_load_"),
        Fields::Image { .. } => !["image_load", "image_sample", "image_gather"]
            .iter()
            .any(|k| name.starts_with(k)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure;

    const fn sop1(op: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | op << 8 | ssrc0
    }
    const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | op << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopc(op: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0xBF00_0000 | op << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopp_branch(op: u32, at: u32, to: u32) -> u32 {
        0xBF80_0000 | op << 16 | ((to - at - 4) / 4)
    }
    const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | op << 9 | src0
    }
    const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
    }
    const VCC: u32 = 106;
    const EXEC_LO: u32 = 126;
    const DPP: u32 = 0xFA;
    const fn int(n: u32) -> u32 {
        128 + n
    }
    const fn v(n: u32) -> u32 {
        256 + n
    }
    const S_MOV_B32: u32 = 0x03;
    const S_BCNT1_I32_B64: u32 = 0x10;
    const S_AND_SAVEEXEC_B64: u32 = 0x24;
    const S_AND_B64: u32 = 0x0f;
    const S_OR_B64: u32 = 0x11;
    const S_CMP_EQ_U32: u32 = 0x06;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_CBRANCH_SCC1: u32 = 0x05;
    const S_CBRANCH_EXECZ: u32 = 0x08;
    const V_MOV_B32: u32 = 0x01;
    const V_READFIRSTLANE_B32: u32 = 0x02;
    const V_CMP_EQ_U32: u32 = 0xc2;
    const V_CMP_GT_U32: u32 = 0xc4;

    fn analysed(
        words: &[u32],
        listing: &[&str],
        own: impl Fn(&Program) -> Vec<Value>,
    ) -> (Program, Structured, Alike) {
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let text: Vec<String> = crate::gfx10::decode(&code)
            .unwrap()
            .iter()
            .map(|i| i.text(true))
            .collect();
        assert_eq!(text, listing);
        let p = crate::ir::build(&code, true, 8).unwrap();
        let st = structure::structure(&p).unwrap();
        let a = find(&p, &st, &own(&p)).unwrap();
        (p, st, a)
    }

    fn block_at(p: &Program, offset: usize) -> usize {
        p.blocks.iter().position(|b| b.offset == offset).unwrap()
    }

    fn written(p: &Program, offset: usize, reg: Reg) -> Value {
        p.blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find(|i| i.machine.offset == offset)
            .and_then(|i| i.write(reg))
            .unwrap()
    }

    #[test]
    fn branches_around_widen_the_lane_branch_around_a_scalar_branch_maker() {
        let behind = [
            sop1(S_MOV_B32, 4, int(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, st, a) = analysed(
            &behind,
            &[
                "s_mov_b32 s4, 0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_readfirstlane_b32 s4, v0",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        let (lanes, read, scalar, need) = (
            block_at(&p, 0),
            block_at(&p, 0x10),
            block_at(&p, 0x14),
            block_at(&p, 0x20),
        );
        assert!(st.wave_any[lanes].is_some() && !a.together[lanes] && !a.all[read]);
        assert!(st.wave_any[scalar].is_none() && !a.together[scalar]);
        assert!(!a.holds(written(&p, 0x10, Reg::S(4)), read));
        assert_eq!(a.branches_around(&p, &st, &[need]), Some(vec![lanes]));

        let together = [
            vop1(V_READFIRSTLANE_B32, 4, v(0)),
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x0c, 0x14),
            vop1(V_MOV_B32, 2, int(1)),
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            sopc(S_CMP_EQ_U32, 4, int(0)),
            sopp_branch(S_CBRANCH_SCC1, 0x1c, 0x24),
            vop1(V_MOV_B32, 1, int(0)),
            S_ENDPGM,
        ];
        let (p, st, a) = analysed(
            &together,
            &[
                "v_readfirstlane_b32 s4, v0",
                "v_cmp_gt_u32 vcc, 4, v0",
                "s_and_saveexec_b64 s[0:1], vcc",
                "s_cbranch_execz label_0014",
                "v_mov_b32 v2, 1",
                "s_or_b64 exec, exec, s[0:1]",
                "s_cmp_eq_u32 s4, 0",
                "s_cbranch_scc1 label_0024",
                "v_mov_b32 v1, 0",
                "s_endpgm",
            ],
            |_| Vec::new(),
        );
        assert!(a.together[block_at(&p, 0x14)]);
        assert_eq!(
            a.branches_around(&p, &st, &[block_at(&p, 0x20)]),
            Some(vec![])
        );
    }

    #[test]
    fn makers_are_where_rule_needs_the_wave_together() {
        let words = [
            vopc(V_CMP_GT_U32, int(4), 0),
            sop1(S_AND_SAVEEXEC_B64, 0, VCC),
            sopp_branch(S_CBRANCH_EXECZ, 0x08, 0x28),
            vopc(V_CMP_EQ_U32, int(0), 1),
            sop1(S_BCNT1_I32_B64, 4, VCC),
            sop2(S_AND_B64, 6, VCC, EXEC_LO),
            vop1(V_READFIRSTLANE_B32, 5, v(0)),
            vop1(V_MOV_B32, 3, 5),
            vop1(V_MOV_B32, 2, DPP),
            0xFF01_1103,
            sop2(S_OR_B64, EXEC_LO, EXEC_LO, 0),
            S_ENDPGM,
        ];
        let listing = [
            "v_cmp_gt_u32 vcc, 4, v0",
            "s_and_saveexec_b64 s[0:1], vcc",
            "s_cbranch_execz label_0028",
            "v_cmp_eq_u32 vcc, 0, v1",
            "s_bcnt1_i32_b64 s4, vcc",
            "s_and_b64 s[6:7], vcc, exec",
            "v_readfirstlane_b32 s5, v0",
            "v_mov_b32 v3, s5",
            "v_mov_b32 v2, v3 row_shr:1",
            "s_or_b64 exec, exec, s[0:1]",
            "s_endpgm",
        ];
        let makers = |p: &Program, st: &Structured, a: &Alike, v: Value| -> Vec<usize> {
            let mut made = vec![false; p.blocks.len()];
            a.makers(p, st, v, &mut made, &mut HashSet::new());
            (0..made.len()).filter(|&b| made[b]).collect()
        };
        let (p, st, a) = analysed(&words, &listing, |_| Vec::new());
        let inside = block_at(&p, 0x0c);
        assert!(!a.all[inside]);
        let count = written(&p, 0x10, Reg::S(4));
        let scc = written(&p, 0x14, Reg::Scc);
        let first = written(&p, 0x18, Reg::S(5));
        let copy = written(&p, 0x1c, Reg::V(3));
        for v in [count, scc, first, copy] {
            assert!(!a.holds(v, inside));
            assert_eq!(makers(&p, &st, &a, v), vec![inside]);
        }
        let shifted = written(&p, 0x20, Reg::V(2));
        assert!(!a.holds(shifted, inside));
        assert_eq!(makers(&p, &st, &a, shifted), Vec::<usize>::new());
        let (p, st, a) = analysed(&words, &listing, |p| vec![written(p, 0x18, Reg::S(5))]);
        assert_eq!(
            makers(&p, &st, &a, written(&p, 0x18, Reg::S(5))),
            Vec::<usize>::new()
        );
    }
}
