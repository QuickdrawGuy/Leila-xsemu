use std::collections::HashSet;

use crate::gfx10::{Fields, Operand};
use crate::ir::{EXEC, Inst, Program, Reg, Value};
use crate::native::{HwStage, NativeProgram};
use crate::resource::Source;
use crate::structure::{Atom, LaneExit, Structured};

const PROGRAMS: [u64; 1] = [
    0xd4f7_cbbb_f181_e452,
];

const PURE: [&str; 17] = [
    "s_mov_b", "s_movk_i", "s_add_", "s_addc_", "s_sub_", "s_subb_", "s_mul_", "s_lshl_b", "s_lshr_b", "s_ashr_i",
    "s_and_b", "s_or_b", "s_xor_b", "s_not_b", "s_bfe_", "s_cmp_", "s_cselect_b",
];

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LEILA_UNIFORM_JOINS").is_ok_and(|v| v.trim() == "1"))
}

pub(super) fn keyed(digest: [u8; 32], hash: u64) -> [u8; 32] {
    if PROGRAMS.contains(&hash) && on() { moved(digest) } else { digest }
}

fn moved(digest: [u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(&digest);
    crate::identity::UNIFORM_JOINS.feed(&mut h);
    *h.finalize().as_bytes()
}

pub(super) fn proven(native: &NativeProgram, p: &Program, st: &Structured, src: &Source) -> bool {
    if !matches!(src, Source::Phi { .. })
        || native.stage != HwStage::Ps
        || !PROGRAMS.contains(&super::by_hash::current_hash())
        || !on()
    {
        return false;
    }
    let user: Vec<(u32, u32)> = native
        .layout
        .iter()
        .map(|r| (u32::from(native.stage.user_sgpr(r.user_data)), r.sgprs))
        .collect();
    Proof::new(p, st, &user).holds(src)
}

struct Proof<'a> {
    p: &'a Program,
    st: &'a Structured,
    idom: Vec<usize>,
    looped: Vec<bool>,
    draws: HashSet<Value>,
    bits: HashSet<Value>,
}

impl<'a> Proof<'a> {
    fn new(p: &'a Program, st: &'a Structured, user: &[(u32, u32)]) -> Self {
        let n = p.blocks.len();
        let order = crate::ir::reverse_postorder(&p.blocks);
        let mut index = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            index[b] = k;
        }
        let idom = crate::ir::idoms(&p.blocks, &order, &index);
        let looped = (0..n)
            .map(|b| {
                let mut seen = vec![false; n];
                let mut work = p.blocks[b].exit.successors().to_vec();
                while let Some(x) = work.pop() {
                    if !std::mem::replace(&mut seen[x], true) {
                        work.extend(p.blocks[x].exit.successors());
                    }
                }
                seen[b]
            })
            .collect();
        let draws = p
            .inputs
            .iter()
            .filter(|(reg, _)| {
                matches!(*reg, Reg::S(c) if user.iter().any(|&(at, len)| {
                    u32::from(c).checked_sub(at).is_some_and(|k| k < len)
                }))
            })
            .map(|i| i.1)
            .collect();
        let mut proof = Self { p, st, idom, looped, draws, bits: HashSet::new() };
        for b in order {
            if proof.looped[b] {
                continue;
            }
            if !p.blocks[b].phis.is_empty() && proof.one_way_to(b) {
                for phi in &p.blocks[b].phis {
                    if matches!(phi.reg, Reg::S(_) | Reg::Scc)
                        && !proof.is_mask(phi.value)
                        && p.blocks[b].preds.iter().zip(&phi.args).all(|(&q, a)| !proof.reached(q) || proof.draws.contains(a))
                    {
                        proof.draws.insert(phi.value);
                    }
                }
            }
            for inst in &p.blocks[b].insts {
                proof.take(inst);
            }
        }
        proof
    }

    fn reached(&self, b: usize) -> bool {
        self.idom[b] != usize::MAX
    }

    fn is_mask(&self, v: Value) -> bool {
        self.st.masks.contains_key(&v) || self.st.highs.contains_key(&v)
    }

    fn take(&mut self, inst: &Inst) {
        let exec = |r: Reg| matches!(r, Reg::S(c) if c == EXEC || c == EXEC + 1);
        let name = inst.name();
        let plain = |ops: &[Operand]| {
            ops.iter().all(|o| matches!(*o, Operand::Scalar { .. } | Operand::Literal(_) | Operand::Const(128..=208 | 240..=248)))
        };
        let known = |masked: bool| {
            inst.reads.iter().all(|&(r, v)| masked && exec(r) || !exec(r) && self.draws.contains(&v))
        };
        match &inst.fields {
            Fields::Sop { src, .. } if PURE.iter().any(|k| name.starts_with(k)) && plain(src) && known(false) => {}
            Fields::Smem { .. }
                if (name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword"))
                    && !inst.reads.is_empty()
                    && known(false) => {}
            Fields::Valu(v)
                if name.starts_with("v_cmp_") && v.dpp.is_none() && v.sdwa.is_none() && plain(&v.src) && known(true) =>
            {
                self.bits.extend(inst.writes.iter().filter(|w| matches!(w.0, Reg::S(_))).map(|w| w.1));
                return;
            }
            _ => return,
        }
        for &(reg, w) in &inst.writes {
            if matches!(reg, Reg::S(_) | Reg::Scc) && !exec(reg) && !self.is_mask(w) {
                self.draws.insert(w);
            }
        }
    }

    fn goes_one_way(&self, b: usize) -> bool {
        let next = self.p.blocks[b].exit.successors();
        match self.st.exits[b] {
            LaneExit::Jump(t) => next.contains(&t),
            LaneExit::Branch { when, taken, not_taken } => {
                !self.st.wide.contains(&b)
                    && next.contains(&taken)
                    && next.contains(&not_taken)
                    && self.st.bools.support(when).iter().all(|a| match a {
                        Atom::Uniform(v) => self.draws.contains(v),
                        Atom::Lane(v) => self.bits.contains(v),
                        _ => false,
                    })
            }
            LaneExit::End | LaneExit::Indirect => false,
        }
    }

    fn one_way_to(&self, join: usize) -> bool {
        let from = self.idom[join];
        if from == usize::MAX || from == join || self.looped[join] {
            return false;
        }
        let mut seen = vec![false; self.p.blocks.len()];
        let mut work = self.p.blocks[join].preds.clone();
        while let Some(b) = work.pop() {
            if !self.reached(b) || std::mem::replace(&mut seen[b], true) {
                continue;
            }
            if self.looped[b] || !self.goes_one_way(b) {
                return false;
            }
            if b != from {
                work.extend(self.p.blocks[b].preds.iter().copied());
            }
        }
        true
    }

    fn holds(&self, src: &Source) -> bool {
        match src {
            Source::Phi { block, args } => {
                let preds = &self.p.blocks[*block].preds;
                preds.len() == args.len()
                    && self.one_way_to(*block)
                    && preds.iter().zip(args).all(|(&q, a)| !self.reached(q) || self.holds(a))
            }
            Source::Select { scc, args } => self.draws.contains(scc) && args.iter().all(|a| self.holds(a)),
            Source::Loaded { load: (b, i), .. } => {
                let inst = self.p.blocks.get(*b).and_then(|b| b.insts.get(*i));
                inst.is_some_and(|inst| {
                    matches!(inst.fields, Fields::Smem { .. })
                        && !inst.writes.is_empty()
                        && inst.writes.iter().all(|w| self.draws.contains(&w.1))
                })
            }
            Source::Constant(_) => true,
            Source::Built { .. } | Source::Fetched { .. } | Source::Lanes { .. } | Source::LanePhi { .. } => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn smem(op: u32, data: u32, base: u32, offset: u32) -> [u32; 2] {
        [0xF400_0000 | op << 18 | data << 6 | base / 2, 125 << 25 | offset]
    }
    const fn cmp_le_0(dst: u32, src: u32) -> [u32; 2] {
        [0xD400_0000 | 0x03 << 16 | dst, 128 << 9 | src]
    }
    const LOAD_X4: u32 = 0x02;
    const BUFFER_LOAD: u32 = 0x08;
    const V0: u32 = 256;
    const S_ENDPGM: u32 = 0xBF81_0000;
    const AND_VCC: u32 = 0x8000_0000 | 0x0e << 23 | 106 << 16 | 9 << 8 | 126;
    const VCCNZ: u32 = 0xBF87_0000;
    const SCC1: u32 = 0xBF85_0000;
    const BRANCH: u32 = 0xBF82_0000;
    const fn mov_s8(src: u32) -> u32 {
        0xBE80_0000 | 8 << 16 | 0x03 << 8 | src
    }

    fn joined(head: &[u32], src: u32, end: &[u32], user: u32) -> bool {
        let tail = [
            &cmp_le_0(9, src)[..],
            &[AND_VCC, VCCNZ | 3],
            &smem(LOAD_X4, 12, 0, 0x10),
            &[BRANCH | 2],
            &smem(LOAD_X4, 12, 0, 0x20),
            &smem(BUFFER_LOAD, 16, 12, 0),
        ]
        .concat();
        let code: Vec<u8> = [head, &tail, end].concat().iter().flat_map(|w| w.to_le_bytes()).collect();
        let p = crate::ir::build(&code, false, 8).unwrap();
        let st = crate::structure::structure(&p).unwrap();
        let join = p.blocks.iter().position(|b| b.offset == 4 * (head.len() + 9)).unwrap();
        let load = |&q: &usize| {
            let i = p.blocks[q].insts.iter().position(|i| i.name() == "s_load_dwordx4").unwrap();
            Source::Loaded { load: (q, i), first: 0 }
        };
        let args: Vec<Source> = p.blocks[join].preds.iter().map(load).collect();
        assert_eq!(args.len(), 2);
        Proof::new(&p, &st, &[(0, user)]).holds(&Source::Phi { block: join, args })
    }

    fn constant() -> Vec<u32> {
        [smem(LOAD_X4, 4, 0, 0), smem(BUFFER_LOAD, 8, 4, 0)].concat()
    }

    #[test]
    fn a_join_behind_a_compare_of_a_constant_is_the_draws() {
        assert!(joined(&constant(), 8, &[S_ENDPGM], 2));
        assert!(joined(&[mov_s8(242)], 8, &[S_ENDPGM], 2));
    }

    #[test]
    fn what_may_differ_between_lanes_is_not() {
        assert!(!joined(&constant(), V0, &[S_ENDPGM], 2));
        assert!(!joined(&[0x7E00_0000 | 8 << 17 | 0x02 << 9 | V0], 8, &[S_ENDPGM], 2));
        assert!(!joined(&[], 8, &[S_ENDPGM], 2));
        assert!(!joined(&constant(), 8, &[S_ENDPGM], 1));
    }

    #[test]
    fn a_scalar_joined_behind_a_lanes_branch_is_not() {
        let cmp = cmp_le_0(9, V0);
        let head = [mov_s8(128), cmp[0], cmp[1], AND_VCC, VCCNZ | 1, mov_s8(242)];
        assert!(!joined(&head, 8, &[S_ENDPGM], 2));
        let cmp = cmp_le_0(9, 0);
        let head = [mov_s8(128), cmp[0], cmp[1], AND_VCC, VCCNZ | 1, mov_s8(242)];
        assert!(joined(&head, 8, &[S_ENDPGM], 2));
    }

    #[test]
    fn a_join_in_a_loop_is_not() {
        let end = [0xBF00_0000 | 0x06 << 16 | 128 << 8 | 8, SCC1 | 0xFFF3, S_ENDPGM];
        assert!(!joined(&constant(), 8, &end, 2));
    }

    #[test]
    fn only_the_listed_programs_change() {
        assert_eq!(keyed([7; 32], PROGRAMS[0] ^ 1), [7; 32]);
        if !on() {
            assert_eq!(keyed([7; 32], PROGRAMS[0]), [7; 32]);
        }
        assert_ne!(moved([7; 32]), [7; 32]);
    }
}
