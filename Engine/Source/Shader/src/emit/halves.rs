use std::collections::{BTreeSet, HashSet};
use std::hash::BuildHasherDefault;

use super::super::bitcode::FxHasher;
use super::{Fields, Inst, Lower, Operand, Readers, Reg, Role, RootType, Source};
use crate::ir::{Program, Value};

type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

pub(super) fn read_only_as_halves_with(p: &Program, readers: &Readers, value: Value) -> bool {
    let mut used = false;
    let mut seen: FxHashSet<Value> = FxHashSet::default();
    seen.insert(value);
    let mut todo = vec![value];
    while let Some(value) = todo.pop() {
        if let Some(phis) = readers.phis.get(&value) {
            for &phi_val in phis {
                if seen.insert(phi_val) {
                    todo.push(phi_val);
                }
            }
        }
        if let Some(sites) = readers.insts.get(&value) {
            let mut prev = None;
            for &(b, idx) in sites {
                if prev == Some((b, idx)) {
                    continue;
                }
                prev = Some((b, idx));
                let i = &p.blocks[b].insts[idx];
                let operands = crate::ir::operand_reads(p, i);
                if !i.reads.iter().any(|r| r.1 == value && operands.contains(&r.0)) {
                    continue;
                }
                used = true;
                let Fields::Valu(v) = &i.fields else {
                    return false;
                };
                match i.name() {
                    "v_cvt_f32_f16" => {}
                    "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                        let whole = v.src.iter().enumerate().any(|(k, op)| {
                            matches!(*op, Operand::Vector { reg, .. }
                                if i.reads.iter().any(|r| r.1 == value && r.0 == Reg::V(reg) && operands.contains(&r.0)))
                                && v.opsel_hi >> k & 1 == 0
                        });
                        if whole {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
    }
    used
}

impl<'a> Lower<'a> {
    pub(super) fn table_place(&self, src: &Source) -> Option<(u8, u32)> {
        let Source::Loaded { load, first } = src else {
            return None;
        };
        let a = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(a.param)?;
        (rp.root == RootType::Table && a.dynamic.is_none())
            .then(|| (rp.slot, a.offset / 4 + u32::from(*first)))
    }

    pub(super) fn read_only_as_halves(&self, value: Value) -> bool {
        read_only_as_halves_with(self.x.p, self.readers, value)
    }

    pub(super) fn format_load_read_as_halves(&self, inst: &Inst) -> bool {
        let Fields::Buffer {
            data: Some(Operand::Vector { reg, .. }),
            ..
        } = inst.fields
        else {
            return false;
        };
        let count = match inst.name().strip_prefix("buffer_load_format_") {
            Some("x") => 1,
            Some("xy") => 2,
            Some("xyz") => 3,
            Some("xyzw") => 4,
            _ => return false,
        };
        (0..count).all(|k| {
            inst.write(Reg::V(reg + k))
                .is_some_and(|v| self.read_only_as_halves(v))
        })
    }

    pub(super) fn moves_halves(&self, inst: &Inst) -> bool {
        let name = inst.name();
        (name.starts_with("buffer_") && name.contains("_format_d16_"))
            || self.format_load_read_as_halves(inst)
    }

    pub(super) fn places_read_as_halves(&self) -> BTreeSet<(u8, u32)> {
        let mut halves = BTreeSet::new();
        let mut other = BTreeSet::new();
        let mut picked: FxHashSet<u8> = FxHashSet::default();
        for d in &self.x.res.descriptors {
            if d.role == Role::Sampler {
                continue;
            }
            let inst = self
                .x
                .p
                .blocks
                .get(d.site.0)
                .and_then(|b| b.insts.get(d.site.1));
            let half =
                matches!(d.source, Source::Loaded { .. }) && inst.is_some_and(|i| self.moves_halves(i));
            for leaf in d.source.leaves() {
                let Source::Loaded { load, .. } = leaf else {
                    continue;
                };
                let Some(a) = self.scalar.get(load) else {
                    continue;
                };
                if a.dynamic.is_some() {
                    if let Some(rp) = self.x.native.layout.get(a.param)
                        && rp.root == RootType::Table
                    {
                        picked.insert(rp.slot);
                    }
                } else if let Some(place) = self.table_place(leaf) {
                    if half {
                        halves.insert(place);
                    } else {
                        other.insert(place);
                    }
                }
            }
        }
        halves.retain(|p| !other.contains(p) && !picked.contains(&p.0));
        halves
    }

    pub(super) fn half_place(&self, src: &Source, inst: &Inst) -> Option<(u8, u32)> {
        let place = self.table_place(src)?;
        if !self.halves_only.contains(&place) {
            return None;
        }
        debug_assert!(self.moves_halves(inst), "a place kept as halves is moved as halves by its access");
        Some(place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::computed_with_readers;

    fn old_read_only_as_halves(p: &Program, value: Value) -> bool {
        let (mut used, mut seen, mut todo) = (false, HashSet::from([value]), vec![value]);
        while let Some(value) = todo.pop() {
            for b in &p.blocks {
                for phi in b.phis.iter().filter(|phi| phi.args.contains(&value)) {
                    if seen.insert(phi.value) { todo.push(phi.value); }
                }
                for i in &b.insts {
                    if !i.reads.iter().any(|r| r.1 == value) { continue; }
                    let ops = crate::ir::operand_reads(p, i);
                    let regs: Vec<Reg> = i.reads.iter().filter(|r| r.1 == value && ops.contains(&r.0)).map(|r| r.0).collect();
                    if regs.is_empty() { continue; }
                    used = true;
                    let Fields::Valu(v) = &i.fields else { return false };
                    match i.name() {
                        "v_cvt_f32_f16" => {}
                        "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                            if v.src.iter().enumerate().any(|(k, op)| {
                                matches!(*op, Operand::Vector { reg, .. } if regs.contains(&Reg::V(reg))) && v.opsel_hi >> k & 1 == 0
                            }) { return false; }
                        }
                        _ => return false,
                    }
                }
            }
        }
        used
    }

    fn old_computed_with(p: &Program, v: Value, depth: u32) -> bool {
        p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
            if !i.reads.iter().any(|r| r.1 == v) { return false; }
            let name = i.name();
            let moves = matches!(name, "s_mov_b32" | "s_mov_b64" | "v_mov_b32" | "v_readfirstlane_b32" | "v_readlane_b32" | "v_writelane_b32" | "v_cndmask_b32");
            match &i.fields {
                Fields::Sop { .. } | Fields::Valu(_) if moves => depth > 0 && i.writes.iter().any(|w| old_computed_with(p, w.1, depth - 1)),
                Fields::Sop { .. } | Fields::Valu(_) => !(name.starts_with("v_cmp") || name.starts_with("s_cmp")),
                _ => false,
            }
        })
    }

    fn synthetic_program(groups: usize) -> Program {
        let mut words = Vec::with_capacity(groups * 6 + 1);
        for g in 0..groups {
            let r = ((g * 3) % 28) as u32;
            let vr = 256 + r;
            words.push((0x3F << 25) | (r << 17) | (0x01 << 9));
            words.push((0x3F << 25) | ((r + 1) << 17) | (0x0B << 9) | vr);
            words.push((0x3F << 25) | (r << 17) | (0x01 << 9) | 1);
            words.push((0x03 << 25) | ((r + 2) << 17) | (r << 9) | vr);
            words.push((0x3F << 25) | (r << 17) | (0x01 << 9) | 2);
            words.push((0x3E << 25) | (0x82 << 17) | (r << 9) | vr);
        }
        words.push(0xBF81_0000);
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        crate::ir::build(&code, false, 64).expect("build synthetic IR")
    }

    #[test]
    fn readers_indexed_halves_and_computed_with_match_full_scan() {
        let p = synthetic_program(24);
        let readers = Readers::from_program(&p);
        let (mut ht, mut hf, mut ct, mut cf) = (false, false, false, false);
        for inst in p.blocks.iter().flat_map(|b| &b.insts) {
            for &(_, v) in &inst.writes {
                let (oh, nh) = (old_read_only_as_halves(&p, v), read_only_as_halves_with(&p, &readers, v));
                assert_eq!(nh, oh);
                ht |= nh; hf |= !nh;
                let (oc, nc) = (old_computed_with(&p, v, 6), computed_with_readers(&p, &readers, v, 6));
                assert_eq!(nc, oc);
                ct |= nc; cf |= !nc;
            }
        }
        assert!(ht && hf && ct && cf);
    }

    #[test]
    #[ignore = "benchmark"]
    fn benchmark_readers_indexed_halves_and_computed_with() {
        use std::time::Instant;
        let p = synthetic_program(340);
        let readers = Readers::from_program(&p);
        let vals: Vec<Value> = p.blocks[0].insts.iter().filter_map(|i| i.writes.first().map(|w| w.1)).take(256).collect();
        let (t0, mut c0) = (Instant::now(), 0usize);
        for &v in &vals { c0 += usize::from(old_read_only_as_halves(&p, v)); }
        let old_h = t0.elapsed();
        let (t1, mut c1) = (Instant::now(), 0usize);
        for &v in &vals { c1 += usize::from(read_only_as_halves_with(&p, &readers, v)); }
        let new_h = t1.elapsed();
        assert_eq!(c0, c1);
        let (t2, mut d0) = (Instant::now(), 0usize);
        for &v in &vals { d0 += usize::from(old_computed_with(&p, v, 6)); }
        let old_c = t2.elapsed();
        let (t3, mut d1) = (Instant::now(), 0usize);
        for &v in &vals { d1 += usize::from(computed_with_readers(&p, &readers, v, 6)); }
        let new_c = t3.elapsed();
        assert_eq!(d0, d1);
        eprintln!(
            "read_only_as_halves (2040 insts x {}): old={:.2} ms -> new={:.2} ms ({:.1}x)\n\
             computed_with d=6 (2040 insts x {}): old={:.2} ms -> new={:.2} ms ({:.1}x)",
            vals.len(), old_h.as_secs_f64() * 1e3, new_h.as_secs_f64() * 1e3, old_h.as_secs_f64() / new_h.as_secs_f64(),
            vals.len(), old_c.as_secs_f64() * 1e3, new_c.as_secs_f64() * 1e3, old_c.as_secs_f64() / new_c.as_secs_f64(),
        );
    }
}
