thread_local! {
    pub(super) static SYNTHETIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
use super::{HostShader, lower};
use crate::dxbc::{Container, FourCC};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const VCC: u32 = 106;

const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
}

const fn s_not_b64(sdst: u32, src: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x08 << 8 | src
}

const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC
}

const fn s_or_exec64(s: u32) -> u32 {
    0x8000_0000 | 0x11 << 23 | 126 << 16 | s << 8 | 126
}

const fn s_cbranch_execz(skip: u32) -> u32 {
    0xBF88_0000 | skip
}

const fn s_load_dwordx4(dst: u32, base: u32) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | dst << 6 | base >> 1, 125 << 25]
}

const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | op << 9 | src0
}

const fn vopc(op: u32, s0: u32, v1: u32) -> u32 {
    0x7C00_0000 | op << 17 | v1 << 9 | s0
}

const fn vop3(op: u32, vdst: u32, src0: u32, src1: u32, src2: u32) -> [u32; 2] {
    [0xD400_0000 | op << 16 | vdst, src0 | src1 << 9 | src2 << 18]
}

const fn writelane(v: u32, s: u32, lane: u32) -> [u32; 2] {
    vop3(0x361, v, s, 128 + lane, 0)
}

const fn readlane(s: u32, v: u32, lane: u32) -> [u32; 2] {
    vop3(0x360, s, 256 + v, 128 + lane, 0)
}

const fn buffer_store_dword(vdata: u32, srsrc: u32) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | (srsrc >> 2 & 0x1F) << 16 | vdata << 8,
    ]
}

const BOUND: u32 = vopc(0xD4, 0, 0);

const TITLE_HALF_SUM: [u32; 20] = [
    0xBE84_25C1,
    0xD501_0001,
    0x0012_0E80,
    0x6402_02E9,
    0xDE54_C101,
    0x6402_02E9,
    0x9360_1201,
    0x6402_02E9,
    0x0009_2401,
    0x6402_02FA,
    0xFF09_4001,
    0xD778_0002,
    0x0201_0101,
    0x6402_0302,
    0xD760_0007,
    0x0001_4101,
    0x6402_0207,
    0xD760_0007,
    0x0001_0101,
    0xBEFE_0404,
];

fn translated(body: &[u32]) -> Result<HostShader, ShaderError> {
    translated_on(body, false)
}

fn translated_on(body: &[u32], host_wave32: bool) -> Result<HostShader, ShaderError> {
    let mut words = vec![s_mov_b32(5, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(1, 8));
    words.push(S_ENDPGM);
    let native = NativeProgram {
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
            rsrc2: 5 << 1,
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let before = SYNTHETIC.replace(true);
    let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
    let r = (|| {
        let p = ir::build(&native.code, native.wave64, native.vgprs)?;
        let st = structure::structure(&p)?;
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
        let io = io::raise(&p, &native)?;
        let c = Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        super::emit(&c, &native, &p, &st, &io, &res)
    })();
    lower::TEST_HOST_WAVE32.set(was);
    SYNTHETIC.set(before);
    r
}

fn wave_size_range(dxil: &[u8]) -> (u32, u32) {
    let psv = Container::parse(dxil)
        .expect("the translation emits a DXBC container")
        .part(FourCC::PSV0)
        .expect("the container declares its pipeline state")
        .data;
    (
        u32::from_le_bytes(psv[20..24].try_into().expect("PSV0 holds the minimum")),
        u32::from_le_bytes(psv[24..28].try_into().expect("PSV0 holds the maximum")),
    )
}

fn permlane_only() -> Vec<u32> {
    let mut body = vec![vop1(0x01, 6, 256)];
    body.extend_from_slice(&vop3(0x377, 7, 256 + 6, 128, 128));
    body.extend_from_slice(&vop3(0x378, 8, 256 + 7, 128, 128));
    body.push(vop1(0x01, 1, 256 + 8));
    body
}

#[test]
fn a_permlane_only_wave64_program_translates_on_a_host_of_32_lane_waves() {
    let shader = translated_on(&permlane_only(), true).expect("the permlane-only program");
    let names = ops(&shader.dxil);
    assert!(
        names.iter().any(|o| o.starts_with("dx.op.waveGetLaneIndex")),
        "{names:?}"
    );
    assert_eq!(
        wave_size_range(&shader.dxil),
        (32, 32),
        "the wave size the container declares"
    );
}

#[test]
fn a_permlane_only_wave64_program_translates_on_a_host_of_64_lane_waves() {
    let shader = translated_on(&permlane_only(), false).expect("the permlane-only program");
    let names = ops(&shader.dxil);
    assert!(
        names.iter().any(|o| o.starts_with("dx.op.waveGetLaneIndex")),
        "{names:?}"
    );
    assert_eq!(
        wave_size_range(&shader.dxil),
        (64, 64),
        "the wave size the container declares"
    );
}

fn ops(dxil: &[u8]) -> Vec<String> {
    let mut names: Vec<String> = lower::int_image_load_tests::dxil_names(dxil)
        .into_iter()
        .filter(|n| n.starts_with("dx.op."))
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn a_sum_read_from_the_first_lane_here_of_each_run_is_the_console_tree() {
    let add = |a: f32, b: f32| a + b;
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..2000 {
        let here: u64 = match round {
            0 => u64::MAX,
            1 => 1,
            2 => 1 << 63,
            3 => 0xFFFF_FFFF_0000_0000,
            _ => next() & next() | 1 << (next() % 64),
        };
        let terms: Vec<f32> = (0..64)
            .map(|_| (next() % 2_000_001) as f32 / 977.0 - 1000.0)
            .collect();
        let term = |l: usize| if here >> l & 1 != 0 { terms[l] } else { 0.0 };
        let mut level: Vec<f32> = (0..64).map(term).collect();
        while level.len() > 1 {
            level = level.chunks(2).map(|p| add(p[0], p[1])).collect();
        }
        let console = level[0];
        let mut sum: Vec<f32> = (0..64).map(term).collect();
        for step in 0..6 {
            let before = sum.clone();
            for lane in (0..64).filter(|&l| here >> l & 1 != 0) {
                let base = (lane ^ 1 << step) & !((1 << step) - 1);
                let run = here >> base & ((1u64 << (1 << step)) - 1);
                let theirs = if run == 0 {
                    0.0
                } else {
                    before[base + run.trailing_zeros() as usize]
                };
                sum[lane] = add(before[lane], theirs);
            }
        }
        for lane in (0..64).filter(|&l| here >> l & 1 != 0) {
            assert_eq!(
                sum[lane].to_bits(),
                console.to_bits(),
                "lanes {here:#x}, lane {lane}"
            );
        }
    }
}

#[test]
fn a_16_bit_wave_sum_where_not_every_lane_runs_translates_on_a_64_lane_host() {
    let mut every = vec![vop1(0x01, 7, 256)];
    every.extend_from_slice(&TITLE_HALF_SUM);
    every.push(vop1(0x01, 1, 7));
    let every = translated(&every).expect("every lane runs");
    let every = ops(&every.dxil);
    assert!(
        every.iter().any(|o| o.starts_with("dx.op.waveReadLaneAt")),
        "{every:?}"
    );
    assert!(
        !every
            .iter()
            .any(|o| o.starts_with("dx.op.waveActiveBallot")),
        "{every:?}"
    );

    let mut bounded = vec![
        vop1(0x01, 7, 256),
        BOUND,
        s_cbranch_execz(TITLE_HALF_SUM.len() as u32 + 1),
    ];
    bounded.extend_from_slice(&TITLE_HALF_SUM);
    bounded.push(vop1(0x01, 1, 7));
    let bounded = translated(&bounded).expect("behind the bound check");
    let bounded = ops(&bounded.dxil);
    assert!(
        bounded
            .iter()
            .any(|o| o.starts_with("dx.op.waveActiveBallot")),
        "{bounded:?}"
    );
    assert!(
        bounded
            .iter()
            .any(|o| o.starts_with("dx.op.waveReadLaneAt")),
        "{bounded:?}"
    );
    assert!(
        bounded.iter().any(|o| o.starts_with("dx.op.unaryBits")),
        "{bounded:?}"
    );
}

#[cfg(windows)]
const fn vop2(op: u32, vdst: u32, vsrc1: u32, src0: u32) -> u32 {
    op << 25 | vdst << 17 | vsrc1 << 9 | src0
}

#[cfg(windows)]
fn masked_half_sum() -> Vec<u32> {
    let mut body = vec![
        vop2(0x0B, 8, 0, 1),
        vop2(0x1D, 8, 8, 2),
        vop2(0x16, 9, 8, 128 + 5),
        vop2(0x1D, 8, 8, 256 + 9),
        vop2(0x1B, 7, 8, 255),
        0x8FFF,
        vop2(0x1C, 7, 7, 255),
        0x4000,
        vop2(0x1D, 10, 0, 3),
        vopc(0xD4, 0, 10),
        s_cbranch_execz(TITLE_HALF_SUM.len() as u32 + 1),
    ];
    body.extend_from_slice(&TITLE_HALF_SUM);
    body.push(vop1(0x01, 1, 7));
    body
}

#[cfg(windows)]
fn lanes_here(c: [u32; 4]) -> u64 {
    (0..64u32)
        .filter(|&l| l ^ c[3] < c[0])
        .fold(0, |m, l| m | 1 << l)
}

#[cfg(windows)]
fn console_sum(c: [u32; 4]) -> u16 {
    let term = |l: u32| {
        let mut h = l.wrapping_mul(c[1] & 0xFF_FFFF) ^ c[2];
        h ^= h >> 5;
        let b = (h & 0x8FFF) | 0x4000;
        let e = (b >> 10 & 0x1F) as i32 - 15;
        let m = 1.0 + (b & 0x3FF) as f32 / 1024.0;
        (if b & 0x8000 != 0 { -m } else { m }) * 2f32.powi(e)
    };
    let round = |x: f32| {
        if x == 0.0 {
            return x;
        }
        let e = (x.to_bits() >> 23 & 0xFF) as i32 - 127;
        let ulp = 2f32.powi(e - 10);
        (x / ulp).round_ties_even() * ulp
    };
    let here = lanes_here(c);
    let mut level: Vec<f32> = (0..64u32)
        .map(|l| if here >> l & 1 != 0 { term(l) } else { 0.0 })
        .collect();
    while level.len() > 1 {
        level = level.chunks(2).map(|p| round(p[0] + p[1])).collect();
    }
    let b = level[0].to_bits();
    let sign = (b >> 16 & 0x8000) as u16;
    if level[0] == 0.0 {
        return sign;
    }
    let e = (b >> 23 & 0xFF) as i32 - 127 + 15;
    assert!((1..31).contains(&e), "a normal 16-bit float: {}", level[0]);
    sign | (e as u16) << 10 | (b >> 13 & 0x3FF) as u16
}

#[cfg(windows)]
#[test]
fn a_16_bit_wave_sum_where_not_every_lane_runs_is_the_console_tree_on_a_64_lane_gpu() {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS1,
    };

    let shader = translated(&masked_half_sum()).expect("the masked sum");
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as u32
    };
    let mut cases: Vec<[u32; 4]> = vec![
        [64, 0x9E37, 0x1234, 0],
        [40, 0x9E37, 0x1234, 0],
        [10, 0x9E37, 0x1234, 32],
        [6, 0x51ED, 0xBEEF, 63],
        [1, 0x51ED, 0xBEEF, 47],
        [1, 0x51ED, 0xBEEF, 0],
        [33, 0x0F1D, 0x7777, 0x15],
        [17, 0x0F1D, 0x7777, 0x2A],
        [48, 0x0F1D, 0x7777, 0x3F],
    ];
    for _ in 0..64 {
        cases.push([1 + next() % 64, next() & 0xFF_FFFF, next(), next() % 64]);
    }
    let _one = super::host::GPU_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut ran = 0;
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match super::buffer_tests::gpu::device(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        let lanes = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut o1).cast(),
                size_of_val(&o1) as u32,
            )
        }
        .map(|()| (o1.WaveLaneCountMin, o1.WaveLaneCountMax));
        if !matches!(lanes, Ok((min, max)) if min <= 64 && 64 <= max) {
            eprintln!("{label}: no 64-lane waves ({lanes:?}); skipped");
            continue;
        }
        let got = super::buffer_tests::gpu::run(&host, &shader, &cases, None)
            .unwrap_or_else(|e| panic!("{label}: {e}"));
        for (&c, got) in cases.iter().zip(got) {
            let want = u32::from(console_sum(c));
            assert_eq!(
                got,
                want,
                "{label}: lanes {:#018x}, s1 {:#x}, s2 {:#x}: {got:#010x}, the console tree {want:#010x}",
                lanes_here(c),
                c[1],
                c[2]
            );
        }
        eprintln!(
            "{label}: {} masked sums equal the console tree",
            cases.len()
        );
        ran += 1;
    }
    if ran == 0 {
        eprintln!("no SM 6.6 device with 64-lane waves; not run");
    }
}

#[test]
fn masked_matrix_wave_sums_are_amd_hosts_only_and_apart_from_coherent_views() {
    assert!(lower::masked_matrix_sum_allowed(0xb22a16a178976e1b, true));
    assert!(lower::masked_matrix_sum_allowed(0xa26a38d61f256901, true));
    assert!(!lower::masked_matrix_sum_allowed(0xb22a16a178976e1b, false));
    assert!(!lower::masked_matrix_sum_allowed(0xa26a38d61f256901, false));
    assert!(!lower::masked_matrix_sum_allowed(0x1234567890abcdef, true));
}

#[test]
fn amd_host_switches_default_to_amd_hosts_only() {
    for amd in [false, true] {
        assert_eq!(lower::amd_host_switch(None, amd), amd);
        assert_eq!(lower::amd_host_switch(Some(" j u n k "), amd), amd);
        assert!(lower::amd_host_switch(Some("1"), amd));
        assert!(lower::amd_host_switch(Some(" on "), amd));
        assert!(!lower::amd_host_switch(Some("0"), amd));
        assert!(!lower::amd_host_switch(Some(" off "), amd));
    }
}
