use super::bitcode::FxHashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, Inst, Program, Reg, Value};

const FOLLOWED: u32 = 1 << 20;

#[derive(Clone, Copy, Debug)]
enum Rel {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

fn holds(rel: Rel, signed: bool, a: u32, b: u32) -> bool {
    let order = if signed { (a as i32).cmp(&(b as i32)) } else { a.cmp(&b) };
    match rel {
        Rel::Eq => order.is_eq(),
        Rel::Ne => order.is_ne(),
        Rel::Gt => order.is_gt(),
        Rel::Ge => order.is_ge(),
        Rel::Lt => order.is_lt(),
        Rel::Le => order.is_le(),
    }
}

fn complement(mut set: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    set.sort_unstable();
    let mut out = Vec::new();
    let mut next = 0u64;
    for (lo, hi) in set {
        if hi < lo {
            continue;
        }
        let (lo, hi) = (u64::from(lo), u64::from(hi));
        if lo > next {
            out.push((next as u32, (lo - 1) as u32));
        }
        next = next.max(hi + 1);
    }
    if next <= u64::from(u32::MAX) {
        out.push((next as u32, u32::MAX));
    }
    out
}

fn signed_intervals(lo: i64, hi: i64) -> Vec<(u32, u32)> {
    let (min, max) = (i64::from(i32::MIN), i64::from(i32::MAX));
    let (lo, hi) = (lo.max(min), hi.min(max));
    if lo > hi {
        return Vec::new();
    }
    let mut out = Vec::new();
    if lo < 0 {
        let h = hi.min(-1);
        out.push(((lo + (1i64 << 32)) as u32, (h + (1i64 << 32)) as u32));
    }
    if hi >= 0 {
        let l = lo.max(0);
        out.push((l as u32, hi as u32));
    }
    out
}

fn holds_intervals(rel: Rel, signed: bool, k: u32) -> Vec<(u32, u32)> {
    match rel {
        Rel::Eq => vec![(k, k)],
        Rel::Ne => complement(vec![(k, k)]),
        _ if signed => {
            let ks = i64::from(k as i32);
            let (lo, hi) = match rel {
                Rel::Gt => (ks + 1, i64::from(i32::MAX)),
                Rel::Ge => (ks, i64::from(i32::MAX)),
                Rel::Lt => (i64::from(i32::MIN), ks - 1),
                Rel::Le => (i64::from(i32::MIN), ks),
                Rel::Eq | Rel::Ne => unreachable!(),
            };
            signed_intervals(lo, hi)
        }
        _ => match rel {
            Rel::Gt => (k < u32::MAX).then(|| (k + 1, u32::MAX)).into_iter().collect(),
            Rel::Ge => vec![(k, u32::MAX)],
            Rel::Lt => (k > 0).then(|| (0, k - 1)).into_iter().collect(),
            Rel::Le => vec![(0, k)],
            Rel::Eq | Rel::Ne => unreachable!(),
        },
    }
}

fn exit_intervals(rel: Rel, signed: bool, k: u32, stays: bool) -> Vec<(u32, u32)> {
    let holds = holds_intervals(rel, signed, k);
    let set = if stays { complement(holds) } else { holds };
    let mut set = set;
    set.sort_unstable();
    set
}

#[cfg(test)]
fn in_intervals(x: u32, set: &[(u32, u32)]) -> bool {
    set.iter().any(|&(lo, hi)| lo <= x && x <= hi)
}

fn floor_sum(mut n: u64, mut m: u64, mut a: u64, mut b: u64) -> u128 {
    let mut ans = 0u128;
    while n > 0 {
        if a >= m {
            ans += (n as u128) * (n as u128 - 1) / 2 * (a / m) as u128;
            a %= m;
        }
        if b >= m {
            ans += n as u128 * (b / m) as u128;
            b %= m;
        }
        let y_max = a as u128 * n as u128 + b as u128;
        if y_max < m as u128 {
            break;
        }
        n = (y_max / m as u128) as u64;
        b = (y_max % m as u128) as u64;
        std::mem::swap(&mut m, &mut a);
    }
    ans
}

fn count_lt(n: u64, step: u64, base: u64, x: u64) -> u128 {
    const M: u64 = 1 << 32;
    if x == 0 {
        return 0;
    }
    if x >= M {
        return u128::from(n);
    }
    u128::from(n) + floor_sum(n, M, step, base) - floor_sum(n, M, step, base + M - x)
}

fn count_in(n: u64, step: u32, base: u32, set: &[(u32, u32)]) -> u128 {
    let (step, base) = (u64::from(step), u64::from(base));
    let mut total = 0u128;
    for &(lo, hi) in set {
        let lo = u64::from(lo);
        let end = u64::from(hi) + 1;
        total += count_lt(n, step, base, end) - count_lt(n, step, base, lo);
    }
    total
}

fn first_exit(rel: Rel, signed: bool, k: u32, stays: bool, base: u32, step: u32, limit: u32) -> Option<u32> {
    const SIMULATED: u32 = 4096;
    let direct = limit.min(SIMULATED);
    let mut x = base;
    for n in 1..=direct {
        if holds(rel, signed, x, k) != stays {
            return Some(n);
        }
        x = x.wrapping_add(step);
    }
    if direct == limit {
        return None;
    }
    let set = exit_intervals(rel, signed, k, stays);
    if set.is_empty() {
        return None;
    }
    let before = count_in(u64::from(direct), step, base, &set);
    let total = count_in(u64::from(limit), step, base, &set);
    if total <= before {
        return None;
    }
    let (mut lo, mut hi) = (u64::from(direct) + 1, u64::from(limit));
    while lo < hi {
        let mid = (lo + hi) / 2;
        if count_in(mid, step, base, &set) > before {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo as u32)
}

fn immediate(op: Operand) -> Option<u32> {
    match op {
        Operand::Const(c @ 128..=208) => crate::resource::inline(c),
        Operand::Literal(n) => Some(n),
        _ => None,
    }
}

fn compare(inst: &Inst) -> Option<(Rel, bool, u32, Value)> {
    let name = inst.name();
    let (immediate_form, rest) = match name.strip_prefix("s_cmpk_") {
        Some(rest) => (true, rest),
        None => (false, name.strip_prefix("s_cmp_")?),
    };
    let (rel, ty) = rest.split_once('_')?;
    let signed = match ty {
        "i32" => true,
        "u32" => false,
        _ => return None,
    };
    let rel = match rel {
        "eq" => Rel::Eq,
        "lg" => Rel::Ne,
        "gt" => Rel::Gt,
        "ge" => Rel::Ge,
        "lt" => Rel::Lt,
        "le" => Rel::Le,
        _ => return None,
    };
    let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
    let k = match (immediate_form, src.as_slice(), imm) {
        (true, [Operand::Scalar { dwords: 1, .. }], Some(k)) => {
            if signed {
                *k as i16 as i32 as u32
            } else {
                u32::from(*k)
            }
        }
        (false, [Operand::Scalar { dwords: 1, .. }, k], _) => immediate(*k)?,
        _ => return None,
    };
    let [(Reg::S(_), v)] = inst.reads.as_slice() else { return None };
    Some((rel, signed, k, *v))
}

fn stepped(inst: &Inst) -> Option<(Value, u32)> {
    let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
    let [(Reg::S(_), from)] = inst.reads.as_slice() else { return None };
    let step = match (inst.name(), src.as_slice(), imm) {
        ("s_add_i32" | "s_add_u32", [Operand::Scalar { dwords: 1, .. }, k], _)
        | ("s_add_i32" | "s_add_u32", [k, Operand::Scalar { dwords: 1, .. }], _) => immediate(*k)?,
        ("s_sub_i32" | "s_sub_u32", [Operand::Scalar { dwords: 1, .. }, k], _) => immediate(*k)?.wrapping_neg(),
        ("s_addk_i32", [], Some(k)) => *k as i16 as i32 as u32,
        _ => return None,
    };
    (step != 0).then_some((*from, step))
}

pub(super) struct Counted<'a> {
    p: &'a Program,
    made: FxHashMap<Value, (usize, usize)>,
}

impl<'a> Counted<'a> {
    pub(super) fn new(p: &'a Program) -> Self {
        let mut made = FxHashMap::default();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    made.insert(v, (b, i));
                }
            }
        }
        Self { p, made }
    }

    fn inst(&self, v: Value) -> Option<&'a Inst> {
        let &(b, i) = self.made.get(&v)?;
        Some(&self.p.blocks[b].insts[i])
    }

    fn source(&self, mut v: Value) -> Value {
        for _ in 0..8 {
            let Some(inst) = self.inst(v) else { break };
            let Fields::Sop { src, .. } = &inst.fields else { break };
            let ("s_mov_b32", [Operand::Scalar { dwords: 1, .. }], [(Reg::S(_), from)]) =
                (inst.name(), src.as_slice(), inst.reads.as_slice())
            else {
                break;
            };
            v = *from;
        }
        v
    }

    fn plus(&self, v: Value) -> (Value, u32) {
        let (mut v, mut by) = (self.source(v), 0u32);
        for _ in 0..64 {
            let Some((from, step)) = self.inst(v).and_then(stepped) else { break };
            by = by.wrapping_add(step);
            v = self.source(from);
        }
        (v, by)
    }

    fn constant(&self, v: Value) -> Option<u32> {
        let inst = self.inst(self.source(v))?;
        let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
        match (inst.name(), src.as_slice(), imm) {
            ("s_mov_b32", [k], _) => immediate(*k),
            ("s_movk_i32", [], Some(k)) => Some(*k as i16 as i32 as u32),
            _ => None,
        }
    }

    pub(super) fn passes(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<u32> {
        let h = &self.p.blocks[header];
        let mut latches = h.preds.iter().enumerate().filter(|&(_, &q)| back(q));
        let (at, &latch) = latches.next()?;
        if latches.next().is_some() {
            return None;
        }
        let l = &self.p.blocks[latch];
        let Exit::Branch { taken, not_taken } = l.exit else { return None };
        if (taken == header) == (not_taken == header) {
            return None;
        }
        let branch = l.insts.last()?;
        let on = match branch.name() {
            "s_cbranch_scc1" => true,
            "s_cbranch_scc0" => false,
            _ => return None,
        };
        let stays = on == (taken == header);
        let scc = branch.reads.iter().find(|r| r.0 == Reg::Scc)?.1;
        let (rel, signed, k, tested) = compare(self.inst(scc)?)?;
        let (join, ahead) = self.plus(tested);
        let join = h.phis.iter().find(|f| f.value == join)?;
        if join.args.len() != h.preds.len() {
            return None;
        }
        let (mut start, mut step) = (None, 0);
        for (i, &arg) in join.args.iter().enumerate() {
            if i == at {
                let (from, by) = self.plus(arg);
                if from != join.value || by == 0 {
                    return None;
                }
                step = by;
            } else {
                let c = self.constant(arg)?;
                if start.is_some_and(|s| s != c) {
                    return None;
                }
                start = Some(c);
            }
        }
        let base = start?.wrapping_add(ahead);
        first_exit(rel, signed, k, stays, base, step, FOLLOWED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(base: u32, step: u32, rel: Rel, signed: bool, k: u32, stays: bool, limit: u32) -> Option<u32> {
        let mut c = base;
        for n in 1..=limit {
            if holds(rel, signed, c, k) != stays {
                return Some(n);
            }
            c = c.wrapping_add(step);
        }
        None
    }

    #[test]
    fn exit_intervals_match_the_relation_everywhere() {
        let rels = [Rel::Eq, Rel::Ne, Rel::Gt, Rel::Ge, Rel::Lt, Rel::Le];
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for &rel in &rels {
            for signed in [false, true] {
                for &k in &[0u32, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFE, 0xFFFF_FFFF, 12345] {
                    for stays in [false, true] {
                        let set = exit_intervals(rel, signed, k, stays);
                        let mut probes = vec![
                            0, 1, k.saturating_sub(1), k, k.saturating_add(1), 0x7FFF_FFFF, 0x8000_0000,
                            0xFFFF_FFFE, 0xFFFF_FFFF,
                        ];
                        probes.extend((0..256).map(|_| next() as u32));
                        for x in probes {
                            let want = holds(rel, signed, x, k) != stays;
                            assert_eq!(in_intervals(x, &set), want, "{rel:?} signed={signed} k={k:#x} stays={stays} x={x:#x}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn floor_sum_agrees_with_direct_sums() {
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..2000 {
            let n = (next() % 64) as u64;
            let m = 1 + (next() % 32);
            let a = next() % 64;
            let b = next() % 96;
            let want: u128 = (0..n).map(|t| (a * t + b) / m).map(u128::from).sum();
            assert_eq!(floor_sum(n, m, a, b), want, "n={n} m={m} a={a} b={b}");
        }
        let (m, a, b, n) = (1u64 << 32, 0xFFFF_FFFFu64, 0x8000_0000u64, 50u64);
        let want: u128 = (0..n).map(|t| ((a * t + b) / m) as u128).sum();
        assert_eq!(floor_sum(n, m, a, b), want);
    }

    #[test]
    fn closed_form_pass_count_matches_the_walk() {
        let rels = [Rel::Eq, Rel::Ne, Rel::Gt, Rel::Ge, Rel::Lt, Rel::Le];
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let steps = [1u32, 2, 3, 4, 7, 0x8000_0000, 0xFFFF_FFFF, 0xFFFF_0001];
        let limits = [1u32, 7, 63, 64, 65, 100, 260];
        for _ in 0..400 {
            let rel = rels[(next() % rels.len() as u64) as usize];
            let signed = next() & 1 != 0;
            let stays = next() & 1 != 0;
            let k = if next() & 1 != 0 { next() as u32 } else { [0, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF][(next() % 5) as usize] };
            let base = next() as u32;
            let step = if next() & 1 != 0 { steps[(next() % steps.len() as u64) as usize] } else { (next() as u32) | 1 };
            for &limit in &limits {
                assert_eq!(
                    first_exit(rel, signed, k, stays, base, step, limit),
                    reference(base, step, rel, signed, k, stays, limit),
                    "{rel:?} signed={signed} stays={stays} k={k:#x} base={base:#x} step={step:#x} limit={limit}",
                );
            }
        }
        for _ in 0..25 {
            let rel = rels[(next() % rels.len() as u64) as usize];
            let signed = next() & 1 != 0;
            let stays = next() & 1 != 0;
            let k = next() as u32;
            let base = next() as u32;
            let step = if next() & 1 != 0 { steps[(next() % steps.len() as u64) as usize] } else { (next() as u32) | 1 };
            for &limit in &[4097u32, 5000, 6000] {
                assert_eq!(
                    first_exit(rel, signed, k, stays, base, step, limit),
                    reference(base, step, rel, signed, k, stays, limit),
                    "analytic {rel:?} signed={signed} stays={stays} k={k:#x} base={base:#x} step={step:#x} limit={limit}",
                );
            }
        }
        assert_eq!(first_exit(Rel::Ne, false, 0, true, 0xFFFF_0000, 1, 100_000), Some(65_537));
        assert_eq!(first_exit(Rel::Gt, true, 0, false, 0xFFFF_FFC0, 1, 1000), Some(66));
        assert_eq!(first_exit(Rel::Eq, false, 131, false, 1, 2, 1000), Some(66));
        assert_eq!(first_exit(Rel::Eq, false, 100, false, 0, 1, 100), None);
        assert_eq!(first_exit(Rel::Ne, false, 0, false, 0, 0x8000_0000, 5), Some(2));
        for &limit in &[65u32, 66, 100, 65_536] {
            assert_eq!(first_exit(Rel::Ne, false, 0, true, 0xFFFF_0000, 1, limit), None);
        }
        for &limit in &[65_537u32, 100_000, 1_000_000] {
            assert_eq!(first_exit(Rel::Ne, false, 0, true, 0xFFFF_0000, 1, limit), Some(65_537));
        }
    }
}
