use super::{HwStage, Inst, Lower, Reg, RootType, Source, Term, V, Why, pred};
use crate::ShaderError;
use crate::emit::{HostShader, SLOT_FAULTS, SLOT_TABLES, UserData, sites};
use crate::gfx10::{Fields, NULL, Operand};
use std::cell::Cell;

pub const FIRST: u8 = 128;
pub const COUNT: u8 = 16;
const SIZE: u32 = 0x110;

pub fn index(slot: u8) -> Option<usize> {
    let k = slot.checked_sub(FIRST)?;
    (k < COUNT).then_some(usize::from(k))
}

pub fn size_index(u: &UserData) -> Option<usize> {
    let RootType::Other(kind) = u.root else {
        return None;
    };
    size_slot(kind)
}

pub fn size_slot(kind: u32) -> Option<usize> {
    let k = kind.checked_sub(SIZE)?;
    (k < u32::from(COUNT)).then_some(k as usize)
}

pub fn footprint(end: u32) -> Option<u32> {
    (1..=65536).contains(&end).then(|| end.next_multiple_of(16))
}

fn uav_is_root_descriptor(slot: u8) -> bool {
    const SLOT_POOL: u8 = 254;
    slot == SLOT_FAULTS
        || slot == sites::SLOT_RT_COUNTS
        || (sites::SLOT_RTAS..sites::SLOT_RTAS + sites::RTAS_VIEWS).contains(&slot)
        || slot == SLOT_POOL
}

pub fn dwords(s: &HostShader) -> u32 {
    let mut n = super::promote::bundle_cost(s) + s.user_data_dwords() + 2 * s.root_cbvs.len() as u32;
    n += s.user_data.iter().filter_map(super::promote::sampler_range).count() as u32;
    for &slot in &s.root_srvs {
        n += if slot == SLOT_TABLES || super::promote::register(slot) || (176..224).contains(&slot) { 1 } else { 2 };
    }
    for &slot in &s.root_uavs {
        n += if uav_is_root_descriptor(slot) { 2 } else { 1 };
    }
    n
}

thread_local! {
    static LIMIT: Cell<u8> = const { Cell::new(0) };
}

pub(crate) fn with_limit<R>(limit: u8, f: impl FnOnce() -> R) -> R {
    struct Restore(u8);
    impl Drop for Restore {
        fn drop(&mut self) {
            LIMIT.set(self.0);
        }
    }
    let _restore = Restore(LIMIT.replace(limit.min(COUNT)));
    f()
}

pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let mut limit = COUNT;
    loop {
        let s = with_limit(limit, || crate::emit::translate(container))?;
        let used = s
            .root_srvs
            .iter()
            .filter(|&&slot| index(slot).is_some())
            .count() as u8;
        let budget = if s.stage == HwStage::Cs { 64 } else { 32 };
        let excess = dwords(&s).saturating_sub(budget);
        if used == 0 || excess == 0 {
            return Ok(s);
        }
        limit = used.saturating_sub(excess.div_ceil(2).min(u32::from(used)) as u8);
    }
}

impl Lower<'_> {
    pub(super) fn root_constant_load(
        &mut self,
        inst: &Inst,
        src: &Source,
        code: u8,
        base: u32,
        count: u32,
    ) -> Result<bool, Why> {
        let limit = LIMIT.get();
        if limit == 0 || !base.is_multiple_of(4) {
            return Ok(false);
        }
        let Source::Loaded { load, first } = src else {
            return Ok(false);
        };
        let Some((slot, dword)) = self.table_place(src) else {
            return Ok(false);
        };
        if self.x.res.waterfall.loads.contains(load) || !dword.is_multiple_of(8) {
            return Ok(false);
        }
        let descriptor = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Smem {
            base: Operand::Scalar { code: reg, .. },
            soffset: Operand::Scalar { code: NULL, .. },
            offset,
            ..
        } = &descriptor.fields
        else {
            return Ok(false);
        };
        let Some(value) = descriptor.read(Reg::S(*reg)) else {
            return Ok(false);
        };
        if self.params.get(&value) != Some(&(self.scalar[load].param, 0))
            || u32::try_from(*offset)
                .ok()
                .and_then(|b| b.checked_add(4 * u32::from(*first)))
                != dword.checked_mul(4)
        {
            return Ok(false);
        }
        let Some(end) = base
            .checked_add(4 * count)
            .filter(|&n| footprint(n).is_some())
        else {
            return Ok(false);
        };
        let mut next = 0;
        for u in self.user_reads.values() {
            if let Some(k) = size_index(u) {
                if (u.slot, u.dword) == (slot, dword) {
                    next = k as u8;
                    break;
                }
                next += 1;
            }
        }
        if next >= limit {
            return Ok(false);
        }
        self.i32_of(value)?;
        self.note_constants(src, Some(end));
        let bytes = self.host_word(RootType::Other(SIZE + u32::from(next)), slot, dword);
        let need = self.s.m.i32(footprint(end).unwrap());
        let fits = self.s.m.cmp(self.cur, pred::IUGE, bytes, need);
        let direct = self.s.m.new_block();
        let table = self.s.m.new_block();
        let join = self.s.m.new_block();
        self.s
            .m
            .terminate(self.cur, Term::CondBr(fits, direct, table));

        self.cur = direct;
        let h = self.s.root_srv_handle(FIRST + next);
        let zero = self.s.m.i32(0);
        let fast = self.fixed_dwords(h, zero, base, count);
        self.s.m.terminate(direct, Term::Br(join));

        self.cur = table;
        let (h, at) = self
            .table_constants(src)?
            .ok_or("missing table for fixed constants")?;
        let slow = self.fixed_dwords(h, at, base, count);
        self.s.m.terminate(table, Term::Br(join));
        self.cur = join;
        for (k, (a, b)) in fast.into_iter().zip(slow).enumerate() {
            let phi = self.s.m.phi(join, self.s.t.i32);
            self.s.m.set_phi(phi, vec![(a, direct), (b, table)]);
            self.write(inst, Reg::S(code + k as u8), phi, None);
        }
        Ok(true)
    }

    fn fixed_dwords(&mut self, h: V, at: V, base: u32, count: u32) -> Vec<V> {
        let mut words = Vec::with_capacity(count as usize);
        let mut row = None;
        for k in 0..count {
            let byte = base + 4 * k;
            if k == 0 || byte.is_multiple_of(16) {
                row = Some(self.constants_row(h, at, byte / 16));
            }
            let x = self.s.m.extract(self.cur, row.unwrap(), byte / 4 % 4);
            words.push(self.as_int(x));
        }
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::HwStage;

    fn shader(user_data: &[UserData], cbvs: &[u8], srvs: &[u8], uavs: &[u8]) -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: user_data.to_vec(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: cbvs.to_vec(),
            root_srvs: srvs.to_vec(),
            root_uavs: uavs.to_vec(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    fn user(index: u32) -> UserData {
        UserData { index, slot: 0, root: RootType::Constants, dword: index }
    }

    #[test]
    fn dwords_counts_root_parameters_as_the_host_root_signature_does() {
        assert_eq!(dwords(&shader(&[], &[], &[], &[])), 0);
        assert_eq!(dwords(&shader(&[user(5)], &[], &[], &[])), 8);
        assert_eq!(dwords(&shader(&[], &[0, 1], &[], &[])), 4);
        assert_eq!(dwords(&shader(&[], &[], &[SLOT_TABLES], &[])), 1);
        assert_eq!(dwords(&shader(&[], &[], &[SLOT_TABLES, 0, 254], &[])), 1 + 2 + 2);
        assert_eq!(dwords(&shader(&[], &[], &[], &[0, 127, 255])), 3);
        let direct = [
            sites::SLOT_RTAS,
            sites::SLOT_RTAS + 1,
            sites::SLOT_RTAS + 2,
            sites::SLOT_RTAS + 3,
            sites::SLOT_RT_COUNTS,
            SLOT_FAULTS,
            254,
        ];
        assert_eq!(dwords(&shader(&[], &[], &[], &direct)), 2 * direct.len() as u32);
        assert_eq!(
            dwords(&shader(&[user(5)], &[0, 1], &[SLOT_TABLES, 0], &[3, sites::SLOT_RT_COUNTS])),
            8 + 4 + 1 + 2 + 1 + 2
        );
    }
}
