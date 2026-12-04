use super::*;
use crate::emit::census::{self, Census, KINDS};
use crate::emit::cost::{self, Rewrite};

const NONZERO: u32 = Rewrite::MinMaxNonzero as u32;
const CLAMP: u32 = Rewrite::Med3Clamp as u32;

fn built(set: u32, body: &[u32]) -> (HostShader, Census) {
    cost::with(set, || {
        census::counting(|| {
            let shader = build_valu_cs(body);
            let counts = census::take(&shader.dxil).expect("the module was counted");
            (shader, counts)
        })
    })
}

fn count(c: &Census, kind: &str) -> u32 {
    c.counts[KINDS.iter().position(|k| *k == kind).expect("a kind")]
}

fn stored(shader: &HostShader, cases: &[[u32; 4]]) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    run_cases(shader, cases, |backend, i, _, got| {
        out.push((format!("{backend} case {i}"), got))
    });
    out
}

const FLOATS: [u32; 20] = [
    0x0000_0000,
    0x8000_0000,
    0x0000_0001,
    0x8000_0001,
    0x007F_FFFF,
    0x807F_FFFF,
    0x0080_0000,
    0x3F80_0000,
    0xBF80_0000,
    0x3F00_0000,
    0xBF00_0000,
    0x4020_0000,
    0xC0A0_0000,
    0x3F7F_FFFF,
    0x7F7F_FFFF,
    0x7F80_0000,
    0xFF80_0000,
    0x7FC0_0000,
    0xFFC0_0001,
    0x7F80_0001,
];

const PAIR_FLOATS: [usize; 14] = [0, 1, 2, 3, 4, 6, 7, 8, 9, 12, 15, 16, 17, 18];
const TRIPLE_FLOATS: [usize; 7] = [0, 1, 2, 7, 8, 12, 17];

fn cases(n: usize) -> Vec<[u32; 4]> {
    let pick = |of: &[usize]| of.iter().map(|&i| FLOATS[i]).collect::<Vec<u32>>();
    let floats = match n {
        1 => FLOATS.to_vec(),
        2 => pick(&PAIR_FLOATS),
        _ => pick(&TRIPLE_FLOATS),
    };
    let mut out = vec![[0u32; 4]];
    for k in 0..n {
        out = out
            .iter()
            .flat_map(|c| {
                floats.iter().map(move |&f| {
                    let mut c = *c;
                    c[k] = f;
                    c
                })
            })
            .collect();
    }
    out
}

fn agree(what: &str, body: &[u32], operands: usize, fewer: u32) -> (Census, Census) {
    let cases = cases(operands);
    let (none, none_counts) = built(0, body);
    let want = stored(&none, &cases);
    let mut all_counts = none_counts.clone();
    let alone: &[u32] = if operands <= 2 {
        &[NONZERO, CLAMP]
    } else {
        &[]
    };
    for set in alone.iter().copied().chain([cost::ALL]) {
        let (shader, counts) = built(set, body);
        assert_eq!(
            stored(&shader, &cases),
            want,
            "{what}: rewrites {set:#b} store other bits"
        );
        let (now, before) = (count(&counts, "total"), count(&none_counts, "total"));
        if (set == cost::ALL && fewer != 0) || (set != cost::ALL && set & fewer != 0) {
            assert!(
                now < before,
                "{what}: rewrites {set:#b} write {now} instructions, none write {before}"
            );
        } else {
            assert!(
                now <= before,
                "{what}: rewrites {set:#b} write {now} instructions, none write {before}"
            );
        }
        if set == cost::ALL {
            all_counts = counts;
        }
    }
    eprintln!(
        "{what}: {} instructions with no rewrite, {} with all ({} selects, {} calls, {} bitcasts before; {}, {}, {} after)",
        count(&none_counts, "total"),
        count(&all_counts, "total"),
        count(&none_counts, "select"),
        count(&none_counts, "math_call"),
        count(&none_counts, "bitcast"),
        count(&all_counts, "select"),
        count(&all_counts, "math_call"),
        count(&all_counts, "bitcast"),
    );
    (none_counts, all_counts)
}

const V_MIN_F32: u16 = 0x10F;
const V_MAX_F32: u16 = 0x110;
const V_MAX3_F32: u16 = 0x154;
const V_MED3_F32: u16 = 0x157;
const V_MUL_F32: u16 = 0x108;
const V_ADD_F32: u16 = 0x103;
const V_FMA_F32: u16 = 0x14B;
const ZERO: u16 = 128;
const ONE: u16 = 242;
const MINUS_ONE: u16 = 243;
const TWO: u16 = 244;
const LITERAL: u16 = 255;

fn v(n: u8) -> u16 {
    vgpr(n)
}

#[test]
fn a_maximum_with_a_constant_that_is_not_zero_leaves_out_the_test_for_two_zeros() {
    for (what, op, a, b) in [
        ("max(x, 1.0)", V_MAX_F32, v(1), ONE),
        ("min(-1.0, x)", V_MIN_F32, MINUS_ONE, v(1)),
        ("max(2.0, x)", V_MAX_F32, TWO, v(1)),
    ] {
        let body = vop3(op, 0, a, b, 0);
        agree(what, &body, 1, NONZERO);
    }
    for (what, bits) in [("a denormal constant", 0x0000_0001u32), ("a NaN constant", 0x7FC0_0000)] {
        let mut body = Vec::new();
        body.extend(vop3(V_MAX_F32, 0, v(1), LITERAL, 0));
        body.push(bits);
        agree(&format!("max(x, {what})"), &body, 1, NONZERO);
    }
    for (what, op) in [("max(x, 0)", V_MAX_F32), ("min(x, 0)", V_MIN_F32)] {
        let body = vop3(op, 0, v(1), ZERO, 0);
        agree(what, &body, 1, 0);
    }
}

#[test]
fn the_median_of_a_value_and_two_constants_is_a_clamp() {
    let (zero, one) = (ZERO, ONE);
    for (what, a, b, c) in [
        ("med3(x, -1, 2)", v(1), MINUS_ONE, TWO),
        ("med3(2, x, -1)", TWO, v(1), MINUS_ONE),
        ("med3(-1, 2, x)", MINUS_ONE, TWO, v(1)),
        ("med3(x, 2, 1)", v(1), TWO, one),
        ("med3(1, x, 2)", one, v(1), TWO),
    ] {
        let body = vop3(V_MED3_F32, 0, a, b, c);
        let (none, all) = agree(what, &body, 1, CLAMP);
        assert!(
            count(&all, "total") + 6 <= count(&none, "total") && count(&all, "select") < count(&none, "select"),
            "{what}: the median's own code is gone"
        );
    }
    for (what, a, b, c) in [
        ("med3(x, 0, 1)", v(1), zero, one),
        ("med3(0, x, 1)", zero, v(1), one),
        ("med3(x, 1, 0)", v(1), one, zero),
    ] {
        let body = vop3(V_MED3_F32, 0, a, b, c);
        agree(what, &body, 1, 0);
    }
    let mut body = Vec::new();
    body.extend(vop3(V_MED3_F32, 0, v(1), LITERAL, ONE));
    body.push(0x8000_0000);
    agree("med3(x, -0, 1)", &body, 1, 0);
    for (what, bound) in [("a denormal", 0x0000_0001u32), ("a negative denormal", 0x8000_0001)] {
        let mut body = Vec::new();
        body.extend(vop3(V_MED3_F32, 0, v(1), LITERAL, ONE));
        body.push(bound);
        agree(&format!("med3(x, {what}, 1)"), &body, 1, 0);
    }
    let body = vop3(V_MED3_F32, 0, v(1), ONE, ONE);
    agree("med3(x, 1, 1)", &body, 1, CLAMP);
    let body = vop3(V_MED3_F32, 0, v(1), v(2), ONE);
    agree("med3(x, y, 1)", &body, 2, 0);
    let mut body = Vec::new();
    body.extend(vop3(V_MED3_F32, 0, v(1), LITERAL, ONE));
    body.push(0x7FC0_0000);
    agree("med3(x, NaN, 1)", &body, 1, 0);
}

#[test]
fn a_run_of_float_math_stores_the_same_bits_with_every_rewrite() {
    let mut body = Vec::new();
    body.extend(vop3(V_MAX_F32, 5, v(1), v(2), 0));
    body.extend(vop3_mod(
        V_MIN_F32,
        6,
        v(5),
        v(3),
        0,
        0b001,
        0b010,
        0,
        false,
    ));
    body.extend(vop3(V_MED3_F32, 7, v(6), ZERO, ONE));
    body.extend(vop3(V_FMA_F32, 5, v(7), v(5), v(2)));
    body.extend(vop3(V_MAX3_F32, 0, v(7), v(5), ONE));
    agree(
        "a run of float math",
        &body,
        3,
        NONZERO | CLAMP,
    );
}

#[test]
#[ignore = "prints a table"]
fn cost_report() {
    let none_all = |body: &[u32]| {
        let (_, n) = built(0, body);
        let (_, a) = built(cost::ALL, body);
        (count(&n, "total"), count(&a, "total"))
    };
    let mut rows: Vec<(&str, Vec<u32>)> = Vec::new();
    let one = |op, a, b, c| vop3(op, 0, a, b, c).to_vec();
    rows.push(("v_add_f32 x, y", one(V_ADD_F32, v(1), v(2), 0)));
    rows.push(("v_mul_f32 x, y", one(V_MUL_F32, v(1), v(2), 0)));
    rows.push(("v_fma_f32 x, y, z", one(V_FMA_F32, v(1), v(2), v(3))));
    rows.push(("v_max_f32 x, y", one(V_MAX_F32, v(1), v(2), 0)));
    rows.push(("v_max_f32 x, 1.0", one(V_MAX_F32, v(1), ONE, 0)));
    rows.push(("v_max_f32 x, 0.0", one(V_MAX_F32, v(1), ZERO, 0)));
    rows.push(("v_max3_f32 x, y, z", one(V_MAX3_F32, v(1), v(2), v(3))));
    rows.push(("v_med3_f32 x, y, z", one(V_MED3_F32, v(1), v(2), v(3))));
    rows.push(("v_med3_f32 x, 0.0, 1.0", one(V_MED3_F32, v(1), ZERO, ONE)));
    let mut run = Vec::new();
    run.extend(vop3(V_MAX_F32, 5, v(1), v(2), 0));
    run.extend(vop3(V_MIN_F32, 0, v(5), v(3), 0));
    rows.push(("v_max_f32 then v_min_f32 of its result", run));
    let mut run = Vec::new();
    run.extend(vop3(V_MAX_F32, 5, v(1), v(2), 0));
    run.extend(vop3_mod(
        V_MIN_F32,
        6,
        v(5),
        v(3),
        0,
        0b001,
        0b010,
        0,
        false,
    ));
    run.extend(vop3(V_MED3_F32, 7, v(6), ZERO, ONE));
    run.extend(vop3(V_FMA_F32, 5, v(7), v(5), v(2)));
    run.extend(vop3(V_MAX3_F32, 0, v(7), v(5), ONE));
    rows.push(("a run of five", run));
    eprintln!(
        "{:<42} {:>8} {:>8}",
        "program (plus the program's own load and store)", "before", "after"
    );
    for (what, body) in rows {
        let (n, a) = none_all(&body);
        eprintln!("{what:<42} {n:>8} {a:>8}");
    }
}
