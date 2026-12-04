use windows::Win32::Graphics::Direct3D12::*;

use super::host::{Dispatch, Host, Root, Stride, View};
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

fn build(words: &[u32], buffers: bool) -> HostShader {
    let table = |user_data: u8| RootParam {
        root: RootType::Table,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data,
        slot: user_data,
    };
    let range = |kind, table_offset_dwords, dwords, stride, user_data| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride,
        dwords,
        user_data,
        slot: user_data,
    };
    let views = if buffers {
        range(ResourceType::Srv, 0, 4, 4, 0)
    } else {
        range(ResourceType::Srv, 0, 8, 0, 0)
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![table(0), table(1)],
        used: vec![
            views,
            range(ResourceType::Uav, 16, 4, 0, 0),
            range(ResourceType::Sampler, 0, 4, 0, 1),
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1,
            threads: [32, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, &native).expect("io::raise");
    let lowered = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower");
    assert_eq!(lowered.nonuniform_handles, 1);
    assert!(!lowered.wave_ops);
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
        root_indexed_views: Vec::new(),
    };
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        v.validate(&mut shader.dxil.clone())
            .expect("DXIL validation failed");
    } else {
        eprintln!("no dxil.dll; validation skipped");
    }
    shader
}

pub(super) fn run(shader: &HostShader, views: &[View]) -> Vec<(&'static str, Vec<u32>)> {
    run_with_strides(shader, views, &[]).into_iter().map(|(label, mut words)| (label, words.remove(0))).collect()
}

fn run_with_strides(
    shader: &HostShader, views: &[View], strides: &[u32],
) -> Vec<(&'static str, Vec<Vec<u32>>)> {
    let samplers = [D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        MaxLOD: f32::MAX,
        ..Default::default()
    }];
    let mut out = Vec::new();
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match Host::new(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let (root, pso) = match host.compute_pipeline(shader) {
            Ok(p) => p,
            Err(e) => panic!("{label}: compute_pipeline failed: {e}"),
        };
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            assert_eq!(u.root, RootType::Table, "{u:?}");
            ud[u.index as usize] = 0;
        }
        let mut roots = vec![(0, Root::Constants(ud))];
        if !strides.is_empty() {
            assert_eq!(shader.root_srvs, [super::SLOT_TABLE_STRIDES]);
            assert!(shader.root_cbvs.is_empty() && shader.root_uavs.is_empty());
            roots.push((1, Root::View { srv: true, data: strides.to_vec() }));
        }
        let words = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots,
                    views,
                    samplers: &samplers,
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        out.push((label, words));
    }
    out
}

fn sampled(shader: &HostShader) -> Vec<(&'static str, Vec<f32>)> {
    let first = [[1.0f32, 0.0, 0.0, 1.0]];
    let second = [[2.0f32, 0.0, 0.0, 1.0]];
    let views = [
        View::Texture(1, 1, &first),
        View::Texture(1, 1, &second),
        View::RawUav(32),
    ];
    run(shader, &views)
        .into_iter()
        .map(|(label, words)| (label, words.into_iter().map(f32::from_bits).collect()))
        .collect()
}

#[test]
fn lanes_sample_the_texture_their_if_else_arm_chose() {
    use crate::resource::tests::WATERFALL_JOINED_WAVE32;
    let shader = build(WATERFALL_JOINED_WAVE32, false);
    for (label, red) in sampled(&shader) {
        let want: Vec<f32> = (0..32).map(|l| if l < 16 { 1.0 } else { 2.0 }).collect();
        assert_eq!(red, want, "{label}");
    }
}

#[test]
fn a_picked_texture_marks_its_slot_with_sampled_marks() {
    use super::shader::SLOT_SAMPLED;
    use crate::resource::tests::WATERFALL_JOINED_MIXED_WAVE32;
    let off = build(WATERFALL_JOINED_MIXED_WAVE32, false);
    assert!(!off.root_uavs.contains(&SLOT_SAMPLED));
    super::lower::SAMPLED_MARKS_HERE.set(Some(true));
    let on = build(WATERFALL_JOINED_MIXED_WAVE32, false);
    super::lower::SAMPLED_MARKS_HERE.set(None);
    assert!(on.root_uavs.contains(&SLOT_SAMPLED));
    assert_ne!(on.dxil, off.dxil);
}

#[test]
fn lanes_sample_the_texture_their_arm_loaded_or_picked() {
    use crate::resource::tests::WATERFALL_JOINED_MIXED_WAVE32;
    let shader = build(WATERFALL_JOINED_MIXED_WAVE32, false);
    for (label, red) in sampled(&shader) {
        let want: Vec<f32> = (0..32)
            .map(|l| match l {
                0..16 => [1.0, 2.0][l & 1],
                16..24 => 1.0,
                _ => 2.0,
            })
            .collect();
        assert_eq!(red, want, "{label}");
    }
}

#[test]
fn lanes_load_from_the_buffer_their_nested_arms_chose() {
    use crate::resource::tests::WATERFALL_JOINED_BUFFER_WAVE32;
    let shader = build(WATERFALL_JOINED_BUFFER_WAVE32, true);
    let first: Vec<u32> = (0..32).map(|i| 100 + i).collect();
    let second: Vec<u32> = (0..32).map(|i| 200 + i).collect();
    let views = [
        View::Buffer {
            data: &first,
            stride: Stride::Structured(4),
        },
        View::Buffer {
            data: &second,
            stride: Stride::Structured(4),
        },
        View::RawUav(32),
    ];
    for (label, got) in run(&shader, &views) {
        let want: Vec<u32> = (0..32)
            .map(|l| match l {
                0..16 => 100 + l,
                16..24 => 200 + l,
                _ => 0,
            })
            .collect();
        assert_eq!(got, want, "{label}");
    }
}

#[test]
fn lanes_read_and_write_their_own_unaligned_slots() {
    use crate::resource::tests::WATERFALL_JOINED_BUFFER_WAVE32;
    let read = build(WATERFALL_JOINED_BUFFER_WAVE32, true);
    let mut words = WATERFALL_JOINED_BUFFER_WAVE32.to_vec();
    let load = words.iter().position(|&word| word == 0xe030_1000).expect("waterfall load");
    words[load..load + 2].copy_from_slice(&[0xe070_1000, 0x8003_0010]);
    let output = words.iter().position(|&word| word == 0x800a_0c10).expect("output store");
    words[output] = 0x800a_0010;
    let write = build(&words, true);
    let input = [
        (100u32..164).collect::<Vec<_>>(),
        (200u32..264).collect::<Vec<_>>(),
    ];
    for pair in [[4u32, 8], [12, 24], [36, 68], [8, 4]] {
        let mut strides = pair.map(|stride| stride | ((stride & 15) << super::VIEW_START_SHIFT)).to_vec();
        strides.push(1);
        for (shader, uav) in [(&read, false), (&write, true)] {
            let view = |index: usize| View::RawRange {
                data: &input[index],
                first: (pair[index] & !15) / 4,
                count: 32 + (pair[index] & 15) / 4,
                uav,
            };
            let views = [view(0), view(1), View::RawUav(32)];
            for (label, result) in run_with_strides(shader, &views, &strides) {
                let ranges = [0..16usize, 16..24];
                if uav {
                    for (i, range) in ranges.into_iter().enumerate() {
                        let mut expected = input[i].clone();
                        for lane in range {
                            expected[pair[i] as usize / 4 + lane] = lane as u32;
                        }
                        assert_eq!(result[i], expected, "{label} {pair:?} writes in slot {i}");
                    }
                } else {
                    let mut expected = [0u32; 32];
                    for (i, range) in ranges.into_iter().enumerate() {
                        for lane in range {
                            expected[lane] = input[i][pair[i] as usize / 4 + lane];
                        }
                    }
                    assert_eq!(result[0], expected, "{label} {pair:?} reads");
                }
            }
        }
    }
}

#[test]
fn lanes_sample_the_entry_their_offset_names_in_the_console_waterfall() {
    use crate::resource::tests::WATERFALL_INDEXED_WAVE32;
    let shader = build(WATERFALL_INDEXED_WAVE32, false);
    let results = sampled(&shader);
    assert!(!results.is_empty());
    for (label, red) in results {
        let want: Vec<f32> = (0..32).map(|l| [1.0, 2.0][l & 1]).collect();
        assert_eq!(red, want, "{label}");
    }
}

#[test]
fn lanes_sample_their_own_texture_in_a_waterfall_narrowed_by_v_cmpx() {
    use crate::resource::tests::cmpx_waterfall;
    let want: Vec<f32> = (0..32).map(|l| if l < 16 { 1.0 } else { 2.0 }).collect();
    for folded in [false, true] {
        let shader = build(&cmpx_waterfall(false, folded), false);
        let results = sampled(&shader);
        assert!(!results.is_empty());
        for (label, red) in results {
            assert_eq!(red, want, "{label}, folded {folded}");
        }
    }
}

#[test]
fn immediate_sampler_chosen_by_control_flow() {
    let s_mov_lit = |dst: u8, lit: u32| [0xBE80_03FF | (dst as u32) << 16, lit];
    let s_mov_zero = |dst: u8| 0xBE80_0380 | (dst as u32) << 16;
    let s_load_x8 = |dst: u8, base: u8| [0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25];
    let s_load_x4_off = |dst: u8, base: u8, off: u32| [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25 | off];
    let image_sample_lz: [u32; 2] = [
        0x3C << 26 | 0x21 << 18 | 1 << 8 | 1 << 3,
        (16u32 >> 2) << 21 | (8u32 >> 2) << 16 | 4 << 8 | 2,
    ];
    let buf_store: [u32; 2] = [0x38 << 26 | 0x1C << 18, 0x80 << 24 | (20u32 >> 2) << 16 | 4 << 8];

    let samp_a: [u32; 4] = [0x0000_0092, 0x00C0_0000, 0x1850_0000, 0];
    let samp_b: [u32; 4] = [0x0000_0092, 0x00C0_0000, 0x1850_0001, 0];

    for (case_name, alt) in [("same_sampler", samp_a), ("different_samplers", samp_b)] {
        let mut words = Vec::new();
        words.push(0xBE80_0300 | (2 << 16));
        words.push(s_mov_zero(3));
        words.extend_from_slice(&s_load_x8(8, 2));
        words.extend_from_slice(&s_load_x4_off(20, 2, 64));
        words.push(0x7E00_02F0 | (2 << 17));
        words.push(0x7E00_02F0 | (3 << 17));
        words.push(0xBF00_8001);
        let br_else = words.len();
        words.push(0);
        for (i, &w) in samp_a.iter().enumerate() {
            words.extend_from_slice(&s_mov_lit(16 + i as u8, w));
        }
        let br_join = words.len();
        words.push(0);
        let else_pc = words.len();
        for (i, &w) in alt.iter().enumerate() {
            words.extend_from_slice(&s_mov_lit(16 + i as u8, w));
        }
        let join_pc = words.len();
        words[br_else] = 0xBF84_0000 | ((else_pc - br_else - 1) as u32 & 0xFFFF);
        words[br_join] = 0xBF82_0000 | ((join_pc - br_join - 1) as u32 & 0xFFFF);
        words.extend_from_slice(&image_sample_lz);
        words.extend_from_slice(&buf_store);
        words.push(0xBF81_0000);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 1,
                    slot: 1,
                },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 8,
                    user_data: 0,
                    slot: 0,
                },
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 16,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 0,
                    slot: 0,
                },
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [1, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };

        let p = ir::build(&native.code, false, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
        let io = io::raise(&p, &native).expect("io::raise");
        let lowered = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .unwrap_or_else(|e| panic!("{case_name}: lower failed: {e}"));

        let static_samplers = lowered
            .samplers
            .iter()
            .map(|&w| super::StaticSampler::from_words(w))
            .collect();
        let shader = HostShader {
            ray_queries: Default::default(),
            stage: HwStage::Cs,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers,
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: Vec::new(),
        };
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }

        let _one = super::valu_tests::ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = Host::new(warp) else {
                continue;
            };
            let (root, pso) = host
                .compute_pipeline(&shader)
                .unwrap_or_else(|e| panic!("{case_name}/{label}: compute_pipeline failed: {e}"));
            for branch in [0u32, 1u32] {
                let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Table, 0) => 0,
                        (RootType::Constants, 1) => branch,
                        other => panic!("unexpected user data {other:?}"),
                    };
                }
                let texels = [[1.0f32, 0.0, 0.0, 1.0]];
                let out = host
                    .dispatch(
                        &root,
                        &pso,
                        &Dispatch {
                            roots: vec![(0, Root::Constants(ud))],
                            views: &[
                                View::Texture(1, 1, &texels),
                                View::Texture(1, 1, &texels),
                                View::RawUav(1),
                            ],
                            samplers: &[],
                            groups: [1, 1, 1],
                        },
                    )
                    .unwrap_or_else(|e| panic!("{case_name}/{label}: dispatch failed: {e}"));
                let got = f32::from_bits(out[0][0]);
                assert_eq!(got, 1.0, "{case_name}/{label} branch={branch}");
            }
        }
    }
}

#[test]
fn sampled_marks_deduplicated_along_dominated_paths_only() {
    use super::bitcode::census;
    use super::shader::SLOT_SAMPLED;

    let s_mov_lit = |dst: u8, lit: u32| [0xBE80_03FF | (dst as u32) << 16, lit];
    let s_mov_zero = |dst: u8| 0xBE80_0380 | (dst as u32) << 16;
    let s_load_x8_off = |dst: u8, base: u8, off: u32| {
        [
            0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | off,
        ]
    };
    let s_load_x4_off = |dst: u8, base: u8, off: u32| {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | off,
        ]
    };
    let sample_lz = |vdst: u8, tsr_base: u8| -> [u32; 2] {
        [
            0x3C << 26 | 0x21 << 18 | 1 << 8 | 1 << 3,
            (16u32 >> 2) << 21 | (tsr_base as u32 >> 2) << 16 | (vdst as u32) << 8 | 2,
        ]
    };
    let v_add_f32 = |vdst: u8, vsrc0: u8, vsrc1: u8| -> u32 {
        0x06 << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (256 + vsrc0 as u32)
    };
    let buf_store: [u32; 2] = [0x38 << 26 | 0x1C << 18, 0x80 << 24 | (20u32 >> 2) << 16 | 4 << 8];
    let samp: [u32; 4] = [0x0000_0092, 0x00C0_0000, 0x1850_0000, 0];

    let lower_and_count = |words: &[u32]| -> (u32, u32) {
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 1,
                    slot: 1,
                },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 16,
                    user_data: 0,
                    slot: 0,
                },
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 16,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 0,
                    slot: 0,
                },
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, false, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
        let io = io::raise(&p, &native).expect("io::raise");
        super::lower::SAMPLED_MARKS_HERE.set(Some(true));
        let lowered = census::counting(|| {
            lower::lower(&lower::Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
        })
        .expect("lower");
        super::lower::SAMPLED_MARKS_HERE.set(None);
        assert!(lowered.root_uavs.contains(&SLOT_SAMPLED));
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            v.validate(&mut lowered.dxil.clone())
                .expect("DXIL validation failed");
        }
        let c = census::take(&lowered.dxil).expect("census");
        let tex_reads = c.counts[census::KINDS.iter().position(|&k| k == "texture_read").unwrap()];
        let atomics = c.counts[census::KINDS.iter().position(|&k| k == "atomic").unwrap()];
        (tex_reads, atomics)
    };

    let preamble = || {
        let mut w = Vec::new();
        w.push(0xBE80_0300 | (2 << 16));
        w.push(s_mov_zero(3));
        w.extend_from_slice(&s_load_x8_off(8, 2, 0));
        w.extend_from_slice(&s_load_x4_off(20, 2, 64));
        for (i, &sw) in samp.iter().enumerate() {
            w.extend_from_slice(&s_mov_lit(16 + i as u8, sw));
        }
        w.push(0x7E00_02F0 | (2 << 17));
        w.push(0x7E00_02F0 | (3 << 17));
        w
    };

    {
        let mut w = preamble();
        w.extend_from_slice(&s_load_x8_off(24, 2, 0));
        w.extend_from_slice(&sample_lz(4, 8));
        w.push(0x7E00_02F2 | (2 << 17));
        w.extend_from_slice(&sample_lz(5, 8));
        w.push(0x7E00_02F4 | (2 << 17));
        w.extend_from_slice(&sample_lz(6, 24));
        w.push(v_add_f32(4, 4, 5));
        w.push(v_add_f32(4, 4, 6));
        w.extend_from_slice(&buf_store);
        w.push(0xBF81_0000);
        let (reads, atomics) = lower_and_count(&w);
        assert_eq!((reads, atomics), (3, 1), "same-block same-slot dedup");
    }

    {
        let mut w = preamble();
        w.extend_from_slice(&sample_lz(4, 8));
        w.push(0xBF00_8001);
        let br_skip = w.len();
        w.push(0);
        w.extend_from_slice(&sample_lz(5, 8));
        w.push(v_add_f32(4, 4, 5));
        let join = w.len();
        w[br_skip] = 0xBF84_0000 | ((join - br_skip - 1) as u32 & 0xFFFF);
        w.extend_from_slice(&buf_store);
        w.push(0xBF81_0000);
        let (reads, atomics) = lower_and_count(&w);
        assert_eq!((reads, atomics), (2, 1), "dominated-block dedup");
    }

    {
        let mut w = preamble();
        w.push(0xBF00_8001);
        let br_else = w.len();
        w.push(0);
        w.extend_from_slice(&sample_lz(4, 8));
        let br_join = w.len();
        w.push(0);
        let else_pc = w.len();
        w.extend_from_slice(&sample_lz(4, 8));
        let join_pc = w.len();
        w[br_else] = 0xBF84_0000 | ((else_pc - br_else - 1) as u32 & 0xFFFF);
        w[br_join] = 0xBF82_0000 | ((join_pc - br_join - 1) as u32 & 0xFFFF);
        w.extend_from_slice(&buf_store);
        w.push(0xBF81_0000);
        let (reads, atomics) = lower_and_count(&w);
        assert_eq!((reads, atomics), (2, 2), "sibling arms both mark");
    }

    {
        let mut w = preamble();
        w.extend_from_slice(&s_load_x8_off(24, 2, 32));
        w.extend_from_slice(&sample_lz(4, 8));
        w.extend_from_slice(&sample_lz(5, 24));
        w.push(v_add_f32(4, 4, 5));
        w.extend_from_slice(&buf_store);
        w.push(0xBF81_0000);
        let (reads, atomics) = lower_and_count(&w);
        assert_eq!((reads, atomics), (2, 2), "distinct slots both mark");
    }
}

#[test]
fn sampled_marks_batch_uniform_slots_and_mark_every_slot_on_gpu() {
    use super::bitcode::census;
    use super::shader::SLOT_SAMPLED;

    let s_mov_lit = |dst: u8, lit: u32| [0xBE80_03FF | (dst as u32) << 16, lit];
    let s_mov_zero = |dst: u8| 0xBE80_0380 | (dst as u32) << 16;
    let s_load_x8_off = |dst: u8, base: u8, off: u32| {
        [
            0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | off,
        ]
    };
    let s_load_x4_off = |dst: u8, base: u8, off: u32| {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | off,
        ]
    };
    let sample_lz = |vdst: u8, tsr_base: u8| -> [u32; 2] {
        [
            0x3C << 26 | 0x21 << 18 | 1 << 8 | 1 << 3,
            (16u32 >> 2) << 21 | (tsr_base as u32 >> 2) << 16 | (vdst as u32) << 8 | 2,
        ]
    };
    let v_add_f32 = |vdst: u8, vsrc0: u8, vsrc1: u8| -> u32 {
        0x06 << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (256 + vsrc0 as u32)
    };
    let buf_store: [u32; 2] = [0x38 << 26 | 0x1C << 18, 0x80 << 24 | (20u32 >> 2) << 16 | 4 << 8];
    let samp: [u32; 4] = [0x0000_0092, 0x00C0_0000, 0x1850_0000, 0];

    let build_and_count = |words: &[u32]| -> (HostShader, u32, u32) {
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 16,
                    user_data: 0,
                    slot: 0,
                },
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 16,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 0,
                    slot: 0,
                },
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1,
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, false, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
        let io = io::raise(&p, &native).expect("io::raise");
        super::lower::SAMPLED_MARKS_HERE.set(Some(true));
        let lowered = census::counting(|| {
            lower::lower(&lower::Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
        })
        .expect("lower");
        super::lower::SAMPLED_MARKS_HERE.set(None);
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            v.validate(&mut lowered.dxil.clone()).expect("DXIL validation failed");
        }
        let c = census::take(&lowered.dxil).expect("census");
        let atomics = c.counts[census::KINDS.iter().position(|&k| k == "atomic").unwrap()];
        let wave_ops = c.counts[census::KINDS.iter().position(|&k| k == "wave_op").unwrap()];
        let static_samplers = lowered
            .samplers
            .iter()
            .map(|&words| super::sampler::StaticSampler::from_words(words))
            .collect();
        let shader = HostShader {
            ray_queries: Default::default(),
            stage: HwStage::Cs,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers,
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: Vec::new(),
        };
        (shader, atomics, wave_ops)
    };

    let make = |with_barrier: bool| {
        let mut w = Vec::new();
        w.push(0xBE80_0300 | (2 << 16));
        w.push(s_mov_zero(3));
        w.extend_from_slice(&s_load_x8_off(8, 2, 0));
        w.extend_from_slice(&s_load_x8_off(24, 2, 32));
        w.extend_from_slice(&s_load_x4_off(20, 2, 64));
        for (i, &sw) in samp.iter().enumerate() {
            w.extend_from_slice(&s_mov_lit(16 + i as u8, sw));
        }
        w.push(0x7E00_02F0 | (2 << 17));
        w.push(0x7E00_02F0 | (3 << 17));
        w.extend_from_slice(&sample_lz(4, 8));
        if with_barrier {
            w.push(0xBF8A_0000);
        }
        w.extend_from_slice(&sample_lz(5, 24));
        w.push(v_add_f32(4, 4, 5));
        w.extend_from_slice(&buf_store);
        w.push(0xBF81_0000);
        w
    };

    let (batched, atomics, wave_ops) = build_and_count(&make(false));
    assert_eq!((atomics, wave_ops), (2, 1), "same-block uniform marks share one wave guard");
    assert!(batched.root_uavs.contains(&SLOT_SAMPLED));
    let (_, atomics_b, wave_ops_b) = build_and_count(&make(true));
    assert_eq!((atomics_b, wave_ops_b), (2, 2), "s_barrier flushes queued marks before the barrier");

    let first = [[1.0f32, 0.0, 0.0, 1.0]];
    let second = [[2.0f32, 0.0, 0.0, 1.0]];
    let views = [
        View::Texture(1, 1, &first),
        View::Texture(1, 1, &second),
        View::RawUav(1),
    ];
    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else { continue };
        let (root, pso) = host.compute_pipeline(&batched).expect("compute_pipeline");
        let ud = vec![0u32; batched.user_data_dwords().max(1) as usize];
        let readbacks = host
            .dispatch(
                &root,
                &pso,
                &Dispatch {
                    roots: vec![(0, Root::Constants(ud)), (1, Root::Uav(vec![0u32; 4]))],
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                },
            )
            .unwrap_or_else(|e| panic!("{label}: dispatch failed: {e}"));
        assert_eq!(f32::from_bits(readbacks[0][0]), 3.0, "{label}: texture sum mismatch");
        let marks = readbacks.last().expect("SLOT_SAMPLED readback");
        assert_eq!(
            marks[0] & 0b11,
            0b11,
            "{label}: batched single wave guard must mark both slot 0 and slot 1"
        );
    }
}

#[test]
fn sampled_marks_restore_early_depth_only_when_safe_in_pixel_shaders() {
    use super::bitcode::census;
    use super::container::SigElement;
    use super::shader::SLOT_SAMPLED;

    let s_mov_lit = |dst: u8, lit: u32| [0xBE80_03FF | (dst as u32) << 16, lit];
    let s_mov_zero = |dst: u8| 0xBE80_0380 | (dst as u32) << 16;
    let s_load_x8_off = |dst: u8, base: u8, off: u32| {
        [
            0x3D << 26 | 0x03 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | off,
        ]
    };
    let s_load_x4_off = |dst: u8, base: u8, off: u32| {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25 | off,
        ]
    };
    let sample_lz = |vdst: u8, tsr_base: u8| -> [u32; 2] {
        [
            0x3C << 26 | 0x21 << 18 | 1 << 8 | 1 << 3,
            (16u32 >> 2) << 21 | (tsr_base as u32 >> 2) << 16 | (vdst as u32) << 8 | 2,
        ]
    };
    let v_add_f32 = |vdst: u8, vsrc0: u8, vsrc1: u8| -> u32 {
        0x06 << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (256 + vsrc0 as u32)
    };
    let exp_mrt0_done = [0xF800_180Fu32, 0x0404_0404];
    let buf_store: [u32; 2] = [0x38 << 26 | 0x1C << 18, 0x80 << 24 | (20u32 >> 2) << 16 | 4 << 8];
    let buf_load: [u32; 2] = [0x38 << 26 | 0x0C << 18, 0x80 << 24 | (20u32 >> 2) << 16 | 5 << 8];
    let samp: [u32; 4] = [0x0000_0092, 0x00C0_0000, 0x1850_0000, 0];
    const EARLY_Z: u32 = 1 << 4;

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
    let depth_out = SigElement {
        name: "SV_Depth".into(),
        index: 0,
        kind: 17,
        comp: 9,
        interp: 0,
        row: None,
        col: 0,
        cols: 1,
        usage: 1,
        half: false,
    };

    let lower_ps = |words: &[u32], db_shader_control: u32, outputs: Vec<SigElement>, marks: bool, pixel_mask: bool, with_uav: bool| {
        let mut used = vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 16,
            user_data: 0,
            slot: 0,
        }];
        if with_uav {
            used.push(UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 16,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            });
        }
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 1,
                    slot: 1,
                },
            ],
            used,
            io: StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, false, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
        let io = io::raise(&p, &native).expect("io::raise");
        super::EARLY_DEPTH_FOR_TESTS.with(|c| c.set(Some(false)));
        super::lower::SAMPLED_MARKS_HERE.set(Some(marks));
        let run_lower = || {
            census::counting(|| {
                lower::lower(&lower::Parts {
                    native: &native,
                    p: &p,
                    st: &st,
                    io: &io,
                    res: &res,
                    inputs: Vec::new(),
                    outputs,
                    prims: Vec::new(),
                    mesh_stride: 0,
                })
            })
            .expect("lower")
        };
        let lowered = if pixel_mask {
            super::with_pixel_mask(run_lower)
        } else {
            run_lower()
        };
        super::lower::SAMPLED_MARKS_HERE.set(None);
        super::EARLY_DEPTH_FOR_TESTS.with(|c| c.set(None));
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            v.validate(&mut lowered.dxil.clone()).expect("DXIL validation failed");
        }
        let c = census::take(&lowered.dxil).expect("census");
        let atomics = c.counts[census::KINDS.iter().position(|&k| k == "atomic").unwrap()];
        let wave_ops = c.counts[census::KINDS.iter().position(|&k| k == "wave_op").unwrap()];
        let static_samplers = lowered
            .samplers
            .iter()
            .map(|&words| super::sampler::StaticSampler::from_words(words))
            .collect();
        let shader = HostShader {
            ray_queries: Default::default(),
            stage: HwStage::Ps,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers,
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: Vec::new(),
        };
        (shader, lowered.early_depth, lowered.has_abort, atomics, wave_ops)
    };

    let ps_preamble = || {
        let mut w = Vec::new();
        w.push(0xBE80_0300 | (2 << 16));
        w.push(s_mov_zero(3));
        w.extend_from_slice(&s_load_x8_off(8, 2, 0));
        w.extend_from_slice(&s_load_x8_off(24, 2, 32));
        for (i, &sw) in samp.iter().enumerate() {
            w.extend_from_slice(&s_mov_lit(16 + i as u8, sw));
        }
        w.push(0x7E00_02F0 | (2 << 17));
        w.push(0x7E00_02F0 | (3 << 17));
        w
    };

    let mut opaque = ps_preamble();
    opaque.extend_from_slice(&sample_lz(4, 8));
    opaque.extend_from_slice(&sample_lz(5, 24));
    opaque.push(v_add_f32(4, 4, 5));
    opaque.extend_from_slice(&exp_mrt0_done);
    opaque.push(0xBF81_0000);
    let (opaque_ps, early, has_abort, atomics, wave_ops) =
        lower_ps(&opaque, EARLY_Z, vec![target.clone()], true, false, false);
    assert_eq!(
        (early, has_abort, opaque_ps.root_uavs.contains(&SLOT_SAMPLED), atomics, wave_ops),
        (true, false, true, 2, 1)
    );
    assert!(lower_ps(&opaque, 3 << 4, vec![target.clone()], true, false, false).1);
    assert!(lower_ps(&opaque, 1 << 12, vec![target.clone()], true, false, false).1);
    assert!(!lower_ps(&opaque, 0, vec![target.clone()], true, false, false).1);
    assert!(!lower_ps(&opaque, 2 << 4, vec![target.clone()], true, false, false).1);
    let (off_ps, early_off, _, atomics_off, wave_ops_off) =
        lower_ps(&opaque, EARLY_Z, vec![target.clone()], false, false, false);
    assert_eq!((early_off, off_ps.root_uavs.contains(&SLOT_SAMPLED), atomics_off, wave_ops_off), (false, false, 0, 0));

    let mut looped = ps_preamble();
    looped.extend_from_slice(&sample_lz(4, 8));
    let head = looped.len();
    looped.push(0xBF00_8001);
    let exit_br = looped.len();
    looped.push(0);
    looped.push(v_add_f32(4, 4, 4));
    let rel = (head as isize - (looped.len() as isize + 1)) as i16 as u16;
    looped.push(0xBF82_0000 | u32::from(rel));
    let done_pc = looped.len();
    looped[exit_br] = 0xBF85_0000 | ((done_pc - exit_br - 1) as u32 & 0xFFFF);
    looped.extend_from_slice(&exp_mrt0_done);
    looped.push(0xBF81_0000);
    let (looped_ps, early, has_abort, atomics, wave_ops) =
        lower_ps(&looped, EARLY_Z, vec![target.clone()], true, false, false);
    assert!(has_abort, "unconditional back-edge loop must emit abort_block with dx.op.discard");
    assert_eq!((early, looped_ps.root_uavs.contains(&SLOT_SAMPLED), atomics, wave_ops), (true, true, 1, 1));

    let _one = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else { continue };
        for (name, ps) in [("opaque", &opaque_ps), ("looped", &looped_ps)] {
            let vs = super::host::stub_vs(ps).expect("stub_vs");
            host.pipeline(&vs, ps)
                .unwrap_or_else(|e| panic!("{label} {name} graphics PSO failed: {e}"));
        }
    }

    for bit in [1 << 6, 1 << 7, 1 << 9, 1 << 10, 1 << 13, 2 << 13, 3 << 13, 1 << 15] {
        assert!(
            !lower_ps(&opaque, EARLY_Z | bit, vec![target.clone()], true, false, false).1,
            "db_shader_control bit {bit:#x} must suppress forced Early-Z"
        );
    }

    assert!(!lower_ps(&opaque, EARLY_Z, vec![target.clone()], true, true, false).1);

    assert!(!lower_ps(&opaque, EARLY_Z, vec![target.clone(), depth_out], true, false, false).1);

    let mut discarding = ps_preamble();
    discarding.extend_from_slice(&sample_lz(4, 8));
    discarding.push(0xBF00_8001);
    let br = discarding.len();
    discarding.push(0);
    discarding.extend_from_slice(&exp_mrt0_done);
    discarding.push(0xBF81_0000);
    let kill_pc = discarding.len();
    discarding.push(0xBF81_0000);
    discarding[br] = 0xBF85_0000 | ((kill_pc - br - 1) as u32 & 0xFFFF);
    assert!(!lower_ps(&discarding, EARLY_Z, vec![target.clone()], true, false, false).1);

    let mut with_uav = ps_preamble();
    with_uav.extend_from_slice(&s_load_x4_off(20, 2, 64));
    with_uav.extend_from_slice(&sample_lz(4, 8));
    with_uav.extend_from_slice(&buf_store);
    with_uav.extend_from_slice(&exp_mrt0_done);
    with_uav.push(0xBF81_0000);
    assert!(!lower_ps(&with_uav, EARLY_Z, vec![target.clone()], true, false, true).1);

    let mut ro_uav = ps_preamble();
    ro_uav.extend_from_slice(&s_load_x4_off(20, 2, 64));
    ro_uav.extend_from_slice(&sample_lz(4, 8));
    ro_uav.extend_from_slice(&buf_load);
    ro_uav.push(v_add_f32(4, 4, 5));
    ro_uav.extend_from_slice(&exp_mrt0_done);
    ro_uav.push(0xBF81_0000);
    assert!(!lower_ps(&ro_uav, EARLY_Z, vec![target], true, false, true).1);
}
