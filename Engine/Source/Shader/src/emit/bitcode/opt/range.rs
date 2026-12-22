use super::super::{Cast, Module, Op, Term, V};
use super::{Bin, map_operands, pred, resolve};

#[cfg(test)]
mod tests;

impl Module {
    fn range_identity(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        match self.insts[i as usize].op.clone() {
            Op::Cmp(pred::IULT, sum, base) => {
                let &Op::Bin(Bin::Add, a, b) = self.op_of(sum)? else { return None };
                (self.int_bits(self.type_of(sum)) == Some(32) && (base == a || base == b) && self.add_cannot_wrap(a, b))
                    .then(|| self.bool(false))
            }
            op @ Op::Call(..) => {
                if let Some((a, b)) = self.binary_i32(&op, 39) {
                    if a == b {
                        return Some(a);
                    }
                    for (sum, term) in [(a, b), (b, a)] {
                        if let Some(&Op::Bin(Bin::Add, x, y)) = self.op_of(sum)
                            && (term == x || term == y)
                            && self.add_cannot_wrap(x, y)
                        {
                            return Some(sum);
                        }
                    }
                    if self.int_k(a).is_some_and(|(_, k)| k == 0) {
                        return Some(b);
                    }
                    if self.int_k(b).is_some_and(|(_, k)| k == 0) {
                        return Some(a);
                    }
                    return None;
                }
                let (a, b) = self.binary_i32(&op, 40)?;
                if a == b {
                    return Some(a);
                }
                let (x, limit) = match (self.int_k(a), self.int_k(b)) {
                    (_, Some((_, k))) => (a, k),
                    (Some((_, k)), None) => (b, k),
                    _ => return None,
                };
                if self.unsigned_max(x, 32, 6) <= limit {
                    return Some(x);
                }
                if self.int_k(x).is_some() {
                    return Some(self.i32(limit as u32));
                }
                if let Some(inner) = self.op_of(x).cloned()
                    && let Some((p, q)) = self.binary_i32(&inner, 40)
                    && let Some((input, inner_limit)) = match (self.int_k(p), self.int_k(q)) {
                        (_, Some((_, k))) => Some((p, k)),
                        (Some((_, k)), None) => Some((q, k)),
                        _ => None,
                    }
                    && inner_limit > limit
                    && let Op::Call(_, args) = &mut self.insts[i as usize].op
                {
                    for arg in &mut args[1..] {
                        if *arg == x {
                            *arg = input;
                        }
                    }
                    *changed = true;
                }
                None
            }
            Op::Bin(Bin::And, a, b) => {
                let (x, bits, k) = self.int_k(b).map(|(w, k)| (a, w, k)).or_else(|| self.int_k(a).map(|(w, k)| (b, w, k)))?;
                if self.int_k(x).is_some() {
                    return None;
                }
                let max = self.unsigned_max(x, bits, 6);
                let possible = u64::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                let cleared = possible & !k & super::mask(bits);
                let count = u64::BITS - cleared.leading_zeros();
                self.low_bits_zero(x, count, 4).then_some(x)
            }
            Op::Cast(outer @ (Cast::Trunc | Cast::ZExt | Cast::SExt), V::Inst(inner)) => {
                let Op::Cast(extension @ (Cast::ZExt | Cast::SExt), x) = self.insts[inner as usize].op else {
                    return None;
                };
                let cast = match outer {
                    Cast::Trunc => {
                        let to = self.int_bits(self.insts[i as usize].ty)?;
                        let from = self.int_bits(self.type_of(x))?;
                        match to.cmp(&from) {
                            std::cmp::Ordering::Less => Cast::Trunc,
                            std::cmp::Ordering::Equal => return Some(x),
                            std::cmp::Ordering::Greater => extension,
                        }
                    }
                    Cast::SExt => extension,
                    Cast::ZExt if extension == Cast::ZExt => Cast::ZExt,
                    _ => return None,
                };
                self.insts[i as usize].op = Op::Cast(cast, x);
                *changed = true;
                None
            }
            _ => None,
        }
    }

    pub(super) fn simplify_ranges(&mut self) -> bool {
        let reached = self.reached();
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        for b in 0..self.blocks.len() {
            if !reached[b] {
                continue;
            }
            for k in 0..self.blocks[b].body.len() {
                let i = self.blocks[b].body[k];
                map_operands(&mut self.insts[i as usize].op, |v| resolve(&repl, v));
                if let Some(v) = self.range_identity(i, &mut changed)
                    && v != V::Inst(i)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                }
            }
        }
        if changed {
            for inst in &mut self.insts {
                map_operands(&mut inst.op, |v| resolve(&repl, v));
            }
            for blk in &mut self.blocks {
                if let Some(Term::CondBr(c, t, f)) = blk.term {
                    blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
        }
        changed
    }
}
