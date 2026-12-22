use super::{Bin, Module, Op, Term, V, Waterfall, pred};

impl Module {
    pub(super) fn register_waterfall(&self, b: usize, users: &[Option<usize>]) -> Option<Waterfall> {
        let blk = &self.blocks[b];
        let Term::CondBr(done, exit, again) = blk.term? else {
            return None;
        };
        let &[counter, result] = blk.phis.as_slice() else {
            return None;
        };
        let body = &blk.body;
        if exit == b || again != b {
            return None;
        }
        let widths = match body.len() {
            65 => [19, 10, 5, 3, 2, 1],
            63 => [18, 9, 5, 3, 2, 1],
            _ => return None,
        };
        let outside = |x| !matches!(x, V::Inst(i) if body.contains(&i) || blk.phis.contains(&i));
        let k = |x, n| self.int_k(x) == Some((32, n));
        let v = |i: usize| V::Inst(body[i]);
        let op = |i: usize| &self.insts[body[i] as usize].op;
        let Op::Call(f, args) = op(0) else { return None };
        let &[opcode, key] = args.as_slice() else { return None };
        let Op::Bin(Bin::Shl, _, two) = *self.op_of(key)? else {
            return None;
        };
        if !outside(key)
            || !k(two, 2)
            || !k(opcode, 118)
            || self.funcs[*f as usize].name != "dx.op.waveReadLaneFirst.i32"
            || !matches!(*op(1), Op::Cmp(pred::EQ,a,c) if a == v(0) && c == key)
        {
            return None;
        }

        let latch = body.len() - 3;
        let accept = latch - 1;
        let initial = |id: u32, next: V| {
            let Op::Phi(edges) = self.op_of(V::Inst(id))? else {
                return None;
            };
            if edges.len() != 2 || !edges.contains(&(next, b)) {
                return None;
            }
            edges.iter().find(|&&(x, p)| p != b && outside(x)).copied()
        };
        let (start, pre) = initial(counter, v(latch))?;
        let (seed, from) = initial(result, v(accept))?;
        if pre != from
            || !k(start, 0)
            || !matches!(*op(accept), Op::Select(c,x,y) if c==v(1) && x==v(accept-1) && y==V::Inst(result))
            || !matches!(*op(latch), Op::Bin(Bin::Add,x,y) if x==V::Inst(counter) && k(y,1))
            || !matches!(*op(latch+1), Op::Cmp(pred::IUGE,x,y) if x==v(latch) && k(y,256))
            || !matches!(*op(latch+2), Op::Bin(Bin::Or,x,y) if x==v(1) && y==v(latch+1))
            || done != v(latch + 2)
        {
            return None;
        }

        let mut results = vec![(body[0], key), (result, seed), (body[accept], v(accept - 1))];
        let mut pos = 2;
        let mut keep = 0;
        let mut prev = 0..0;
        let mut defaults = 0;
        for (bit, width) in widths.into_iter().enumerate() {
            let source = if bit == 0 {
                v(0)
            } else {
                if !matches!(*op(pos), Op::Bin(Bin::LShr,x,y) if x==v(0) && k(y,bit as u64)) {
                    return None;
                }
                pos += 1;
                v(pos - 1)
            };
            if !matches!(*op(pos), Op::Bin(Bin::And,x,y) if x==source && k(y,1))
                || !matches!(*op(pos+1), Op::Cmp(pred::NE,x,y) if x==v(pos) && k(y,0))
            {
                return None;
            }
            pos += 2;
            let layer = pos..pos + width;
            for (j, i) in layer.clone().enumerate() {
                let Op::Select(c, hi, lo) = *op(i) else { return None };
                if c != v(pos - 1) {
                    return None;
                }
                if bit == 0 {
                    if !outside(hi) {
                        return None;
                    }
                    if lo == V::Inst(result) {
                        defaults += 1
                    } else if !outside(lo) {
                        return None;
                    }
                } else {
                    let child = prev.start + 2 * j;
                    let upper_ok = if child + 1 < prev.end {
                        hi == v(child + 1)
                    } else {
                        k(hi, 0)
                    };
                    if lo != v(child) || !upper_ok {
                        return None;
                    }
                }
                if bit < 2 {
                    results.push((body[i], lo));
                }
            }
            pos = layer.end;
            prev = layer;
            if bit == 1 {
                keep = pos;
            }
        }
        if defaults != 1
            || pos + 2 != accept
            || !matches!(*op(pos), Op::Cmp(pred::IULT,x,y) if x==v(0) && k(y,64))
            || !matches!(*op(pos+1), Op::Select(c,x,y) if c==v(pos) && x==v(pos-1) && k(y,0))
            || blk
                .phis
                .iter()
                .chain(body)
                .any(|&i| i != body[accept] && users[i as usize] != Some(b))
        {
            return None;
        }
        Some(Waterfall {
            exit,
            keep: keep..accept,
            results,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::{
        bitcode::{
            Attr, Cast,
            opt::{REGISTER_WATERFALL, WATERFALL},
        },
        shader::Shader,
    };

    #[derive(Clone, Copy, Debug)]
    enum Case {
        Valid,
        Load,
        Store,
        ExtraPhiUse,
        ChangedDefault,
        Escape,
        NonSelf,
        Short,
    }

    fn fixture(width: usize, case: Case) -> (Module, usize, V, V) {
        let mut s = Shader::new(false);
        let e = s.entry;
        let b = s.m.new_block();
        let exit = s.m.new_block();
        let ty = s.t.i32;
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let two = s.m.i32(2);
        let seed = s.m.i32(99);
        let index = s.op(e, "flattenedThreadIdInGroup.i32", Attr::ReadNone, ty, 96, &[]);
        let key = s.m.bin(e, Bin::Shl, index, two);
        s.m.terminate(e, Term::Br(b));
        let counter = s.m.phi(b, ty);
        let old = s.m.phi(b, ty);
        let first = s.op(b, "waveReadLaneFirst.i32", Attr::ReadOnly, ty, 118, &[key]);
        let matched = s.m.cmp(b, pred::EQ, first, key);
        let mut layer: Vec<_> = (0..2 * width).map(|x| s.m.i32(x as u32)).collect();
        layer[32] = old;
        if matches!(case, Case::ExtraPhiUse) {
            layer[1] = old;
        }
        if matches!(case, Case::Load) {
            let h = s.m.undef(s.t.handle);
            let unused = s.m.undef(ty);
            let mask = s.m.i8(1);
            let align = s.m.i32(4);
            let load = s.op(
                b,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h, first, unused, mask, align],
            );
            let x = s.m.extract(b, load, 0);
            layer[0] = s.m.cast(b, Cast::Bitcast, x, ty);
        }
        if matches!(case, Case::Store) {
            let ptr = s.m.ptr(ty);
            let addr = s.m.undef(ptr);
            s.m.store(b, addr, first);
        }
        for bit in 0..6 {
            let amount = s.m.i32(bit);
            let x = if bit == 0 {
                first
            } else {
                s.m.bin(b, Bin::LShr, first, amount)
            };
            let flag = s.m.bin(b, Bin::And, x, one);
            let set = s.m.cmp(b, pred::NE, flag, zero);
            layer = layer
                .chunks(2)
                .map(|pair| s.m.select(b, set, *pair.get(1).unwrap_or(&zero), pair[0]))
                .collect();
        }
        let bound = s.m.i32(64);
        let valid = s.m.cmp(b, pred::IULT, first, bound);
        let lookup = s.m.select(b, valid, layer[0], zero);
        let miss = if matches!(case, Case::ChangedDefault) { one } else { old };
        let answer = s.m.select(b, matched, lookup, miss);
        let next = s.m.bin(b, Bin::Add, counter, one);
        let limit = s.m.i32(if matches!(case, Case::Short) { 31 } else { 256 });
        let full = s.m.cmp(b, pred::IUGE, next, limit);
        let done = s.m.bin(b, Bin::Or, matched, full);
        let back = if matches!(case, Case::NonSelf) {
            let other = s.m.new_block();
            s.m.terminate(other, Term::Br(b));
            other
        } else {
            b
        };
        s.m.set_phi(counter, vec![(zero, e), (next, back)]);
        s.m.set_phi(old, vec![(seed, e), (answer, back)]);
        s.m.terminate(b, Term::CondBr(done, exit, back));
        let out = s.m.bin(
            exit,
            Bin::Add,
            answer,
            if matches!(case, Case::Escape) { old } else { one },
        );
        s.m.terminate(exit, Term::Ret);
        (s.m, b, out, key)
    }

    #[test]
    fn register_tree_uses_the_local_key_and_unchanged_seed() {
        for width in [18, 19] {
            let (mut m, b, out, key) = fixture(width, Case::Valid);
            assert_eq!(m.collapse_waterfalls(WATERFALL), 0);
            assert_eq!(m.collapse_waterfalls(REGISTER_WATERFALL), 1);
            assert_eq!(m.blocks[b].body.len(), 25);
            assert!(m.blocks[b].phis.is_empty());
            assert!(matches!(m.blocks[b].term, Some(Term::Br(_))));
            let Op::Bin(Bin::Add, value, _) = *m.op_of(out).unwrap() else {
                panic!()
            };
            for i in 0..256 {
                let mut values = vec![None; m.insts.len()];
                let V::Inst(id) = key else { panic!() };
                values[id as usize] = Some(i * 4);
                for &id in &m.blocks[b].body {
                    let get = |x| match x {
                        V::Inst(j) => values[j as usize].unwrap(),
                        _ => m.int_value(x).unwrap(),
                    };
                    values[id as usize] = Some(match m.insts[id as usize].op {
                        Op::Bin(Bin::LShr, x, n) => get(x) >> get(n),
                        Op::Bin(Bin::And, x, n) => get(x) & get(n),
                        Op::Cmp(pred::NE, x, y) => i64::from(get(x) != get(y)),
                        Op::Cmp(pred::IULT, x, y) => i64::from(get(x) < get(y)),
                        Op::Select(c, x, y) => get(if get(c) != 0 { x } else { y }),
                        _ => panic!("unexpected operation"),
                    });
                }
                let V::Inst(result) = value else { panic!() };
                let expected = if i == 8 {
                    99
                } else if 4 * i < 2 * width as i64 {
                    4 * i
                } else {
                    0
                };
                assert_eq!(values[result as usize], Some(expected));
            }
        }
    }

    #[test]
    fn register_waterfall_requires_a_pure_tree_and_an_unchanged_miss() {
        for case in [
            Case::Load,
            Case::Store,
            Case::ExtraPhiUse,
            Case::ChangedDefault,
            Case::Escape,
            Case::NonSelf,
            Case::Short,
        ] {
            let (mut m, b, _, _) = fixture(19, case);
            assert_eq!(m.collapse_waterfalls(REGISTER_WATERFALL), 0, "{case:?}");
            assert_eq!(m.blocks[b].phis.len(), 2);
        }
    }
}
