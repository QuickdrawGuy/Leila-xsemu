use super::super::{Module, Op, Term, V, for_each_operand};
use super::{Bin, Cast, dominates};

#[cfg(test)]
mod tests;

impl Module {
    fn loop_hoistable(&self, i: u32, in_header: bool) -> bool {
        let inst = &self.insts[i as usize];
        let Some(bits) = self.int_bits(inst.ty) else { return false };
        let integer = |v| self.int_bits(self.type_of(v)).is_some();
        match &inst.op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, ..) => in_header,
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, n) => self.shift_below(*n, bits),
            Op::Bin(..) | Op::Select(..) => true,
            Op::Cmp(_, x, _) | Op::Cast(Cast::Trunc | Cast::ZExt | Cast::SExt, x) => integer(*x),
            Op::Call(f, args) => {
                self.integer_intrinsic(&self.funcs[*f as usize].name, args) && args.iter().copied().all(integer)
            }
            _ => false,
        }
    }

    pub(super) fn hoist_loop_integers(&mut self) -> bool {
        let n = self.blocks.len();
        if n == 0 {
            return false;
        }
        let tree = self.dominator_tree();
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &i in blk.phis.iter().chain(&blk.body) {
                def_block[i as usize] = b;
            }
        }
        let mut changed = false;
        for &h in tree.order.iter().rev() {
            let tails: Vec<usize> = tree.preds[h].iter().copied().filter(|&p| dominates(&tree.idom, h, p)).collect();
            if tails.is_empty() {
                continue;
            }
            let before = tree.idom[h];
            if before == h || before >= n || !matches!(self.blocks[before].term, Some(Term::Br(t)) if t == h) {
                continue;
            }
            let mut in_loop = vec![false; n];
            in_loop[h] = true;
            let mut work = Vec::new();
            for t in tails {
                if !in_loop[t] {
                    in_loop[t] = true;
                    work.push(t);
                }
            }
            while let Some(b) = work.pop() {
                for &p in &tree.preds[b] {
                    if !in_loop[p] {
                        in_loop[p] = true;
                        work.push(p);
                    }
                }
            }
            if !tree.preds[h].iter().all(|&p| in_loop[p] || p == before) {
                continue;
            }
            let mut moved = Vec::new();
            for &b in tree.order.iter().filter(|&&b| in_loop[b]) {
                let body = std::mem::take(&mut self.blocks[b].body);
                let mut keep = Vec::with_capacity(body.len());
                for i in body {
                    let mut outside = true;
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        if let V::Inst(d) = v
                            && (def_block[d as usize] == usize::MAX || in_loop[def_block[d as usize]])
                        {
                            outside = false;
                        }
                    });
                    if outside && self.loop_hoistable(i, b == h) {
                        def_block[i as usize] = before;
                        moved.push(i);
                    } else {
                        keep.push(i);
                    }
                }
                self.blocks[b].body = keep;
            }
            if !moved.is_empty() {
                self.blocks[before].body.extend(moved);
                changed = true;
            }
        }
        changed
    }
}
