mod register;

use super::{Bin, Cast, Module, Op, SLOT_TABLES, Term, V, for_each_operand, pred};

struct Waterfall {
    exit: usize,
    keep: std::ops::Range<usize>,
    results: Vec<(u32, V)>,
}

impl Module {
    fn waterfall_pair(&self, v: V) -> Option<[V; 2]> {
        let Op::Bin(Bin::Or, lo, shifted) = *self.op_of(v)? else {
            return None;
        };
        let Op::Bin(Bin::Shl, hi, amount) = *self.op_of(shifted)? else {
            return None;
        };
        let word = |x| {
            let Op::Cast(Cast::ZExt, w) = *self.op_of(x)? else {
                return None;
            };
            (self.int_bits(self.type_of(x)) == Some(64)
                && self.int_bits(self.type_of(w)) == Some(32))
            .then_some(w)
        };
        (self.int_value(amount) == Some(32)).then_some([word(lo)?, word(hi)?])
    }

    fn waterfall(&self, b: usize, users: &[Option<usize>]) -> Option<Waterfall> {
        let block = &self.blocks[b];
        let Term::CondBr(test, again, exit) = block.term? else {
            return None;
        };
        let body = &block.body;
        let n = block.phis.len().checked_sub(1)?;
        if again != b || exit == b || !(1..=3).contains(&n) {
            return None;
        }
        let sample = body.len().checked_sub(6 + 3 * n)?;
        if !matches!(sample, 15 | 20) {
            return None;
        }
        let v = |i: usize| V::Inst(body[i]);
        let op = |i: usize| &self.insts[body[i] as usize].op;
        let outside = |x| match x {
            V::Inst(i) => !body.contains(&i) && !block.phis.contains(&i),
            _ => true,
        };
        let call = |i: usize, name: &str| {
            let Op::Call(f, args) = op(i) else {
                return None;
            };
            (self.funcs[*f as usize].name == name).then_some(args.as_slice())
        };
        for (base, first) in [(4, 0), (9, 2)] {
            let Op::Cmp(pred::EQ, packed, mine) = *op(base + 4) else {
                return None;
            };
            let words = self.waterfall_pair(mine)?;
            if !outside(mine)
                || packed != v(base + 3)
                || self.waterfall_pair(packed)? != [v(first), v(first + 1)]
                || !matches!(*op(base+3), Op::Bin(Bin::Or, a, c) if a == v(base) && c == v(base+2))
                || !matches!(*op(base+2), Op::Bin(Bin::Shl, a, _) if a == v(base+1))
            {
                return None;
            }
            for (j, x) in words.into_iter().enumerate() {
                let [_, arg] = call(first + j, "dx.op.waveReadLaneFirst.i32")? else {
                    return None;
                };
                if *arg != x
                    || !outside(x)
                    || matches!(x,V::Const(c) if self.consts[c as usize].1 == super::Const::Undef)
                {
                    return None;
                }
            }
        }
        if !matches!(*op(14), Op::Bin(Bin::And,a,c) if a == v(13) && c == v(8)) {
            return None;
        }
        let args = call(sample, "dx.op.sampleLevel.f32")?;
        if args.len() != 11 || !args[2..].iter().copied().all(outside) {
            return None;
        }
        if sample == 20 {
            let [_, h, at, unused, mask, align] = call(15, "dx.op.rawBufferLoad.f32")? else {
                return None;
            };
            let [_, index, sampler, non_uniform] = call(18, "dx.op.createHandleFromHeap")? else {
                return None;
            };
            let [_, handle, props] = call(19, "dx.op.annotateHandle")? else {
                return None;
            };
            if self.place_host_table(*h) != Some(SLOT_TABLES)
                || !outside(*h)
                || !outside(*at)
                || !matches!(*unused, V::Const(_))
                || self.int_k(*mask) != Some((8, 1))
                || self.int_k(*align) != Some((32, 4))
                || self.int_k(*sampler) != Some((1, 0))
                || self.int_k(*non_uniform) != Some((1, 0))
                || !matches!(*props, V::Const(_))
                || !matches!(*op(16), Op::Extract(x,0) if x == v(15))
                || !matches!(*op(17), Op::Cast(Cast::Bitcast,x) if x == v(16))
                || *index != v(17)
                || *handle != v(18)
                || args[1] != v(19)
            {
                return None;
            }
        } else if !outside(args[1]) {
            return None;
        }

        let phi = |i: usize| V::Inst(block.phis[i]);
        let initial = |i: usize, next: V| {
            let Op::Phi(edges) = self.op_of(phi(i))? else {
                return None;
            };
            if edges.len() != 2 || !edges.contains(&(next, b)) {
                return None;
            }
            edges
                .iter()
                .find(|&&(x, p)| p != b && outside(x))
                .map(|e| e.0)
        };
        let end = body.len() - 5;
        let mut results = Vec::new();
        for j in 0..n {
            let k = sample + 1 + 2 * j;
            let s = end - n + j;
            if !matches!(*op(k), Op::Extract(x,0..=3) if x == v(sample))
                || !matches!(*op(k+1), Op::Cast(Cast::Bitcast,x) if x == v(k))
                || !matches!(*op(s), Op::Select(c,x,y) if c == v(14) && x == v(k+1) && y == phi(j+1))
            {
                return None;
            }
            initial(j + 1, v(s))?;
            results.push((body[s], v(k + 1)));
        }
        if !matches!(*op(end), Op::Bin(Bin::Xor,x,y) if x==v(8) && self.int_k(y)==Some((1,1)))
            || !matches!(*op(end+1), Op::Select(c,x,y) if c==v(13) && x==v(end) && self.int_k(y)==Some((1,1)))
            || !matches!(*op(end+2), Op::Bin(Bin::Add,x,y) if x==phi(0) && self.int_k(y)==Some((32,1)))
            || self.int_k(initial(0, v(end + 2))?) != Some((32, 0))
            || !matches!(*op(end+3), Op::Cmp(pred::IULT,x,y) if x==v(end+2) && self.int_k(y)==Some((32,256)))
            || !matches!(*op(end+4), Op::Bin(Bin::And,x,y) if x==v(end+1) && y==v(end+3))
            || test != v(end + 4)
        {
            return None;
        }
        if block
            .phis
            .iter()
            .chain(&body[..15])
            .chain(&body[end..])
            .any(|&i| users[i as usize] != Some(b))
        {
            return None;
        }
        Some(Waterfall {
            exit,
            keep: 15..end - n,
            results,
        })
    }

    pub(crate) fn collapse_waterfalls(&mut self, passes: u32) -> usize {
        if !self
            .blocks
            .iter()
            .enumerate()
            .any(|(b, blk)| matches!(blk.term, Some(Term::CondBr(_, t, f)) if t == b || f == b))
        {
            return 0;
        }
        let mut users = vec![None; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            let mut note = |x| {
                if let V::Inst(i) = x {
                    let slot = &mut users[i as usize];
                    if *slot.get_or_insert(b) != b {
                        *slot = Some(usize::MAX);
                    }
                }
            };
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, &mut note);
            }
            if let Some(Term::CondBr(x, ..)) = blk.term {
                note(x);
            }
        }
        let mut repl = vec![None; self.insts.len()];
        let mut count = 0;
        for b in 0..self.blocks.len() {
            let blk = &self.blocks[b];
            let matched = match blk.term {
                Some(Term::CondBr(_, t, _)) if t == b && passes & super::WATERFALL != 0 => self.waterfall(b, &users),
                Some(Term::CondBr(_, _, f)) if f == b && passes & super::REGISTER_WATERFALL != 0 => {
                    self.register_waterfall(b, &users)
                }
                _ => None,
            };
            let Some(w) = matched else {
                continue;
            };
            let blk = &mut self.blocks[b];
            blk.term = Some(Term::Br(w.exit));
            blk.phis.clear();
            blk.body = blk.body[w.keep].to_vec();
            for (i, x) in w.results {
                repl[i as usize] = Some(x);
            }
            count += 1;
        }
        if count > 0 {
            self.rewrite_values(&repl);
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::{bitcode::Attr, shader::Shader};

    fn pack(m: &mut Module, b: usize, lo: V, hi: V) -> V {
        let ty = m.int(64);
        let shift = m.int_const(ty, 32);
        let a = m.cast(b, Cast::ZExt, lo, ty);
        let c = m.cast(b, Cast::ZExt, hi, ty);
        let top = m.bin(b, Bin::Shl, c, shift);
        m.bin(b, Bin::Or, a, top)
    }

    #[derive(Clone, Copy)]
    enum Case {
        Invariant,
        Elected,
        Derivative,
        Extra,
        Store,
        Escape,
        ShortLimit,
        WrongKey,
    }

    fn fixture(case: Case) -> (Module, usize, V, V) {
        let mut s = Shader::new(false);
        let e = s.entry;
        let b = s.m.new_block();
        let exit = s.m.new_block();
        let ty = s.t.i32;
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let yes = s.m.bool(true);
        let words = [zero, one, s.m.i32(2), s.m.i32(3)];
        let lo = pack(&mut s.m, e, words[0], words[1]);
        let hi = pack(&mut s.m, e, words[2], words[3]);
        s.m.terminate(e, Term::Br(b));
        let counter = s.m.phi(b, ty);
        let old = s.m.phi(b, ty);
        let elected =
            words.map(|x| s.op(b, "waveReadLaneFirst.i32", Attr::ReadOnly, ty, 118, &[x]));
        let a = pack(&mut s.m, b, elected[0], elected[1]);
        let left = s.m.cmp(
            b,
            pred::EQ,
            a,
            if matches!(case, Case::WrongKey) {
                hi
            } else {
                lo
            },
        );
        let c = pack(&mut s.m, b, elected[2], elected[3]);
        let right = s.m.cmp(b, pred::EQ, c, hi);
        let matched = s.m.bin(b, Bin::And, right, left);
        let h = s.m.undef(s.t.handle);
        let f = s.m.f32(0);
        let offset = if matches!(case, Case::Elected) {
            elected[0]
        } else {
            zero
        };
        let (name, code) = if matches!(case, Case::Derivative) {
            ("sample.f32", 60)
        } else {
            ("sampleLevel.f32", 62)
        };
        let read = s.op(
            b,
            name,
            Attr::ReadOnly,
            s.t.res_ret,
            code,
            &[h, h, f, f, f, f, offset, zero, zero, f],
        );
        let channel = s.m.extract(b, read, 0);
        let bits = s.m.cast(b, Cast::Bitcast, channel, ty);
        let result = s.m.select(b, matched, bits, old);
        match case {
            Case::Extra => {
                s.m.bin(b, Bin::Add, bits, one);
            }
            Case::Store => {
                let ptr = s.m.ptr(ty);
                let addr = s.m.undef(ptr);
                s.m.store(b, addr, bits);
            }
            _ => {}
        }
        let no = s.m.bin(b, Bin::Xor, left, yes);
        let retry = s.m.select(b, right, no, yes);
        let next = s.m.bin(b, Bin::Add, counter, one);
        let limit = s.m.i32(if matches!(case, Case::ShortLimit) {
            4
        } else {
            256
        });
        let ok = s.m.cmp(b, pred::IULT, next, limit);
        let again = s.m.bin(b, Bin::And, retry, ok);
        s.m.set_phi(counter, vec![(zero, e), (next, b)]);
        s.m.set_phi(old, vec![(zero, e), (result, b)]);
        s.m.terminate(b, Term::CondBr(again, b, exit));
        let out = s.m.bin(
            exit,
            Bin::Add,
            result,
            if matches!(case, Case::Escape) {
                next
            } else {
                one
            },
        );
        s.m.terminate(exit, Term::Ret);
        (s.m, b, out, bits)
    }

    #[test]
    fn matching_lane_gets_the_invariant_sample() {
        let (mut m, b, out, bits) = fixture(Case::Invariant);
        assert_eq!(m.collapse_waterfalls(super::super::WATERFALL), 1);
        assert!(m.blocks[b].phis.is_empty());
        assert!(matches!(m.blocks[b].term, Some(Term::Br(_))));
        assert_eq!(m.blocks[b].body.len(), 3);
        assert!(matches!(m.op_of(out),Some(Op::Bin(Bin::Add,x,_)) if *x==bits));
        assert_eq!(m.collapse_waterfalls(super::super::WATERFALL), 0);
    }

    #[test]
    fn keep_unproven_waterfalls() {
        for case in [
            Case::Elected,
            Case::Derivative,
            Case::Extra,
            Case::Store,
            Case::Escape,
            Case::ShortLimit,
            Case::WrongKey,
        ] {
            let (mut m, b, _, _) = fixture(case);
            assert_eq!(m.collapse_waterfalls(super::super::WATERFALL), 0);
            assert!(matches!(m.blocks[b].term,Some(Term::CondBr(_,t,_)) if t==b));
        }
    }
}
