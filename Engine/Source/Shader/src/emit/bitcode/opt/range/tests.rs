use super::super::super::{Bin, Cast, Op, pred};
use super::super::fold_tests::{Kit, count, same};
use super::super::{DEAD, RANGE};

const PASSES: u32 = RANGE | DEAD;

fn umin(k: &mut Kit, x: super::super::super::V, limit: u32) -> super::super::super::V {
    let (i32t, limit) = (k.m.int(32), k.m.i32(limit));
    k.op("binary.i32", i32t, 40, &[x, limit])
}

fn masked(k: &mut Kit, n: u32, mask: u32) -> super::super::super::V {
    let x = k.input(n);
    let m = k.m.i32(mask);
    k.m.bin(k.b, Bin::And, x, m)
}

fn bounds_left(m: &super::super::super::Module) -> usize {
    count(m, |op| matches!(op, Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.binary.i32" && m.int_value(args[0]) == Some(40)))
}

#[test]
fn a_bound_that_cannot_change_its_value_goes() {
    let (m, _) = same(PASSES, |k| {
        let a = masked(k, 0, 0xff);
        let b = masked(k, 1, 0xff);
        let sum = k.m.bin(k.b, Bin::Add, a, b);
        let x = umin(k, sum, 510);
        k.store(x);
    });
    assert_eq!(bounds_left(&m), 0, "0xff + 0xff <= 510");
    let (m, _) = same(PASSES, |k| {
        let a = masked(k, 0, 0xff);
        let b = masked(k, 1, 0xff);
        let sum = k.m.bin(k.b, Bin::Add, a, b);
        let x = umin(k, sum, 509);
        k.store(x);
    });
    assert_eq!(bounds_left(&m), 1, "0xff + 0xff can pass 509");
    let (m, _) = same(PASSES, |k| {
        let a = k.input(0);
        let one = k.m.i32(1);
        let sum = k.m.bin(k.b, Bin::Add, a, one);
        let x = umin(k, sum, 0x7fff_ffc0);
        k.store(x);
    });
    assert_eq!(bounds_left(&m), 1, "an input plus one may wrap");
}

#[test]
fn bounds_of_bounds_keep_the_tighter() {
    for (inner, outer) in [(100, 50), (50, 100), (50, 50)] {
        let (m, _) = same(PASSES, |k| {
            let x = k.input(0);
            let y = umin(k, x, inner);
            let z = umin(k, y, outer);
            k.store(z);
        });
        assert_eq!(bounds_left(&m), 1, "UMin(UMin(x, {inner}), {outer})");
    }
}

#[test]
fn masks_of_bits_known_zero_go_and_others_stay() {
    let (m, _) = same(PASSES, |k| {
        let x = masked(k, 0, 0xff);
        let four = k.m.i32(4);
        let shifted = k.m.bin(k.b, Bin::Shl, x, four);
        let m = k.m.i32(0xff0);
        let y = k.m.bin(k.b, Bin::And, shifted, m);
        k.store(y);
    });
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 1, "(x & 0xff) << 4 has no bit 0xff0 clears");
    let (m, _) = same(PASSES, |k| {
        let x = masked(k, 0, 0xff);
        let m = k.m.i32(0xfe);
        let y = k.m.bin(k.b, Bin::And, x, m);
        k.store(y);
    });
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 2, "bit 0 may be set");
}

#[test]
fn umax_of_zero_or_itself_is_its_operand() {
    let (m, _) = same(PASSES, |k| {
        let x = k.input(0);
        let zero = k.m.i32(0);
        let i32t = k.m.int(32);
        let max_zero = k.op("binary.i32", i32t, 39, &[x, zero]);
        k.store(max_zero);
        let max_self = k.op("binary.i32", i32t, 39, &[x, x]);
        k.store(max_self);
        let min_self = k.op("binary.i32", i32t, 40, &[x, x]);
        k.store(min_self);
    });
    let bounds = count(
        &m,
        |op| matches!(op, Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.binary.i32"
            && matches!(m.int_value(args[0]), Some(39 | 40))),
    );
    assert_eq!(bounds, 0);
}

#[test]
fn products_and_bounds_preserve_alignment_for_mask_folding() {
    let (m, _) = same(PASSES, |k| {
        let x = k.input(0);
        let four = k.m.i32(4);
        let product = k.m.bin(k.b, Bin::Mul, x, four);
        let keep = k.m.i32(0xffff_fffc);
        let masked = k.m.bin(k.b, Bin::And, product, keep);
        k.store(masked);
    });
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 0, "x * 4 has two low zero bits");

    let (m, _) = same(PASSES, |k| {
        let (x, y) = (k.input(0), k.input(1));
        let four = k.m.i32(4);
        let (a, b) = (
            k.m.bin(k.b, Bin::Mul, x, four),
            k.m.bin(k.b, Bin::Mul, y, four),
        );
        let i32t = k.m.int(32);
        let bound = k.op("binary.i32", i32t, 40, &[a, b]);
        let keep = k.m.i32(0xffff_fffc);
        let masked = k.m.bin(k.b, Bin::And, bound, keep);
        k.store(masked);
    });
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 0, "UMin of two aligned values is aligned");
}

#[test]
fn extensions_and_truncations_keep_low_zero_bits() {
    let (m, _) = same(PASSES, |k| {
        let x = k.input(0);
        let (i32t, i64t) = (k.m.int(32), k.m.int(64));
        let low_zero = k.m.i32(0xffff_fff0);
        let aligned = k.m.bin(k.b, Bin::And, x, low_zero);
        let z = k.m.cast(k.b, Cast::ZExt, aligned, i64t);
        let keep = k.m.int_const(i64t, 0xffff_ffff_ffff_fff0u64 as i64);
        let masked = k.m.bin(k.b, Bin::And, z, keep);
        let narrow = k.m.cast(k.b, Cast::Trunc, masked, i32t);
        k.store(narrow);
    });
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 1, "the zero-extended mask keeps its low zero bits");

    let (m, _) = same(PASSES, |k| {
        let x = k.input(0);
        let (i32t, i64t) = (k.m.int(32), k.m.int(64));
        let wide = k.m.cast(k.b, Cast::ZExt, x, i64t);
        let low_zero = k.m.int_const(i64t, 0xffff_ffff_ffff_fff0u64 as i64);
        let aligned = k.m.bin(k.b, Bin::And, wide, low_zero);
        let narrow = k.m.cast(k.b, Cast::Trunc, aligned, i32t);
        let keep = k.m.i32(0xffff_fff0);
        let masked = k.m.bin(k.b, Bin::And, narrow, keep);
        k.store(masked);
    });
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::And, ..))), 1, "a truncation keeps the source's low zero bits");
}

#[test]
fn overflow_checks_of_sums_that_cannot_wrap_are_false() {
    for (mask, folds) in [(0xffff, true), (0xffff_ffff, false)] {
        let (m, _) = same(PASSES, |k| {
            let a = masked(k, 0, mask);
            let b = masked(k, 1, 0xffff);
            let sum = k.m.bin(k.b, Bin::Add, a, b);
            let wrapped = k.m.cmp(k.b, pred::IULT, sum, a);
            k.store(wrapped);
            let i32t = k.m.int(32);
            let max = k.op("binary.i32", i32t, 39, &[sum, a]);
            k.store(max);
        });
        let left = count(&m, |op| matches!(op, Op::Cmp(..)));
        assert_eq!(left == 0, folds, "mask {mask:#x}");
    }
}
