use super::super::{Bin, Const, Inst, Module, Op, Term, V, for_each_operand};
use super::Effect;

impl Module {
    pub(super) fn simplify_select_trees(&mut self) -> bool {
        let i1 = self.int(1);
        let effects = self.effects();
        let defined = self.defined_values(&effects);
        let mut any = false;
        for _ in 0..4 {
            let reached = self.reached();
            let mut uses = vec![0u32; self.insts.len()];
            for (b, block) in self.blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &id in block.phis.iter().chain(&block.body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v {
                            uses[u as usize] += 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(u), ..)) = block.term {
                    uses[u as usize] += 1;
                }
            }
            let mut changed = false;
            for b in 0..self.blocks.len() {
                if !reached[b] || self.blocks[b].body.is_empty() {
                    continue;
                }
                let old = std::mem::take(&mut self.blocks[b].body);
                let mut body = Vec::with_capacity(old.len());
                for i in old {
                    if let Some(made) = self.select_tree_step(i, i1, &mut uses, &defined) {
                        body.push(made);
                        changed = true;
                    }
                    body.push(i);
                }
                self.blocks[b].body = body;
            }
            if !changed {
                break;
            }
            any = true;
        }
        any
    }

    fn defined_values(&self, effects: &[Effect]) -> Vec<bool> {
        let n = self.insts.len();
        let read = |i: usize| match &self.insts[i].op {
            Op::Load(_) => true,
            Op::Call(f, _) => {
                effects[*f as usize] == Effect::Reads
                    || matches!(
                        self.funcs[*f as usize].name.as_str(),
                        "dx.op.cbufferLoadLegacy.i32" | "dx.op.cbufferLoadLegacy.f32" | "dx.op.loadInput.f32"
                            | "dx.op.loadInput.i32" | "dx.op.getDimensions" | "dx.op.waveGetLaneIndex"
                            | "dx.op.waveGetLaneCount"
                    )
            }
            _ => false,
        };
        let wave = |i: usize| matches!(&self.insts[i].op, Op::Call(f, _) if matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.waveReadLaneFirst.i32" | "dx.op.waveReadLaneFirst.f32" | "dx.op.waveAnyTrue"
                | "dx.op.waveAllTrue" | "dx.op.waveActiveBallot" | "dx.op.waveActiveBit.i32"
        ));
        let mut ok: Vec<bool> = (0..n as u32).map(|i| {
            let inst = &self.insts[i as usize];
            match &inst.op {
                _ if read(i as usize) || wave(i as usize) => true,
                Op::Phi(_) => true,
                Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, k) => {
                    matches!((self.int_bits(inst.ty), self.int_k(*k)), (Some(bits), Some((_, k))) if k < u64::from(bits))
                }
                _ => super::guarded_facts::can_propagate(self, &self.funcs, effects, i),
            }
        }).collect();
        loop {
            let mut changed = false;
            for i in 0..n {
                if !ok[i] {
                    continue;
                }
                if read(i) {
                    continue;
                }
                let mut all = true;
                for_each_operand(&self.insts[i].op, |v| {
                    all &= match v {
                        V::Inst(x) => ok[x as usize],
                        V::Const(k) => !matches!(self.consts[k as usize].1, Const::Undef),
                        _ => true,
                    };
                });
                if !all {
                    ok[i] = false;
                    changed = true;
                }
            }
            if !changed {
                return ok;
            }
        }
    }

    fn join_conditions(&mut self, and: bool, c: V, x: V, open: bool) -> Op {
        match (and, open) {
            (true, true) => Op::Bin(Bin::And, c, x),
            (false, true) => Op::Bin(Bin::Or, c, x),
            (true, false) => Op::Select(c, x, self.bool(false)),
            (false, false) => Op::Select(c, self.bool(true), x),
        }
    }

    fn select_tree_step(&mut self, i: u32, i1: super::super::Ty, uses: &mut Vec<u32>, defined: &[bool]) -> Option<u32> {
        let ty = self.insts[i as usize].ty;
        let Op::Select(c, t, f) = self.insts[i as usize].op else { return None };
        let once = |uses: &[u32], v: V| matches!(v, V::Inst(x) if uses[x as usize] == 1);
        let op_of = |m: &Self, v: V| match v {
            V::Inst(x) => Some(m.insts[x as usize].op.clone()),
            _ => None,
        };
        let open = |m: &Self, v: V| match v {
            V::Inst(x) => defined.get(x as usize).copied().unwrap_or(false),
            V::Const(k) => !matches!(m.consts[k as usize].1, Const::Undef),
            _ => true,
        };
        let mut make = |m: &mut Self, ty, op, uses: &mut Vec<u32>| {
            let id = m.insts.len() as u32;
            m.insts.push(Inst { ty, op });
            uses.push(1);
            id
        };
        let unuse = |uses: &mut Vec<u32>, v: V| {
            if let V::Inst(x) = v {
                uses[x as usize] = uses[x as usize].saturating_sub(1);
            }
        };
        if ty == i1 && self.type_of(c) == i1 {
            if self.int_k(f) == Some((1, 1))
                && once(uses, t)
                && let Some(a) = self.bool_not(t)
            {
                let k = self.bool(true);
                let join = self.join_conditions(true, c, a, open(self, a));
                let id = make(self, i1, join, uses);
                self.insts[i as usize].op = Op::Bin(Bin::Xor, V::Inst(id), k);
                return Some(id);
            }
            if self.int_k(t) == Some((1, 0))
                && once(uses, f)
                && let Some(a) = self.bool_not(f)
            {
                let k = self.bool(true);
                let join = self.join_conditions(false, c, a, open(self, a));
                let id = make(self, i1, join, uses);
                self.insts[i as usize].op = Op::Bin(Bin::Xor, V::Inst(id), k);
                return Some(id);
            }
        }
        if self.type_of(c) != i1 {
            return None;
        }
        if once(uses, t)
            && let Some(Op::Select(c2, a, b)) = op_of(self, t)
            && b == f
            && self.type_of(c2) == i1
        {
            let join = self.join_conditions(true, c, c2, open(self, c2));
            let id = make(self, i1, join, uses);
            unuse(uses, t);
            self.insts[i as usize].op = Op::Select(V::Inst(id), a, f);
            return Some(id);
        }
        if once(uses, f)
            && let Some(Op::Select(c2, a, b)) = op_of(self, f)
            && a == t
            && self.type_of(c2) == i1
        {
            let join = self.join_conditions(false, c, c2, open(self, c2));
            let id = make(self, i1, join, uses);
            unuse(uses, f);
            self.insts[i as usize].op = Op::Select(V::Inst(id), t, b);
            return Some(id);
        }
        if ty == i1
            && once(uses, t)
            && let Some(Op::Bin(Bin::Or, x, y)) = op_of(self, t)
            && (x == f || y == f)
        {
            let c2 = if x == f { y } else { x };
            let join = self.join_conditions(true, c, c2, open(self, c2));
            let id = make(self, i1, join, uses);
            unuse(uses, t);
            self.insts[i as usize].op = Op::Bin(Bin::Or, V::Inst(id), f);
            return Some(id);
        }
        if t == f || !(once(uses, t) || once(uses, f)) {
            return None;
        }
        match (op_of(self, t)?, op_of(self, f)?) {
            (Op::Select(d1, a1, b1), Op::Select(d2, a2, b2)) if d1 == d2 => {
                let (inner, shared_true, k) = if a1 == a2 {
                    (Op::Select(c, b1, b2), true, a1)
                } else if b1 == b2 {
                    (Op::Select(c, a1, a2), false, b1)
                } else {
                    return None;
                };
                let id = make(self, ty, inner, uses);
                unuse(uses, t);
                unuse(uses, f);
                self.insts[i as usize].op =
                    if shared_true { Op::Select(d1, k, V::Inst(id)) } else { Op::Select(d1, V::Inst(id), k) };
                Some(id)
            }
            (Op::Bin(p @ (Bin::And | Bin::Or), a1, b1), Op::Bin(q, a2, b2)) if p == q && self.int_bits(ty).is_some() => {
                let (k, o1, o2) = if a1 == a2 {
                    (a1, b1, b2)
                } else if a1 == b2 {
                    (a1, b1, a2)
                } else if b1 == a2 {
                    (b1, a1, b2)
                } else if b1 == b2 {
                    (b1, a1, a2)
                } else {
                    return None;
                };
                let id = make(self, ty, Op::Select(c, o1, o2), uses);
                unuse(uses, t);
                unuse(uses, f);
                self.insts[i as usize].op = Op::Bin(p, k, V::Inst(id));
                Some(id)
            }
            _ => None,
        }
    }
}
