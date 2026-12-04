use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, lower, validator};
use crate::fold::{Asm, Src, int, sgpr, vgpr};
use crate::gfx10::{self, Encoding};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const VCC: u8 = 106;
const EXEC: u8 = 126;

fn op(e: Encoding, name: &str) -> u32 {
    u32::from(gfx10::opcode(e, name).unwrap_or_else(|| panic!("no opcode {name}")))
}

#[derive(Default)]
struct Code {
    a: Asm,
    labels: std::collections::HashMap<&'static str, usize>,
    jumps: Vec<(usize, &'static str)>,
}

impl Code {
    fn vop2(&mut self, name: &str, d: u8, s0: Src, s1: u8) {
        let (c, lit) = match s0 {
            Src::Code(c) => (u32::from(c), None),
            Src::Lit(l) => (255, Some(l)),
        };
        self.a.words.push(op(Encoding::Vop2, name) << 25 | u32::from(d) << 17 | u32::from(s1) << 9 | c);
        self.a.words.extend(lit);
    }

    fn vopc(&mut self, name: &str, s0: Src, s1: u8) {
        let Src::Code(c) = s0 else { panic!("literal") };
        self.a.words.push(0b011_1110 << 25 | op(Encoding::Vopc, name) << 17 | u32::from(s1) << 9 | u32::from(c));
    }

    fn store(&mut self, data: u8, addr: u8, offset: u32) {
        self.a.words.push(0x38 << 26 | op(Encoding::Mubuf, "buffer_store_dword") << 18 | 1 << 12 | offset);
        self.a.words.push(0x80 << 24 | 2 << 16 | u32::from(data) << 8 | u32::from(addr));
    }

    fn ds(&mut self, name: &str, dst: u8, addr: u8, data: u8) {
        self.a.words.push(0b11_0110 << 26 | op(Encoding::Ds, name) << 18);
        self.a.words.push(u32::from(dst) << 24 | u32::from(data) << 8 | u32::from(addr));
    }

    fn label(&mut self, name: &'static str) {
        self.labels.insert(name, self.a.words.len());
    }

    fn branch(&mut self, name: &str, to: &'static str) {
        self.jumps.push((self.a.words.len(), to));
        self.a.sopp(name, 0);
    }

    fn words(mut self) -> Vec<u32> {
        for (at, to) in self.jumps {
            let d = self.labels[to] as i64 - at as i64 - 1;
            self.a.words[at] |= u32::from(d as i16 as u16);
        }
        self.a.words
    }
}

fn native(body: &[u32], threads: u32, lds: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380,
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25,
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1 | lds.div_ceil(512) << 15,
            threads: [threads, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn folded(native: &NativeProgram) -> HostShader {
    let (f, _) = crate::fold::fold(native).unwrap_or_else(|(at, why)| panic!("fold at {at:#x}: {why}"));
    let p = crate::spill::build(&f).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &f.layout, f.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &f).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let lowered = lower::with_folded(|| {
        lower::lower(&lower::Parts {
            native: &f,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    assert_ne!(lowered.wave_size, Some(64), "a folded program needs no 64-lane waves");
    let shader = HostShader {
        ray_queries: Default::default(),
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    shader
}

fn folded_as_translated(native: &NativeProgram) -> HostShader {
    let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), parts: Vec::new() };
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let shader = super::folded(&c, native, false);
    lower::TEST_HOST_WAVE.set(was);
    shader.unwrap_or_else(|e| panic!("folded translation: {e}"))
}

fn run(shader: &HostShader, constants: &[u32], dwords: u32) -> Option<Vec<u32>> {
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(host) = Host::new(false) else {
        eprintln!("no SM 6.6 hardware device; not run");
        return None;
    };
    let (root, pso) = match host.compute_pipeline(shader) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("the hardware device does not take this program: {e}; not run");
            return None;
        }
    };
    let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
    for u in &shader.user_data {
        if u.root == RootType::Constants {
            ud[u.index as usize] = constants.get(u.dword as usize).copied().unwrap_or(0);
        }
    }
    let out = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![(0, Root::Constants(ud))],
                views: &[View::RawUav(dwords)],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap_or_else(|e| panic!("dispatch failed: {e}"));
    eprintln!("ran on the hardware device");
    Some(out[0].clone())
}

fn check(out: &[u32], lanes: usize, k: usize, want: impl Fn(usize, usize) -> u32, what: &[&str]) {
    for t in 0..lanes {
        for j in 0..k {
            assert_eq!(out[t * k + j], want(t, j), "lane {t}, {}", what[j]);
        }
    }
}

#[test]
fn compares_into_masks_are_the_consoles_64_lane_ballots() {
    let mut c = Code::default();
    c.vopc("v_cmp_gt_u32", sgpr(0), 0);
    c.a.sop1("s_mov_b64", 12, sgpr(VCC));
    c.a.sop1("s_bcnt1_i32_b64", 14, sgpr(VCC));
    c.a.vop3("v_cmp_lt_u32", 16, 0, &[sgpr(1), vgpr(0)]);
    c.a.sop2("s_and_b64", 18, sgpr(16), sgpr(12));
    c.a.sop1("s_ff1_i32_b64", 20, sgpr(18));
    c.a.vop3("v_cndmask_b32", 1, 0, &[int(0), int(1), sgpr(18)]);
    c.a.vop1("v_mov_b32", 3, int(7));
    c.vop2("v_cndmask_b32", 2, int(5), 3);
    c.vop2("v_lshlrev_b32", 5, int(5), 0);
    for (k, s) in [12u8, 13, 14, 20].into_iter().enumerate() {
        c.a.vop1("v_mov_b32", 4, sgpr(s));
        c.store(4, 5, 4 * k as u32);
    }
    c.store(1, 5, 16);
    c.store(2, 5, 20);
    let shader = folded(&native(&c.words(), 64, 0));
    for (s0, s1) in [(40u32, 3u32), (17, 9), (64, 31), (0, 0), (33, 32), (63, 62)] {
        let Some(out) = run(&shader, &[s0, s1], 64 * 8) else { return };
        let vcc: u64 = (0..64).filter(|&t| s0 > t).fold(0, |m, t| m | 1 << t);
        let above: u64 = (0..64).filter(|&t| s1 < t).fold(0, |m, t| m | 1 << t);
        let both = vcc & above;
        let ff1 = if both == 0 { u32::MAX } else { both.trailing_zeros() };
        check(
            &out,
            64,
            8,
            |t, j| match j {
                0 => vcc as u32,
                1 => (vcc >> 32) as u32,
                2 => vcc.count_ones(),
                3 => ff1,
                4 => u32::from(both >> t & 1 == 1),
                5 => if vcc >> t & 1 == 1 { 7 } else { 5 },
                _ => 0,
            },
            &["vcc lo", "vcc hi", "bcnt", "ff1", "cndmask mask", "cndmask vcc", "", ""],
        );
    }
}

#[test]
fn saveexec_branches_run_each_lane_as_the_console_does() {
    let mut c = Code::default();
    c.vop2("v_and_b32", 1, int(3), 0);
    c.vopc("v_cmp_eq_u32", int(1), 1);
    c.a.vop1("v_mov_b32", 2, int(100));
    c.a.sop1("s_and_saveexec_b64", 12, sgpr(VCC));
    c.branch("s_cbranch_execz", "outer");
    c.vop2("v_mul_u32_u24", 2, int(3), 0);
    c.vopc("v_cmp_le_u32", sgpr(0), 0);
    c.a.sop1("s_and_saveexec_b64", 14, sgpr(VCC));
    c.branch("s_cbranch_execz", "inner");
    c.vop2("v_add_nc_u32", 2, int(1000), 2);
    c.label("inner");
    c.a.sop2("s_or_b64", EXEC, sgpr(EXEC), sgpr(14));
    c.label("outer");
    c.a.sop2("s_or_b64", EXEC, sgpr(EXEC), sgpr(12));
    c.vop2("v_lshlrev_b32", 5, int(2), 0);
    c.store(2, 5, 0);
    let shader = folded(&native(&c.words(), 64, 0));
    for s0 in [40u32, 0, 64, 32, 7] {
        let Some(out) = run(&shader, &[s0], 64) else { return };
        check(
            &out,
            64,
            1,
            |t, _| match (t & 3 == 1, s0 as usize <= t) {
                (true, true) => 3 * t as u32 + 1000,
                (true, false) => 3 * t as u32,
                _ => 100,
            },
            &["v2"],
        );
    }
}

#[test]
fn lane_reads_writes_and_counts_name_the_consoles_lanes() {
    let mut c = Code::default();
    c.vop2("v_mul_u32_u24", 1, int(7), 0);
    c.vop2("v_add_nc_u32", 1, int(1), 1);
    c.a.vop3("v_readlane_b32", 12, 0, &[vgpr(1), int(5)]);
    c.a.vop3("v_readlane_b32", 13, 0, &[vgpr(1), int(40)]);
    c.a.vop3("v_readlane_b32", 14, 0, &[vgpr(1), sgpr(0)]);
    c.a.vop3("v_readlane_b32", 15, 0, &[vgpr(1), sgpr(1)]);
    c.a.vop1("v_mov_b32", 3, Src::Lit(0xDEAD));
    c.vopc("v_cmp_le_u32", sgpr(2), 0);
    c.a.sop1("s_and_saveexec_b64", 16, sgpr(VCC));
    c.a.vop1("v_readfirstlane_b32", 18, vgpr(1));
    c.a.vop3("v_mbcnt_lo_u32_b32", 3, 0, &[sgpr(EXEC), int(0)]);
    c.a.vop3("v_mbcnt_hi_u32_b32", 3, 0, &[sgpr(EXEC + 1), vgpr(3)]);
    c.a.sop1("s_mov_b64", EXEC, sgpr(16));
    c.a.vop3("v_mbcnt_lo_u32_b32", 4, 0, &[int(-1), int(0)]);
    c.a.vop3("v_mbcnt_hi_u32_b32", 4, 0, &[int(-1), vgpr(4)]);
    c.a.vop3("v_writelane_b32", 1, 0, &[sgpr(12), int(45)]);
    c.a.vop3("v_writelane_b32", 1, 0, &[sgpr(13), sgpr(1)]);
    c.a.vop3("v_writelane_b32", 1, 0, &[sgpr(15), sgpr(3)]);
    c.vop2("v_lshlrev_b32", 5, int(5), 0);
    for (k, s) in [12u8, 13, 14, 15, 18].into_iter().enumerate() {
        c.a.vop1("v_mov_b32", 6, sgpr(s));
        c.store(6, 5, 4 * k as u32);
    }
    c.store(3, 5, 20);
    c.store(4, 5, 24);
    c.store(1, 5, 28);
    let shader = folded(&native(&c.words(), 64, 0));
    for [s0, s1, s2, s3] in [[50u32, 9, 20, 33], [3, 63, 40, 2], [32, 31, 0, 63], [99, 64 + 7, 63, 31]] {
        let Some(out) = run(&shader, &[s0, s1, s2, s3], 64 * 8) else { return };
        let v = |t: u32| 7 * t + 1;
        let (r12, r13, r14, r15) = (v(5), v(40), v(s0 & 63), v(s1 & 63));
        check(
            &out,
            64,
            8,
            |t, j| {
                let t32 = t as u32;
                match j {
                    0 => r12,
                    1 => r13,
                    2 => r14,
                    3 => r15,
                    4 => v(s2),
                    5 => if t32 >= s2 { t32 - s2 } else { 0xDEAD },
                    6 => t32,
                    _ => {
                        let mut x = v(t32);
                        for (lane, val) in [(45, r12), (s1 & 63, r13), (s3 & 63, r15)] {
                            if lane == t32 {
                                x = val;
                            }
                        }
                        x
                    }
                }
            },
            &["readlane 5", "readlane 40", "readlane s0", "readlane s1", "readfirstlane", "mbcnt exec", "mbcnt -1", "writelanes"],
        );
    }
}

#[test]
fn lds_exchanges_across_a_barrier_see_every_console_lane() {
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 1, int(2), 0);
    c.vop2("v_mul_u32_u24", 2, int(3), 0);
    c.vop2("v_add_nc_u32", 2, int(5), 2);
    c.ds("ds_write_b32", 0, 1, 2);
    c.a.vop1("v_mov_b32", 7, Src::Lit(512));
    c.a.vop1("v_mov_b32", 8, int(0));
    c.ds("ds_write_b32", 0, 7, 8);
    c.a.sopp("s_barrier", 0);
    c.ds("ds_add_u32", 0, 7, 0);
    c.vop2("v_sub_nc_u32", 3, int(127), 0);
    c.vop2("v_lshlrev_b32", 3, int(2), 3);
    c.ds("ds_read_b32", 4, 3, 0);
    c.a.sopp("s_barrier", 0);
    c.ds("ds_read_b32", 6, 7, 0);
    c.vop2("v_lshlrev_b32", 5, int(3), 0);
    c.store(4, 5, 0);
    c.store(6, 5, 4);
    let shader = folded(&native(&c.words(), 128, 1024));
    let Some(out) = run(&shader, &[], 128 * 2) else { return };
    let sum: u32 = (0..128).sum();
    check(&out, 128, 2, |t, j| if j == 0 { 3 * (127 - t as u32) + 5 } else { sum }, &["exchanged", "sum"]);
}

#[test]
fn loops_with_divergent_exits_run_each_lanes_count() {
    let mut c = Code::default();
    c.vop2("v_and_b32", 1, int(7), 0);
    c.vop2("v_lshrrev_b32", 2, int(5), 0);
    c.vop2("v_mul_u32_u24", 2, sgpr(0), 2);
    c.vop2("v_add_nc_u32", 1, vgpr(1), 2);
    c.a.vop1("v_mov_b32", 3, int(0));
    c.a.vop1("v_mov_b32", 4, int(0));
    c.a.sop1("s_mov_b64", 12, sgpr(EXEC));
    c.label("top");
    c.vopc("v_cmp_lt_u32", vgpr(3), 1);
    c.a.sop2("s_and_b64", EXEC, sgpr(EXEC), sgpr(VCC));
    c.branch("s_cbranch_execz", "out");
    c.vop2("v_add_nc_u32", 4, vgpr(4), 3);
    c.vop2("v_add_nc_u32", 3, int(1), 3);
    c.branch("s_branch", "top");
    c.label("out");
    c.a.sop1("s_mov_b64", EXEC, sgpr(12));
    c.a.vop1("v_mov_b32", 6, int(0));
    c.a.vop1("v_mov_b32", 7, int(1));
    c.label("again");
    c.vop2("v_lshlrev_b32", 7, int(1), 7);
    c.vop2("v_add_nc_u32", 6, int(1), 6);
    c.vopc("v_cmp_ge_u32", vgpr(6), 1);
    c.a.sop2("s_andn2_b64", EXEC, sgpr(EXEC), sgpr(VCC));
    c.branch("s_cbranch_execnz", "again");
    c.a.sop1("s_mov_b64", EXEC, sgpr(12));
    c.vop2("v_lshlrev_b32", 5, int(4), 0);
    c.store(3, 5, 0);
    c.store(4, 5, 4);
    c.store(6, 5, 8);
    c.store(7, 5, 12);
    let shader = folded(&native(&c.words(), 64, 0));
    for s0 in [3u32, 0, 9] {
        let Some(out) = run(&shader, &[s0], 64 * 4) else { return };
        check(
            &out,
            64,
            4,
            |t, j| {
                let limit = (t as u32 & 7) + s0 * (t as u32 >> 5);
                let n = limit.max(1);
                match j {
                    0 => limit,
                    1 => (0..limit).sum(),
                    2 => n,
                    _ => 1u32.wrapping_shl(n),
                }
            },
            &["count", "sum", "do-while count", "do-while bits"],
        );
    }
}

#[test]
fn implicit_vcc_carries_and_selects_are_each_halfs_own() {
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 1, int(27), 0);
    c.vop2("v_add_nc_u32", 1, sgpr(0), 1);
    c.a.vop1("v_mov_b32", 2, vgpr(0));
    c.a.vop3("v_add_co_u32", 3, VCC, &[vgpr(1), sgpr(1)]);
    c.vop2("v_add_co_ci_u32", 4, int(0), 2);
    c.a.vop1("v_mov_b32", 6, int(9));
    c.vopc("v_cmp_gt_u32", sgpr(2), 0);
    c.vop2("v_cndmask_b32", 5, Src::Lit(0x1234_5678), 6);
    c.a.words.push((op(Encoding::Vop2, "v_cndmask_b32") << 25 | 7 << 17) | 0xFA);
    c.a.words.push(0xF << 28 | 0xF << 24 | 0xE4 << 8 | 6);
    c.vop2("v_lshlrev_b32", 8, int(4), 0);
    c.store(3, 8, 0);
    c.store(4, 8, 4);
    c.store(5, 8, 8);
    c.store(7, 8, 12);
    let shader = folded(&native(&c.words(), 64, 0));
    for [s0, s1, s2] in [[0xFFFF_FFF0u32, 0x20, 40], [7, 0xF000_0000, 5], [0, 0, 64]] {
        let Some(out) = run(&shader, &[s0, s1, s2], 64 * 4) else { return };
        check(
            &out,
            64,
            4,
            |t, j| {
                let lo = s0.wrapping_add((t as u32) << 27);
                let sum = u64::from(lo) + u64::from(s1);
                let gt = (s2 as usize) > t;
                match j {
                    0 => sum as u32,
                    1 => t as u32 + (sum >> 32) as u32,
                    2 => if gt { 9 } else { 0x1234_5678 },
                    _ => if gt { t as u32 } else { 9 },
                }
            },
            &["sum lo", "sum hi", "cndmask literal", "cndmask dpp"],
        );
    }
}

#[test]
fn thread_ids_are_the_consoles_in_two_dimensions_and_partial_groups() {
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 2, int(3), 1);
    c.vop2("v_add_nc_u32", 2, vgpr(0), 2);
    c.vop2("v_lshlrev_b32", 3, int(4), 2);
    c.a.sop1("s_bcnt1_i32_b64", 12, sgpr(EXEC));
    c.a.vop1("v_mov_b32", 4, sgpr(12));
    c.store(0, 3, 0);
    c.store(1, 3, 4);
    c.store(4, 3, 8);
    c.store(2, 3, 12);
    let mut n = native(&c.words(), 8, 0);
    if let StageIo::Cs(cs) = &mut n.io {
        cs.threads = [8, 16, 1];
        cs.rsrc2 |= 1 << 11;
    }
    let shader = folded(&n);
    if let Some(out) = run(&shader, &[], 128 * 4) {
        check(&out, 128, 4, |t, j| [t as u32 % 8, t as u32 / 8, 64, t as u32][j], &["x", "y", "lanes", "flat"]);
    }
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 3, int(4), 0);
    c.a.sop1("s_bcnt1_i32_b64", 12, sgpr(EXEC));
    c.a.vop1("v_mov_b32", 4, sgpr(12));
    c.a.vop3("v_mbcnt_lo_u32_b32", 5, 0, &[int(-1), int(0)]);
    c.a.vop3("v_mbcnt_hi_u32_b32", 5, 0, &[int(-1), vgpr(5)]);
    c.store(0, 3, 0);
    c.store(4, 3, 4);
    c.store(5, 3, 8);
    let shader = folded(&native(&c.words(), 96, 0));
    if let Some(out) = run(&shader, &[], 128 * 4) {
        check(
            &out,
            128,
            4,
            |t, j| match (t < 96, j) {
                (false, _) | (true, 3) => 0,
                (true, 0) => t as u32,
                (true, 1) => if t < 64 { 64 } else { 32 },
                (true, _) => t as u32 % 64,
            },
            &["x", "lanes", "lane", ""],
        );
    }
}

#[test]
fn two_dimensional_groups_of_several_host_waves_give_every_console_thread_once() {
    let mut c = Code::default();
    c.a.vop3("v_mbcnt_lo_u32_b32", 4, 0, &[int(-1), int(0)]);
    c.vop2("v_lshlrev_b32", 2, int(5), 1);
    c.vop2("v_add_nc_u32", 2, vgpr(0), 2);
    c.vop2("v_lshlrev_b32", 3, int(4), 2);
    c.store(0, 3, 0);
    c.store(1, 3, 4);
    c.store(4, 3, 8);
    c.a.vop1("v_mov_b32", 5, int(1));
    c.store(5, 3, 12);
    let mut n = native(&c.words(), 64, 0);
    n.wave64 = false;
    if let StageIo::Cs(cs) = &mut n.io {
        cs.threads = [32, 2, 1];
        cs.rsrc2 |= 1 << 11;
    }
    let p = crate::spill::build(&n).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &n.layout, n.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &n).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let lowered = lower::lower(&lower::Parts {
        native: &n,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    let shader = HostShader {
        ray_queries: Default::default(),
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let Some(out) = run(&shader, &[], 64 * 4) else { return };
    check(&out, 64, 4, |t, j| [t as u32 % 32, t as u32 / 32, t as u32 % 32, 1][j], &["x", "y", "lane", "written"]);
}

#[test]
fn a_barrier_inside_a_branch_on_exec_still_waits_for_the_group() {
    let mut c = Code::default();
    c.vop2("v_and_b32", 1, int(63), 0);
    c.a.vop1("v_mov_b32", 4, int(0));
    c.vopc("v_cmp_gt_u32", int(20), 1);
    c.a.sop1("s_and_saveexec_b64", 12, sgpr(VCC));
    c.branch("s_cbranch_execz", "skip");
    c.vop2("v_lshlrev_b32", 2, int(2), 0);
    c.vop2("v_add_nc_u32", 3, Src::Lit(1000), 0);
    c.ds("ds_write_b32", 0, 2, 3);
    c.a.sopp("s_barrier", 0);
    c.vop2("v_add_nc_u32", 5, int(64), 0);
    c.vop2("v_and_b32", 5, Src::Lit(127), 5);
    c.vop2("v_lshlrev_b32", 5, int(2), 5);
    c.ds("ds_read_b32", 4, 5, 0);
    c.label("skip");
    c.a.sop2("s_or_b64", EXEC, sgpr(EXEC), sgpr(12));
    c.vop2("v_lshlrev_b32", 6, int(2), 0);
    c.store(4, 6, 0);
    let n = native(&c.words(), 128, 512);
    let (f, _) = crate::fold::fold(&n).expect("fold");
    let p = crate::spill::build(&f).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let wide = super::wave_wide_branches(&p, &st);
    assert!(!wide.is_empty(), "a branch on a lane mask");
    let st = structure::structure_wide(&p, &wide).expect("structure_wide");
    let res = resource::track(&p, &f.layout, f.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &f).expect("io::raise");
    let was = lower::TEST_HOST_WAVE.replace(Some(32));
    let lowered = lower::lower(&lower::Parts {
        native: &f,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    lower::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("lower");
    let shader = HostShader {
        ray_queries: Default::default(),
        stage: HwStage::Cs,
        dxil: lowered.dxil,
        user_data: lowered.user_data,
        samplers: lowered.samplers,
        static_samplers: Vec::new(),
        root_cbvs: lowered.root_cbvs,
        root_srvs: lowered.root_srvs,
        root_uavs: lowered.root_uavs,
        root_indexed_views: res.root_indexed_views,
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    for _ in 0..20 {
        let Some(out) = run(&shader, &[], 128) else { return };
        check(&out, 128, 1, |t, _| if t % 64 < 20 { 1000 + ((t as u32 + 64) & 127) } else { 0 }, &["other wave's"]);
    }
}

#[test]
fn programs_of_more_than_127_vgprs_fold_through_vgpr_bases() {
    let mut c = Code::default();
    c.a.vop1("v_mov_b32", 200, vgpr(0));
    c.vop2("v_add_nc_u32", 201, Src::Lit(1000), 200);
    c.a.vop3("v_readlane_b32", 12, 0, &[vgpr(201), int(40)]);
    c.a.vop3("v_readlane_b32", 13, 0, &[vgpr(201), sgpr(0)]);
    c.a.vop3("v_writelane_b32", 201, 0, &[sgpr(12), int(50)]);
    c.a.vop3("v_writelane_b32", 201, 0, &[sgpr(13), int(3)]);
    c.vop2("v_lshlrev_b32", 5, int(4), 0);
    c.a.vop1("v_mov_b32", 6, sgpr(12));
    c.a.vop1("v_mov_b32", 7, sgpr(13));
    c.store(201, 5, 0);
    c.store(6, 5, 4);
    c.store(7, 5, 8);
    let mut n = native(&c.words(), 64, 0);
    n.vgprs = 210;
    let shader = folded(&n);
    for s0 in [7u32, 45] {
        let Some(out) = run(&shader, &[s0], 64 * 4) else { return };
        check(
            &out,
            64,
            4,
            |t, j| match j {
                0 => match t {
                    50 => 1040,
                    3 => 1000 + s0,
                    _ => 1000 + t as u32,
                },
                1 => 1040,
                2 => 1000 + s0,
                _ => 0,
            },
            &["v201", "readlane 40", "readlane s0", ""],
        );
    }
}

#[test]
fn a_mask_with_lanes_outside_exec_is_read_as_the_consoles_number() {
    let mut c = Code::default();
    c.vopc("v_cmp_gt_u32", sgpr(0), 0);
    c.a.sop1("s_not_b64", 12, sgpr(VCC));
    c.a.sop1("s_bcnt1_i32_b64", 14, sgpr(12));
    c.a.sop1("s_ff1_i32_b64", 15, sgpr(12));
    c.vop2("v_lshlrev_b32", 5, int(3), 0);
    c.a.vop1("v_mov_b32", 6, sgpr(14));
    c.a.vop1("v_mov_b32", 7, sgpr(15));
    c.store(6, 5, 0);
    c.store(7, 5, 4);
    let shader = folded(&native(&c.words(), 96, 0));
    for s0 in [0u32, 20, 70, 96] {
        let Some(out) = run(&shader, &[s0], 128 * 2) else { return };
        check(
            &out,
            128,
            2,
            |t, j| {
                if t >= 96 {
                    return 0;
                }
                let wave = t / 64 * 64;
                let not: u64 = (0..64).filter(|&l| !(wave + l < 96 && (s0 as usize) > wave + l)).fold(0, |m, l| m | 1 << l);
                if j == 0 { not.count_ones() } else if not == 0 { u32::MAX } else { not.trailing_zeros() }
            },
            &["bcnt", "ff1"],
        );
    }
}

#[test]
fn a_compare_reading_the_sgpr_it_writes_reads_the_consoles_value() {
    let mut c = Code::default();
    c.a.sop1("s_mov_b32", 16, sgpr(0));
    c.a.vop3("v_cmp_eq_u32", 16, 0, &[sgpr(16), vgpr(0)]);
    c.a.sop1("s_mov_b32", 19, sgpr(1));
    c.a.vop3("v_cmp_gt_u32", 18, 0, &[sgpr(19), vgpr(0)]);
    c.a.vop3("v_cndmask_b32", 1, 0, &[int(0), int(1), sgpr(16)]);
    c.a.vop3("v_cndmask_b32", 2, 0, &[int(0), int(1), sgpr(18)]);
    c.vop2("v_lshlrev_b32", 5, int(4), 0);
    for (k, s) in [16u8, 17].into_iter().enumerate() {
        c.a.vop1("v_mov_b32", 4, sgpr(s));
        c.store(4, 5, 4 * k as u32);
    }
    c.store(1, 5, 8);
    c.store(2, 5, 12);
    let shader = folded(&native(&c.words(), 64, 0));
    for (s0, s1) in [(5u32, 40u32), (37, 3), (0, 64), (63, 33), (64, 0)] {
        let Some(out) = run(&shader, &[s0, s1], 64 * 4) else { return };
        let eq: u64 = (0..64).filter(|&t| t == s0).fold(0, |m, t| m | 1 << t);
        let gt: u64 = (0..64).filter(|&t| s1 > t).fold(0, |m, t| m | 1 << t);
        check(
            &out,
            64,
            4,
            |t, j| match j {
                0 => eq as u32,
                1 => (eq >> 32) as u32,
                2 => u32::from(eq >> t & 1 == 1),
                _ => u32::from(gt >> t & 1 == 1),
            },
            &["eq lo", "eq hi", "eq lane", "gt lane"],
        );
    }
}

#[test]
fn a_wave_or_after_lanes_left_takes_only_the_lanes_that_stayed() {
    let mut c = Code::default();
    c.a.vop3("v_lshlrev_b32", 1, 0, &[vgpr(0), int(1)]);
    c.vop2("v_lshlrev_b32", 5, int(3), 0);
    c.vopc("v_cmpx_gt_u32", sgpr(0), 0);
    c.a.words.extend_from_slice(&[
        0xBE80_25C1,
        0xD501_0002, 0x0002_0280,
        0x3804_04E9, 0xDE54_C102,
        0x3804_04E9, 0x9360_1202,
        0x3804_04E9, 0x0009_2402,
        0x3804_04FA, 0xFF09_4002,
        0xD778_0003, 0x0201_0102,
        0x3804_0503,
        0xD760_0004, 0x0001_4102,
        0x3804_0404,
        0xD760_0005, 0x0001_0102,
        0xBEFE_0400,
        0xBEFE_04C1,
    ]);
    for (k, s) in [4u8, 5].into_iter().enumerate() {
        c.a.vop1("v_mov_b32", 4, sgpr(s));
        c.store(4, 5, 4 * k as u32);
    }
    let shader = folded(&native(&c.words(), 64, 0));
    for s0 in [64u32, 40, 33, 32, 20, 1, 0] {
        let Some(out) = run(&shader, &[s0], 64 * 2) else { return };
        let or = |from: u32, to: u32| (from..to.min(s0)).fold(0u32, |m, t| m | 1 << (t & 31));
        let (upper, all) = (or(32, 64), or(0, 64));
        check(&out, 64, 2, |_, j| if j == 0 { upper } else { all }, &["lane 32's OR (s4)", "the wave's OR (s5)"]);
    }
}

#[test]
fn the_hair_tile_classifier_ors_each_half_tile_and_picks_the_first_lane() {
    let console: &[(usize, &[u32])] = &[
        (0x01c, &[0xBE90_0305]),
        (0x020, &[0xBE91_0380]),
        (0x024, &[0xD746_0005, 0x0405_0607]),
        (0x02c, &[0xF408_0008, 0xFA00_0040]),
        (0x034, &[0xBF8C_C07F]),
        (0x038, &[0xF428_0000, 0xFA00_0000]),
        (0x040, &[0xBF8C_C07F]),
        (0x044, &[0x8F03_8306]),
        (0x048, &[0x4A08_0003]),
        (0x04c, &[0x7D88_0800]),
        (0x050, &[0xD4C4_0000, 0x0002_0A01]),
        (0x058, &[0x8780_006A]),
        (0x05c, &[0xBE80_2400]),
        (0x060, &[0xBF88_0091]),
        (0x064, &[0xF40C_0208, 0xFA00_0000]),
        (0x06c, &[0xBF8C_C07F]),
        (0x070, &[0xF000_1308, 0x0002_0404]),
        (0x078, &[0xBF8C_3F70]),
        (0x07c, &[0x7DEA_0880]),
        (0x080, &[0xBF88_0089]),
        (0x084, &[0xBE85_0380]),
        (0x088, &[0xD54E_0001, 0x026E_0905]),
        (0x090, &[0xF408_0202, 0xFA00_02A0]),
        (0x098, &[0xF408_0302, 0xFA00_0240]),
        (0x0a0, &[0xBE80_0380]),
        (0x0a4, &[0x3602_02FF, 0x0000_1FFF]),
        (0x0ac, &[0xBF8C_C07F]),
        (0x0b0, &[0xE030_2058, 0x8002_0401]),
        (0x0b8, &[0xE030_208C, 0x8002_0501]),
        (0x0c0, &[0xE030_2138, 0x8002_0101]),
        (0x0c8, &[0xBF8C_3F72]),
        (0x0cc, &[0xE030_2004, 0x8003_0404]),
        (0x0d4, &[0xBF8C_3F72]),
        (0x0d8, &[0x7E0A_2505]),
        (0x0dc, &[0xBF8C_3F71]),
        (0x0e0, &[0x7D8A_00F9, 0x8604_8001]),
        (0x0e8, &[0x0E0A_0AFF, 0x3B80_8081]),
        (0x0f0, &[0xD501_0007, 0x0001_0280]),
        (0x0f8, &[0x7C0A_0A80]),
        (0x0fc, &[0xD501_0005, 0x01A9_0880]),
        (0x104, &[0xBF8C_3F70]),
        (0x108, &[0x7D8A_0880]),
        (0x10c, &[0xD501_0004, 0x01A9_0480]),
        (0x114, &[0x7D88_0084]),
        (0x118, &[0xD772_0001, 0x0416_0F04]),
        (0x120, &[0xD76F_0000, 0x0205_0301]),
        (0x128, &[0x0202_0080]),
        (0x12c, &[0xD501_0000, 0x01A9_0100]),
        (0x134, &[0xBE80_25C1]),
        (0x138, &[0xD501_0002, 0x0002_0280]),
        (0x140, &[0x3804_04E9, 0xDE54_C102]),
        (0x148, &[0x3804_04E9, 0x9360_1202]),
        (0x150, &[0x3804_04E9, 0x0009_2402]),
        (0x158, &[0x3804_04FA, 0xFF09_4002]),
        (0x160, &[0xD778_0003, 0x0201_0102]),
        (0x168, &[0x3804_0503]),
        (0x16c, &[0xD760_0004, 0x0001_4102]),
        (0x174, &[0x3804_0404]),
        (0x178, &[0xD760_0005, 0x0001_0102]),
        (0x180, &[0xBEFE_0400]),
        (0x184, &[0xBE80_25C1]),
        (0x188, &[0xD501_0002, 0x0002_0080]),
        (0x190, &[0x3804_04E9, 0xDE54_C102]),
        (0x198, &[0x3804_04E9, 0x9360_1202]),
        (0x1a0, &[0x3804_04E9, 0x0009_2402]),
        (0x1a8, &[0x3804_04FA, 0xFF09_4002]),
        (0x1b0, &[0xD778_0003, 0x0201_0102]),
        (0x1b8, &[0x3804_0503]),
        (0x1bc, &[0xD760_0004, 0x0001_4102]),
        (0x1c4, &[0x3804_0404]),
        (0x1c8, &[0xD760_0004, 0x0001_0102]),
        (0x1d0, &[0xBEFE_0400]),
        (0x1d4, &[0x8800_0504]),
        (0x1d8, &[0x7E00_0280]),
        (0x1dc, &[0xD4C2_006A, 0x0001_0000]),
        (0x1e4, &[0xBF87_0009]),
        (0x1e8, &[0xD765_0000, 0x0001_00C1]),
        (0x1f0, &[0xBE80_147E]),
        (0x1f4, &[0xD766_0000, 0x0002_00C1]),
        (0x1fc, &[0xD482_0000, 0x0002_0000]),
        (0x204, &[0xD501_0000, 0x0001_8280]),
    ];
    let mut body: Vec<u32> = Vec::new();
    for &(off, ws) in console {
        let mut r = Asm::default();
        match off {
            0x024 => r.vop3("v_xor_b32", 5, 0, &[int(7), vgpr(1)]),
            0x02c | 0x038 | 0x064 | 0x090 | 0x098 => r.words.extend([0xBE94_03FF, 0]),
            0x044 => r.sop1("s_mov_b32", 3, int(0)),
            0x070 => r.vop3("v_bfe_u32", 4, 0, &[sgpr(2), vgpr(4), int(1)]),
            0x078 => r.vop1("v_mov_b32", 5, int(0)),
            0x0b0 => r.vop3("v_bfe_u32", 4, 0, &[vgpr(0), int(0), int(1)]),
            0x0b8 => r.vop3("v_lshlrev_b32", 5, 0, &[int(8), vgpr(0)]),
            0x0c0 => r.vop3("v_bfe_u32", 1, 0, &[vgpr(0), int(1), int(1)]),
            0x0cc => r.vop3("v_add_nc_u32", 4, 0, &[int(0), vgpr(4)]),
            _ => r.words.extend_from_slice(ws),
        }
        assert_eq!(r.words.len(), ws.len(), "the swap at {off:#x} keeps the length");
        body.extend(r.words);
    }
    let mut c = Code::default();
    c.a.words = body;
    c.a.sop1("s_mov_b64", EXEC, int(-1));
    c.a.vop3("v_mbcnt_lo_u32_b32", 6, 0, &[int(-1), int(0)]);
    c.a.vop3("v_mbcnt_hi_u32_b32", 6, 0, &[int(-1), vgpr(6)]);
    c.vop2("v_lshlrev_b32", 7, int(4), 6);
    c.store(0, 7, 0);
    for (k, s) in [4u8, 5].into_iter().enumerate() {
        c.a.vop1("v_mov_b32", 3, sgpr(s));
        c.store(3, 7, 4 + 4 * k as u32);
    }
    while 0x1c + 4 * c.a.words.len() < 0x2a8 {
        c.a.words.push(0xBF80_0000);
    }
    assert_eq!(0x1c + 4 * c.a.words.len(), 0x2a8);
    let mut n = native(&c.words(), 64, 0);
    if let StageIo::Cs(cs) = &mut n.io {
        cs.threads = [8, 8, 1];
        cs.rsrc2 |= 1 << 11;
    }
    let shader = folded_as_translated(&n);
    for (s0, s1, s2) in [(8u32, 8u32, 0xFFu32), (8, 8, 0xAA), (3, 8, 0xFF), (8, 5, 0xF0), (8, 3, 0x81), (8, 8, 0x10), (8, 2, 0x0C), (0, 8, 0xFF)] {
        let Some(out) = run(&shader, &[s0, s1, s2], 64 * 4) else { return };
        let alive = |l: u32| {
            let (x, y) = (l % 8, l / 8);
            x < s0 && 7 - y < s1 && s2 >> x & 1 == 1
        };
        let value = |x: u32| ((x & 1) << 1 | (x >> 1 & 1) | u32::from(x != 0) << 2) << 1 | 1;
        let s5 = (0..64).filter(|&l| alive(l) && l % 8 < 4).fold(0, |m, l| m | value(l % 8));
        let s4 = (0..64).filter(|&l| alive(l) && l % 8 >= 4).fold(0, |m, l| m | value(l % 8));
        let first = (0..64).find(|&l| alive(l));
        let pick = |l: u32| match () {
            _ if !alive(l) => l % 8,
            _ if s4 | s5 != 0 && Some(l) == first => u32::MAX,
            _ => 0,
        };
        let any = (0..64).any(alive);
        check(
            &out,
            64,
            4,
            |t, j| match j {
                _ if !any => 0,
                0 => pick(t as u32),
                1 => s4,
                2 => s5,
                _ => 0,
            },
            &["pick", "OR of x >= 4 (s4)", "OR of x < 4 (s5)", ""],
        );
    }
}

#[test]
fn an_sdwa_compare_into_exec_keeps_each_halfs_lanes() {
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 5, int(3), 0);
    c.a.vop3("v_or_b32", 4, 0, &[Src::Lit(0xABCD_0000), vgpr(0)]);
    c.a.sop1("s_mov_b32", 20, sgpr(0));
    c.a.words.extend_from_slice(&[0x7DA2_28F9, 0x8604_0004]);
    c.a.sop1("s_mov_b64", 12, sgpr(EXEC));
    c.a.sop1("s_mov_b64", EXEC, int(-1));
    c.a.vop1("v_mov_b32", 3, sgpr(12));
    c.store(3, 5, 0);
    c.a.vop1("v_mov_b32", 3, sgpr(13));
    c.store(3, 5, 4);
    let shader = folded_as_translated(&native(&c.words(), 64, 0));
    for s0 in [0u32, 1, 20, 32, 33, 50, 64] {
        let Some(out) = run(&shader, &[s0], 64 * 2) else { return };
        let exec: u64 = (0..64).filter(|&t| t < s0).fold(0, |m, t| m | 1 << t);
        check(&out, 64, 2, |_, j| if j == 0 { exec as u32 } else { (exec >> 32) as u32 }, &["exec lo", "exec hi"]);
    }
}

#[test]
fn a_permlanex16_with_the_results_op_sel_reads_the_other_row() {
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 5, int(2), 0);
    c.a.vop3("v_mul_u32_u24", 2, 0, &[vgpr(0), int(7)]);
    c.vop2("v_add_nc_u32", 2, int(1), 2);
    c.a.words.extend_from_slice(&[0xD778_4803, 0x0305_8302]);
    c.store(3, 5, 0);
    let shader = folded_as_translated(&native(&c.words(), 64, 0));
    let Some(out) = run(&shader, &[], 64) else { return };
    check(&out, 64, 1, |t, _| ((t as u32) & !15 ^ 16 | 15) * 7 + 1, &["permlanex16"]);
}

#[test]
fn a_folded_program_using_all_32_kib_of_lds_fits_without_the_wave_counter() {
    let mut c = Code::default();
    c.vop2("v_lshlrev_b32", 5, int(2), 0);
    c.vop2("v_sub_nc_u32", 6, Src::Lit(32764), 5);
    c.ds("ds_write_b32", 0, 6, 0);
    c.a.sopp("s_barrier", 0);
    c.vop2("v_add_nc_u32", 7, Src::Lit(32764 - 4 * 127), 5);
    c.ds("ds_read_b32", 2, 7, 0);
    c.a.vop3("v_mbcnt_lo_u32_b32", 1, 0, &[int(-1), int(0)]);
    c.a.vop3("v_mbcnt_hi_u32_b32", 1, 0, &[int(-1), vgpr(1)]);
    c.vop2("v_lshlrev_b32", 8, int(3), 0);
    c.store(1, 8, 0);
    c.store(2, 8, 4);
    let shader = folded_as_translated(&native(&c.words(), 128, 32768));
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let Some(out) = run(&shader, &[], 128 * 2) else { return };
    check(&out, 128, 2, |t, j| if j == 0 { t as u32 % 64 } else { 127 - t as u32 }, &["console lane", "LDS of thread 127 - t"]);
}

#[test]
fn fits_host_regs_respects_255_register_ceiling() {
    assert!(crate::fold::fits_host_regs(0));
    assert!(crate::fold::fits_host_regs(82));
    assert!(crate::fold::fits_host_regs(126));
    assert!(!crate::fold::fits_host_regs(127));
    assert!(!crate::fold::fits_host_regs(129));
}

#[test]
fn emit_strict_prefers_exact_wave32_over_fold_and_defers_over_255_vgpr_fold() {
    let translate_strict = |native: &NativeProgram| -> HostShader {
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), parts: Vec::new() };
        let p = crate::spill::build(native).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, native).expect("io::raise");
        let was = lower::TEST_HOST_WAVE.replace(Some(32));
        let shader = super::emit_strict(&c, native, &p, &st, &io, &res);
        lower::TEST_HOST_WAVE.set(was);
        shader.expect("emit_strict")
    };

    let mut exact_code = Code::default();
    exact_code.vop2("v_lshlrev_b32", 5, int(2), 0);
    exact_code.vopc("v_cmpx_gt_u32", int(32), 0);
    exact_code.branch("s_cbranch_execz", "end");
    exact_code.a.vop1("v_readfirstlane_b32", 12, vgpr(0));
    exact_code.a.vop1("v_mov_b32", 1, sgpr(12));
    exact_code.store(1, 5, 0);
    exact_code.label("end");
    let exact_native = native(&exact_code.words(), 64, 0);
    let exact_shader = translate_strict(&exact_native);
    let exact_folded = folded_as_translated(&exact_native);
    assert_ne!(
        exact_shader.dxil, exact_folded.dxil,
        "exact non-folded Wave32 path should take precedence over folding"
    );

    let mut approx_code = Code::default();
    approx_code.vop2("v_lshlrev_b32", 5, int(2), 0);
    approx_code.a.vop1("v_mov_b32", 2, vgpr(0));
    approx_code.label("loop");
    approx_code.a.vop3("v_cmp_lt_u32", 12, 0, &[vgpr(2), int(20)]);
    approx_code.a.vop1("v_mov_b32", 1, sgpr(13));
    approx_code.vop2("v_sub_nc_u32", 2, int(1), 2);
    approx_code.vopc("v_cmpx_gt_u32", int(0), 2);
    approx_code.branch("s_cbranch_execnz", "loop");
    approx_code.store(1, 5, 0);
    let approx_words = approx_code.words();
    let small_native = native(&approx_words, 128, 0);
    let small_shader = translate_strict(&small_native);
    let small_folded = folded_as_translated(&small_native);
    assert_eq!(
        small_shader.dxil, small_folded.dxil,
        "approximate-only program within 255 host regs should still fold"
    );

    if crate::fold::enabled() {
        let mut big_native = native(&approx_words, 128, 0);
        big_native.vgprs = 129;
        let big_shader = translate_strict(&big_native);
        assert_ne!(
            big_shader.dxil, small_folded.dxil,
            "program whose folded form exceeds 255 host regs should not eagerly fold ahead of local waves"
        );
    }
}

#[test]
fn a_folded_first_lane_loop_counts_through_a_mask_join_on_its_back_edge() {
    let native = super::folded_join_tests::first_lane_loop();
    for shader in [folded(&native), folded_as_translated(&native)] {
        for constants in [[0, 16, 4, 8], [0, 32, 7, 16], [8, 32, 6, 20], [32, 64, 4, 48], [0, 64, 5, 64]] {
            let Some(out) = run(&shader, &constants, 64) else { return };
            check(&out, 64, 1, |_, _| constants[2], &["first active lane's count"]);
        }
    }
}
