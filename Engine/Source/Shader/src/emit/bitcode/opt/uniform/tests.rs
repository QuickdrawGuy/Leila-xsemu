use super::super::super::{Attr, Bin, Module, Op, Term, Ty, V, pred};
use super::super::{DEAD, UNIFORM};

struct Kit {
    m: Module,
    i32t: Ty,
}

fn kit() -> (Kit, usize) {
    let mut m = Module::default();
    let i32t = m.int(32);
    let void = m.void();
    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);
    let b = m.new_block();
    (Kit { m, i32t }, b)
}

impl Kit {
    fn op(&mut self, b: usize, name: &str, attr: Attr, opcode: u32, args: &[V]) -> V {
        let mut params = vec![self.i32t];
        params.extend(args.iter().map(|&a| self.m.type_of(a)));
        let fty = self.m.func_ty(self.i32t, params);
        self.m.ptr(fty);
        let f = self.m.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![self.m.i32(opcode)];
        all.extend_from_slice(args);
        self.m.call(b, f, all)
    }

    fn cbuffer(&mut self, b: usize, row: u32) -> V {
        let (z, nu) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(b, "createHandleFromBinding", Attr::ReadNone, 217, &[z, z, nu]);
        let row = self.m.i32(row);
        self.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, 59, &[h, row])
    }

    fn input(&mut self, b: usize, n: u32) -> V {
        let (n, z) = (self.m.i32(n), self.m.i32(0));
        self.op(b, "loadInput.i32", Attr::ReadNone, 4, &[n, z])
    }

    fn first(&mut self, b: usize, x: V) -> V {
        self.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, 118, &[x])
    }

    fn store(&mut self, b: usize, v: V) {
        let z = self.m.i32(0);
        self.op(b, "bufferStore.i32", Attr::NoUnwind, 69, &[z, v]);
    }

    fn firsts_left(mut self) -> usize {
        self.m.optimise(UNIFORM | DEAD);
        self.m.write();
        let reached = self.m.reached();
        let m = &self.m;
        m.blocks
            .iter()
            .enumerate()
            .filter(|(b, _)| reached[*b])
            .flat_map(|(_, blk)| &blk.body)
            .filter(|&&i| {
                matches!(&m.insts[i as usize].op, Op::Call(f, _)
                    if m.funcs[*f as usize].name.starts_with("dx.op.waveReadLaneFirst"))
            })
            .count()
    }
}

fn one_block(make: impl FnOnce(&mut Kit, usize) -> V) -> usize {
    let (mut k, b) = kit();
    let v = make(&mut k, b);
    let r = k.first(b, v);
    k.store(b, r);
    k.m.terminate(b, Term::Ret);
    k.firsts_left()
}

#[test]
fn first_lane_of_constant_buffer_arithmetic_folds_and_of_lane_values_and_memory_stays() {
    let left = one_block(|k, b| {
        let row = k.cbuffer(b, 2);
        let one = k.m.i32(1);
        k.m.bin(b, Bin::Add, row, one)
    });
    assert_eq!(left, 0, "constant buffer arithmetic is one value for the wave");
    assert_eq!(one_block(|k, b| k.input(b, 0)), 1, "an input is the lane's own");
    let left = one_block(|k, b| {
        let row = k.cbuffer(b, 0);
        let (z, nu, u, mask, four) = (k.m.i32(0), k.m.bool(false), k.m.undef(k.i32t), k.m.i8(1), k.m.i32(4));
        let h = k.op(b, "createHandleFromBinding", Attr::ReadNone, 217, &[z, z, nu]);
        k.op(b, "rawBufferLoad.i32", Attr::ReadOnly, 139, &[h, row, u, mask, four])
    });
    assert_eq!(left, 1, "memory reads are never taken as uniform");
    assert_eq!(one_block(|k, _| k.m.undef(k.i32t)), 1, "undef may differ between lanes");
    let left = one_block(|k, b| {
        let x = k.input(b, 0);
        let (sum, signed) = (k.m.i8(0), k.m.i8(0));
        k.op(b, "waveActiveOp.i32", Attr::NoUnwind, 119, &[x, sum, signed])
    });
    assert_eq!(left, 1, "a wave sum is not taken as uniform");
    let left = one_block(|k, b| {
        let x = k.cbuffer(b, 0);
        k.first(b, x)
    });
    assert_eq!(left, 0);
}

#[test]
fn shifts_and_divisions_are_uniform_only_where_they_cannot_be_poison() {
    for (masked, left) in [(false, 1), (true, 0)] {
        let got = one_block(|k, b| {
            let (x, s) = (k.cbuffer(b, 0), k.cbuffer(b, 1));
            let s = if masked {
                let m31 = k.m.i32(31);
                k.m.bin(b, Bin::And, s, m31)
            } else {
                s
            };
            k.m.bin(b, Bin::Shl, x, s)
        });
        assert_eq!(got, left, "shift masked={masked}");
    }
    for (divisor, left) in [(None, 1), (Some(0), 1), (Some(3), 0)] {
        let got = one_block(|k, b| {
            let x = k.cbuffer(b, 0);
            let d = match divisor {
                Some(d) => k.m.i32(d),
                None => k.cbuffer(b, 1),
            };
            k.m.bin(b, Bin::UDiv, x, d)
        });
        assert_eq!(got, left, "divisor {divisor:?}");
    }
}

#[test]
fn derivatives_of_uniform_values_stay() {
    let left = one_block(|k, b| {
        let x = k.cbuffer(b, 0);
        k.op(b, "unary.i32", Attr::ReadNone, 83, &[x])
    });
    assert_eq!(left, 1);
}

fn diamond(lane_branch: bool) -> usize {
    let (mut k, entry) = kit();
    let (a, bb, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
    let x = if lane_branch { k.input(entry, 0) } else { k.cbuffer(entry, 0) };
    let z = k.m.i32(0);
    let c = k.m.cmp(entry, pred::EQ, x, z);
    k.m.terminate(entry, Term::CondBr(c, a, bb));
    k.m.terminate(a, Term::Br(join));
    k.m.terminate(bb, Term::Br(join));
    let phi = k.m.phi(join, k.i32t);
    let (one, two) = (k.m.i32(1), k.m.i32(2));
    k.m.set_phi(phi, vec![(one, a), (two, bb)]);
    let r = k.first(join, phi);
    k.store(join, r);
    k.m.terminate(join, Term::Ret);
    k.firsts_left()
}

#[test]
fn a_join_is_uniform_only_when_no_lane_chose_its_way() {
    assert_eq!(diamond(false), 0, "a branch on a constant buffer row: every lane takes one way");
    assert_eq!(diamond(true), 1, "a branch on a lane's input: lanes join from both ways");
}

fn counted_loop(lane_exit: bool) -> usize {
    let (mut k, entry) = kit();
    let (head, out) = (k.m.new_block(), k.m.new_block());
    let row = k.cbuffer(entry, 1);
    let end = if lane_exit { k.input(entry, 0) } else { k.cbuffer(entry, 0) };
    k.m.terminate(entry, Term::Br(head));
    let i = k.m.phi(head, k.i32t);
    let one = k.m.i32(1);
    let next = k.m.bin(head, Bin::Add, i, one);
    let made = k.m.bin(head, Bin::Add, i, row);
    let zero = k.m.i32(0);
    k.m.set_phi(i, vec![(zero, entry), (next, head)]);
    let done = k.m.cmp(head, pred::EQ, next, end);
    k.m.terminate(head, Term::CondBr(done, out, head));
    let r = k.first(out, next);
    k.store(out, r);
    let r = k.first(out, made);
    k.store(out, r);
    k.m.terminate(out, Term::Ret);
    k.firsts_left()
}

#[test]
fn values_of_a_loop_lanes_leave_apart_stay_read_by_the_first_lane() {
    assert_eq!(counted_loop(false), 0, "every lane leaves at the same iteration");
    assert_eq!(counted_loop(true), 2, "lanes leave at different iterations");
}

#[test]
fn the_temporal_rule_keeps_reads_after_a_loop_lanes_leave_apart() {
    let (mut k, entry) = kit();
    let (head, out) = (k.m.new_block(), k.m.new_block());
    let row = k.cbuffer(entry, 1);
    let x = k.input(entry, 0);
    k.m.terminate(entry, Term::Br(head));
    let one = k.m.i32(1);
    let made = k.m.bin(head, Bin::Add, row, one);
    let inside = k.first(head, made);
    k.store(head, inside);
    let z = k.m.i32(0);
    let done = k.m.cmp(head, pred::EQ, x, z);
    k.m.terminate(head, Term::CondBr(done, out, head));
    let r = k.first(out, made);
    k.store(out, r);
    k.m.terminate(out, Term::Ret);
    assert_eq!(k.firsts_left(), 1, "folded in its own block, kept after the loop");
}

#[test]
fn float_arithmetic_stays_read_by_the_first_lane() {
    let left = one_block(|k, b| {
        let x = k.cbuffer(b, 0);
        let f32t = k.m.float();
        let xf = k.m.cast(b, super::super::super::Cast::Bitcast, x, f32t);
        let p = k.m.bin(b, Bin::Mul, xf, xf);
        k.m.cast(b, super::super::super::Cast::Bitcast, p, k.i32t)
    });
    assert_eq!(left, 1);
}

#[test]
fn conversion_hidden_by_select_and_join_keeps_the_wave_read() {
    use super::super::super::Cast;
    let (mut k, entry) = kit();
    let (a, b, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
    let row = k.cbuffer(entry, 0);
    let zero = k.m.i32(0);
    let c = k.m.cmp(entry, pred::EQ, row, zero);
    let f = k.m.float();
    let bits = k.m.cast(entry, Cast::Bitcast, row, f);
    let converted = k.m.cast(entry, Cast::FpToUi, bits, k.i32t);
    let selected = k.m.select(entry, c, zero, converted);
    k.m.terminate(entry, Term::CondBr(c, a, b));
    k.m.terminate(a, Term::Br(join));
    k.m.terminate(b, Term::Br(join));
    let phi = k.m.phi(join, k.i32t);
    k.m.set_phi(phi, vec![(zero, a), (selected, b)]);
    let r = k.first(join, phi);
    k.store(join, r);
    k.m.terminate(join, Term::Ret);
    assert_eq!(k.firsts_left(), 1);
}

fn escaped_region(escape: bool) -> usize {
    let (mut k, entry) = kit();
    let (a, x, m, n, r, p, join) = (
        k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block(),
        k.m.new_block(), k.m.new_block(), k.m.new_block(),
    );
    let row = k.cbuffer(entry, 0);
    let zero = k.m.i32(0);
    let uniform_c = k.m.cmp(entry, pred::EQ, row, zero);
    let lane_c = {
        let v = k.input(entry, 0);
        k.m.cmp(entry, pred::EQ, v, zero)
    };
    k.m.terminate(entry, Term::CondBr(uniform_c, x, a));
    k.m.terminate(a, Term::Br(join));
    k.m.terminate(x, Term::CondBr(lane_c, m, n));
    k.m.terminate(m, Term::Br(r));
    k.m.terminate(n, Term::Br(p));
    if escape {
        let o = k.m.new_block();
        k.m.terminate(r, Term::CondBr(uniform_c, p, o));
        k.m.terminate(o, Term::Ret);
    } else {
        k.m.terminate(r, Term::Br(p));
    }
    k.m.terminate(p, Term::Br(join));
    let phi = k.m.phi(join, k.i32t);
    let (one, two) = (k.m.i32(1), k.m.i32(2));
    k.m.set_phi(phi, vec![(one, p), (two, a)]);
    let other = k.m.phi(join, k.i32t);
    k.m.set_phi(other, vec![(one, p), (one, a)]);
    let r1 = k.first(join, phi);
    k.store(join, r1);
    let r2 = k.first(join, other);
    k.store(join, r2);
    k.m.terminate(join, Term::Ret);
    k.firsts_left()
}

#[test]
fn an_escape_two_blocks_away_keeps_the_join_wave_wide() {
    assert_eq!(escaped_region(false), 0, "no escape: the lane branch reconverges before the join");
    assert_eq!(escaped_region(true), 2, "an escape behind a uniform branch reaches the lane branch above it");
}
