use super::super::super::{Attr, Bin, Cast, Module, Op, Term, Ty, V, pred};
use super::super::LICM;

struct Loop {
    m: Module,
    i32t: Ty,
    head: usize,
    body: usize,
    i: V,
    x: V,
    y: V,
    store: V,
}

fn looped() -> Loop {
    let mut m = Module::default();
    let i32t = m.int(32);
    let void = m.void();
    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);
    let (entry, head, body, out) = (m.new_block(), m.new_block(), m.new_block(), m.new_block());
    let row_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
    m.ptr(row_ty);
    let rows = m.function("dx.op.cbufferLoadLegacy.i32", row_ty, Some(Attr::ReadOnly), false);
    let store_ty = m.func_ty(void, vec![i32t, i32t, i32t]);
    m.ptr(store_ty);
    let store = m.function("dx.op.bufferStore.i32", store_ty, Some(Attr::NoUnwind), false);
    let row = |m: &mut Module, n: u32| {
        let (op, n) = (m.i32(59), m.i32(n));
        m.call(entry, rows, vec![op, n, n])
    };
    let (x, y, end) = (row(&mut m, 0), row(&mut m, 1), row(&mut m, 2));
    m.terminate(entry, Term::Br(head));
    let i = m.phi(head, i32t);
    let one = m.i32(1);
    let next = m.bin(body, Bin::Add, i, one);
    let zero = m.i32(0);
    m.set_phi(i, vec![(zero, entry), (next, body)]);
    let done = m.cmp(head, pred::EQ, i, end);
    m.terminate(head, Term::CondBr(done, out, body));
    m.terminate(body, Term::Br(head));
    m.terminate(out, Term::Ret);
    Loop { m, i32t, head, body, i, x, y, store }
}

impl Loop {
    fn keep(&mut self, b: usize, v: V) {
        let (op, z) = (self.m.i32(69), self.m.i32(0));
        let v = if self.m.int_bits(self.m.type_of(v)) == Some(32) {
            v
        } else {
            self.m.cast(b, Cast::Bitcast, v, self.i32t)
        };
        self.m.call(b, self.store, vec![op, z, v]);
    }

    fn homes(mut self, values: &[V]) -> Vec<usize> {
        self.m.optimise(LICM);
        self.m.write();
        values
            .iter()
            .map(|&v| {
                let V::Inst(i) = v else { panic!("an instruction") };
                self.m.blocks.iter().position(|b| b.body.contains(&i)).expect("still made")
            })
            .collect()
    }
}

#[test]
fn integer_arithmetic_of_values_made_before_the_loop_moves_out() {
    let mut l = looped();
    let (b, x, y, i) = (l.body, l.x, l.y, l.i);
    let sum = l.m.bin(b, Bin::Add, x, y);
    let mask = l.m.i32(0xff);
    let masked = l.m.bin(b, Bin::And, sum, mask);
    let varying = l.m.bin(b, Bin::Add, masked, i);
    l.keep(b, varying);
    assert_eq!(l.homes(&[sum, masked, varying]), [0, 0, 2], "the sum and its mask move, what uses i stays");
}

#[test]
fn divisions_move_only_from_the_header_and_floats_stay() {
    let mut l = looped();
    let (h, b, x, y) = (l.head, l.body, l.x, l.y);
    let in_body = l.m.bin(b, Bin::UDiv, x, y);
    l.keep(b, in_body);
    let in_head = l.m.bin(h, Bin::URem, x, y);
    l.keep(h, in_head);
    let f32t = l.m.float();
    let xf = l.m.cast(b, Cast::Bitcast, x, f32t);
    let product = l.m.bin(b, Bin::Mul, xf, xf);
    l.keep(b, product);
    let homes = l.homes(&[in_body, in_head, xf, product]);
    assert_eq!(homes, [2, 0, 2, 2], "a body's division may never have run; a product's place matters to fusion");
}

#[test]
fn reads_stay_in_the_loop() {
    let mut l = looped();
    let b = l.body;
    let row_fn = {
        let Op::Call(f, _) = &l.m.insts[match l.x {
            V::Inst(i) => i as usize,
            _ => unreachable!(),
        }]
        .op
        else {
            unreachable!()
        };
        *f
    };
    let (op, n) = (l.m.i32(59), l.m.i32(3));
    let read = l.m.call(b, V::Func(row_fn), vec![op, n, n]);
    l.keep(b, read);
    assert_eq!(l.homes(&[read]), [2]);
}

#[test]
fn conditional_shifts_need_a_bound_and_float_operands_stay_in_place() {
    let mut l = looped();
    let (b, x, y) = (l.body, l.x, l.y);
    let unbounded = l.m.bin(b, Bin::Shl, x, y);
    let width = l.m.i32(32);
    let invalid = l.m.bin(b, Bin::AShr, x, width);
    let mask = l.m.i32(31);
    let amount = l.m.bin(b, Bin::And, y, mask);
    let bounded = l.m.bin(b, Bin::LShr, x, amount);
    let f = l.m.float();
    let a = l.m.cast(0, Cast::Bitcast, x, f);
    let d = l.m.cast(0, Cast::Bitcast, y, f);
    let cmp = l.m.cmp(b, pred::OLT, a, d);
    let converted = l.m.cast(b, Cast::FpToSi, a, l.i32t);
    let cond = l.m.cmp(0, pred::EQ, x, y);
    let selected = l.m.select(b, cond, a, d);
    assert_eq!(l.homes(&[unbounded, invalid, bounded, cmp, converted, selected]), [b, b, 0, b, b, b]);
}
