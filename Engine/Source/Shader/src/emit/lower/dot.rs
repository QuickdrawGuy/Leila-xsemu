use super::super::bitcode::{Bin, Cast, V};
use super::{Lower, Why};
use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Reg};

impl<'a> Lower<'a> {
    pub(super) fn dot4_i8(&mut self, inst: &Inst) -> Result<V, Why> {
        let Fields::Valu(v) = &inst.fields else {
            unreachable!()
        };
        if v.clamp || v.neg != 0 || v.neg_hi != 0 {
            return Err("modifiers on an integer dot product");
        }
        let c = self.cur;
        let (a, b, acc) = if inst.name() == "v_dot4_i32_i8" {
            let mut ab = [None; 2];
            for (k, x) in ab.iter_mut().enumerate() {
                let lo = self.packed_src(inst, k, false, false)?;
                let hi = self.packed_src(inst, k, true, false)?;
                let k16 = self.s.m.i32(16);
                let hi = self.s.m.bin(c, Bin::Shl, hi, k16);
                *x = Some(self.s.m.bin(c, Bin::Or, lo, hi));
            }
            let [Some(a), Some(b)] = ab else {
                unreachable!()
            };
            (a, b, self.src(inst, 2)?)
        } else {
            let Some(Operand::Vector { reg, .. }) = v.dst else {
                return Err("an accumulator");
            };
            let acc = inst.read(Reg::V(reg)).ok_or("an accumulator")?;
            let acc = self.i32_of(acc)?;
            (self.src(inst, 0)?, self.src(inst, 1)?, acc)
        };
        let k24 = self.s.m.i32(24);
        let f32t = self.s.t.f32;
        let mut sum: Option<V> = None;
        for i in 0..4u32 {
            let byte = |l: &mut Self, x: V| {
                let up = l.s.m.i32(24 - 8 * i);
                let t = l.s.m.bin(c, Bin::Shl, x, up);
                let s = l.s.m.bin(c, Bin::AShr, t, k24);
                l.s.m.cast(c, Cast::SiToFp, s, f32t)
            };
            let (x, y) = (byte(self, a), byte(self, b));
            sum = Some(match sum {
                None => self.s.m.bin(c, Bin::Mul, x, y),
                Some(s) => self.fmad(x, y, s),
            });
        }
        let sum = self
            .s
            .m
            .cast(c, Cast::FpToSi, sum.expect("four products"), self.s.t.i32);
        Ok(self.s.m.bin(c, Bin::Add, acc, sum))
    }
}
