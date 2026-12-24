use super::*;
use crate::gfx10::Valu;

const SAMPLES: [(u64, usize, u8); 8] = [
    (0xd4f7_cbbb_f181_e452, 0x4908, 1),
    (0xd4f7_cbbb_f181_e452, 0x4f54, 1),
    (0xd4f7_cbbb_f181_e452, 0x55a4, 1),
    (0xd4f7_cbbb_f181_e452, 0x5bc0, 1),
    (0xd4f7_cbbb_f181_e452, 0x4824, 2),
    (0xd4f7_cbbb_f181_e452, 0x4e7c, 2),
    (0xd4f7_cbbb_f181_e452, 0x54cc, 2),
    (0xd4f7_cbbb_f181_e452, 0x5b08, 2),
];

const DEPTH: u32 = 6;

fn setting() -> u8 {
    static SET: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LEILA_BRANCH_GRADIENTS").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

fn listed(hash: u64, offset: usize, setting: u8) -> bool {
    SAMPLES.iter().any(|&(h, o, least)| h == hash && o == offset && least <= setting)
}

pub(in crate::emit) fn keyed(digest: [u8; 32], hash: u64) -> [u8; 32] {
    moved(digest, hash, setting())
}

fn moved(digest: [u8; 32], hash: u64, setting: u8) -> [u8; 32] {
    if setting == 0 || !SAMPLES.iter().any(|s| s.0 == hash) {
        return digest;
    }
    let mut h = blake3::Hasher::new();
    h.update(&digest);
    crate::identity::BRANCH_GRADIENTS.feed(&mut h);
    h.update(&[setting]);
    *h.finalize().as_bytes()
}

#[cfg(test)]
thread_local! {
    static TEST_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn taken(offset: usize) -> bool {
    #[cfg(test)]
    if TEST_ALL.get() {
        return true;
    }
    listed(super::super::by_hash::current_hash(), offset, setting())
}

fn plain<'i>(inst: &'i Inst, names: &[&str]) -> Option<&'i Valu> {
    match &inst.fields {
        Fields::Valu(v)
            if names.contains(&inst.name())
                && v.neg == 0
                && v.abs == 0
                && v.omod == 0
                && !v.clamp
                && v.sdwa.is_none()
                && v.dpp.is_none() =>
        {
            Some(v)
        }
        _ => None,
    }
}

impl Lower<'_> {
    pub(super) fn branch_gradients(&mut self, inst: &Inst, regs: Option<&[u8]>) -> Result<Option<[V; 6]>, Why> {
        let Some(&[u, v]) = regs else { return Ok(None) };
        if !self.s.pixel || !taken(inst.machine.offset) || self.quad_together(self.cur_ir) {
            return Ok(None);
        }
        let mut g = [self.s.m.undef(self.s.t.f32); 6];
        for (k, r) in [u, v].into_iter().enumerate() {
            let x = inst.read(Reg::V(r)).ok_or("an image address")?;
            let Some([dx, dy]) = self.gradient(x, DEPTH)? else {
                return Ok(None);
            };
            (g[k], g[3 + k]) = (dx, dy);
        }
        Ok(Some(g))
    }

    fn quad_together(&mut self, b: usize) -> bool {
        let whole = self.quad_whole.get_or_insert_with(|| quad_blocks(self.x.st));
        whole.as_ref().is_some_and(|w| w.get(b).copied().unwrap_or(false))
    }

    fn maker(&self, v: Value) -> Option<&'_ Inst> {
        let &b = self.def_block.get(&v)?;
        self.x.p.blocks[b].insts.iter().find(|i| i.writes.iter().any(|w| w.1 == v))
    }

    fn gradient(&mut self, v: Value, depth: u32) -> Result<Option<[V; 2]>, Why> {
        if let Some(&d) = self.def_block.get(&v)
            && self.quad_together(d)
        {
            let (Some(at), Some(&Val::I32(x))) = (self.tail[d], self.vals.get(&v)) else {
                return Ok(None);
            };
            let f32t = self.s.t.f32;
            let x = self.s.m.cast(at, Cast::Bitcast, x, f32t);
            return Ok(Some([83, 84].map(|op| self.s.op(at, "unary.f32", Attr::ReadNone, f32t, op, &[x]))));
        }
        if depth == 0 {
            return Ok(None);
        }
        let Some(inst) = self.maker(v).cloned() else {
            return Ok(None);
        };
        let of = |op: &Operand| match *op {
            Operand::Vector { reg, dwords: 1 } => inst.read(Reg::V(reg)),
            _ => None,
        };
        if let Some(valu) = plain(&inst, &["v_cndmask_b32"]) {
            let mask = match valu.src.get(2) {
                Some(&Operand::Scalar { code, .. }) => inst.read(Reg::S(code)),
                _ => None,
            };
            let mask = mask.and_then(|m| self.x.st.masks.get(&m).copied());
            let (Some(mask), Some(a), Some(b)) = (mask, of(&valu.src[0]), of(&valu.src[1])) else {
                return Ok(None);
            };
            let (Some(a), Some(b)) = (self.gradient(a, depth - 1)?, self.gradient(b, depth - 1)?) else {
                return Ok(None);
            };
            let c = self.cur;
            let mask = self.boolean(mask, c)?;
            return Ok(Some([0, 1].map(|k| self.s.m.select(c, mask, b[k], a[k]))));
        }
        if let Some(valu) = plain(&inst, &["v_mul_legacy_f32", "v_mul_f32"]) {
            for (by, x) in [(0, 1), (1, 0)] {
                let Some(x) = of(&valu.src[x]) else { continue };
                if !self.scalar_made(&inst, &valu.src[by], depth - 1) {
                    continue;
                }
                let Some(d) = self.gradient(x, depth - 1)? else { continue };
                let by = self.modified_src_bits(&inst, by)?;
                let (c, by) = (self.cur, self.as_float(by));
                return Ok(Some(d.map(|d| self.s.m.bin(c, Bin::Mul, d, by))));
            }
        }
        Ok(None)
    }

    fn scalar_made(&self, inst: &Inst, op: &Operand, depth: u32) -> bool {
        match *op {
            Operand::Scalar { code, .. } => {
                inst.read(Reg::S(code)).is_some_and(|v| !self.x.st.masks.contains_key(&v))
            }
            Operand::Literal(_) | Operand::Const(128..=208 | 240..=248) => true,
            Operand::Vector { reg, dwords: 1 } if depth > 0 => {
                let Some(from) = inst.read(Reg::V(reg)).and_then(|v| self.maker(v)) else {
                    return false;
                };
                const MADE_BY: [&str; 5] = ["v_mul_legacy_f32", "v_mul_f32", "v_fmac_f32", "v_sqrt_f32", "v_mov_b32"];
                let Some(valu) = plain(from, &MADE_BY) else {
                    return false;
                };
                valu.src.iter().all(|s| self.scalar_made(from, s, depth - 1))
                    && (from.name() != "v_fmac_f32"
                        || valu.dst.as_ref().is_some_and(|d| self.scalar_made(from, d, depth - 1)))
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};

    const fn pick(dst: u32, a: u32, b: u32) -> [u32; 2] {
        [0xD501_0000 | dst, 20 << 18 | (256 + b) << 9 | 256 + a]
    }
    const fn vop2(op: u32, dst: u32, src0: u32, b: u32) -> u32 {
        op << 25 | dst << 17 | b << 9 | src0
    }
    const ADD: u32 = 3;
    const MUL_LEGACY: u32 = 7;
    const V: u32 = 256;

    fn listing(make: &[u32], branch: bool, all: bool) -> String {
        let table = |user_data, slot| RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data,
            slot,
        };
        let range = |kind, dwords, user_data, slot| UsedResource {
            kind,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords,
            user_data,
            slot,
        };
        let head = [
            0xBE84_0300,
            0xBE85_0380,
            0xBE86_0301,
            0xBE87_0380,
            0xF40C_0202, 0xFA00_0000,
            0xF408_0403, 0xFA00_0000,
            0xD765_0000, 0x0001_00C1,
            0x7E02_0C00 | V,
            vop2(ADD, 2, 242, 1),
            vop2(ADD, 3, 242, 2),
            vop2(ADD, 4, 242, 3),
            0xD401_0014, 242 << 9 | V + 1,
            vop2(0x1B, 5, 129, 0),
            0x7E10_0280,
            0xBE82_037E,
        ];
        let sample = [0xF080_0108, 0x0082_0806];
        let mut words = head.to_vec();
        if branch {
            words.extend([0x7DAA_0A80, 0xBF88_0000 | (make.len() + sample.len()) as u32]);
        }
        words.extend(make);
        words.extend(sample);
        words.extend([
            0xBEFE_0302,
            0xF800_180F, 0x0808_0808,
            0xBF81_0000,
        ]);
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 10,
            layout: vec![table(0, 0), table(1, 1)],
            used: vec![range(ResourceType::Srv, 8, 0, 0), range(ResourceType::Sampler, 4, 1, 1)],
            io: StageIo::Ps {
                inputs: Vec::new(),
                input_addr: 0,
                db_shader_control: 0,
                cb_shader_mask: 0xf,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = crate::ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = crate::structure::structure(&p).expect("structure");
        let res = crate::resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let stage_io = crate::io::raise(&p, &native).expect("io::raise");
        let target = SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        };
        let was = TEST_ALL.replace(all);
        let lowered = lower(&Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: vec![target],
            prims: Vec::new(),
            mesh_stride: 0,
        });
        TEST_ALL.set(was);
        lowered.expect("lower");
        super::super::super::shader::LISTING.with(|l| l.take())
    }

    const SAMPLE: &str = "[Int(60), ";
    const SAMPLE_GRAD: &str = "[Int(63), ";
    const DERIVATIVES: [&str; 2] = ["[Int(83), ", "[Int(84), "];

    fn entry(l: &str) -> &str {
        l.split("block ").nth(1).expect("an entry block")
    }

    fn picked() -> Vec<u32> {
        [pick(6, 1, 3), pick(7, 2, 4)].concat()
    }

    #[test]
    fn a_sample_in_a_branch_takes_the_gradients_of_the_pair_it_picks_from_above() {
        let l = listing(&picked(), true, true);
        assert!(l.contains(SAMPLE_GRAD) && !l.contains(SAMPLE), "{l}");
        for d in DERIVATIVES {
            assert_eq!(entry(&l).matches(d).count(), 4, "{l}");
            assert_eq!(l.matches(d).count(), 4, "{l}");
        }
        assert!(!entry(&l).contains(SAMPLE_GRAD), "the sample stays in its branch: {l}");
    }

    #[test]
    fn coordinates_scaled_by_the_draws_numbers_scale_the_gradients() {
        let mut make = picked();
        make.extend([0x7E12_0200, vop2(MUL_LEGACY, 6, 1, 6), vop2(MUL_LEGACY, 6, V + 6, 9)]);
        let l = listing(&make, true, true);
        assert!(l.contains(SAMPLE_GRAD), "{l}");
        assert_eq!(l.matches(DERIVATIVES[0]).count(), 4, "{l}");
        let mut make = picked();
        make.push(vop2(MUL_LEGACY, 6, V + 6, 1));
        let l = listing(&make, true, true);
        assert!(l.contains(SAMPLE) && !l.contains(SAMPLE_GRAD), "{l}");
    }

    #[test]
    fn other_samples_stay_implicit() {
        let added = [vop2(ADD, 6, 242, 1), vop2(ADD, 7, 242, 2)];
        for l in [listing(&picked(), false, true), listing(&added, true, true), listing(&picked(), true, false)] {
            assert!(l.contains(SAMPLE) && !l.contains(SAMPLE_GRAD), "{l}");
        }
    }

    #[test]
    fn only_the_listed_samples_and_programs_change() {
        for (hash, offset, least) in SAMPLES {
            assert!(listed(hash, offset, least) && listed(hash, offset, 2));
            assert!(!listed(hash, offset, least - 1));
            assert!(!listed(hash ^ 1, offset, 2) && !listed(hash, offset + 4, 2));
            assert_eq!(moved([7; 32], hash, 0), [7; 32]);
            assert_eq!(moved([7; 32], hash ^ 1, 2), [7; 32]);
            assert_ne!(moved([7; 32], hash, 1), [7; 32]);
            assert_ne!(moved([7; 32], hash, 1), moved([7; 32], hash, 2));
        }
    }
}
