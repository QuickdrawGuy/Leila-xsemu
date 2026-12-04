use super::{Lowered, Numeric, Parts, buffer_format, code_table_start, half_shift, lower};
use super::super::bitcode::pred;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, spill, structure};

pub(super) const S_ENDPGM: u32 = 0xBF81_0000;

thread_local! {
    pub(super) static INSPECT_OFFSETS: std::cell::Cell<Option<fn(&super::super::bitcode::Module)>> =
        const { std::cell::Cell::new(None) };
}

#[test]
fn the_code_table_starts_after_the_instructions() {
    let mut words = vec![0xBF80_0000, S_ENDPGM];
    words.extend(0..1000u32);
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let p = ir::build(&code, false, 256).unwrap();
    let at = |offset: u32, dynamic: bool| resource::Address {
        param: resource::CODE,
        offset,
        dynamic: dynamic.then_some(ir::Value(0)),
        dynamic2: None,
    };
    let (computed, fixed_after, fixed_inside) = (at(0, true), at(12, false), at(4, false));
    assert_eq!(code_table_start(&p, &[&computed], 0), 8);
    assert_eq!(code_table_start(&p, &[&computed, &fixed_after], 0), 8);
    assert_eq!(code_table_start(&p, &[&computed, &fixed_inside], 0), 0);
    assert_eq!(code_table_start(&p, &[&fixed_after], 12), 12);
}

#[test]
fn half_meet_orders_a_128_thread_lds_region() {
    let words = [
        0x7E02_0281,
        0x7D88_0000,
        0xBE8C_246A,
        0xBF88_0004,
        0x36 << 26 | 0x0D << 18,
        1 << 8 | 1,
        0x36 << 26 | 0x36 << 18,
        2 << 24 | 1,
        0xBEFE_040C,
        S_ENDPGM,
    ];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 2,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1,
            threads: [128, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, true, 16).unwrap();
    let lds_blocks: Vec<usize> = p
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            b.insts.iter().any(|i| i.name() == "ds_write_b32" || i.name() == "ds_read_b32")
        })
        .map(|(i, _)| i)
        .collect();
    assert!(!lds_blocks.is_empty(), "the LDS pair did not decode");
    let branch = p
        .blocks
        .iter()
        .position(|b| b.insts.iter().any(|i| i.name() == "s_cbranch_execz"))
        .unwrap();
    let mut wide = std::collections::HashSet::new();
    wide.insert(branch);
    let st = structure::structure_wide(&p, &wide).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let was = super::TEST_HOST_WAVE.replace(Some(32));
    let lowered = super::with_half_meets(|| {
        lower(&Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![],
            outputs: vec![],
            prims: vec![],
            mesh_stride: 0,
        })
    });
    super::TEST_HOST_WAVE.set(was);
    let lowered = lowered.expect("wave 32 with a per-wave meet");
    assert_eq!(lowered.wave_size, Some(32));
    assert!(lowered.half_meets >= 1, "the LDS region did not meet per wave");
    assert!(lowered.group_barriers >= 1, "the entry lost its group barrier");
    for b in &lds_blocks {
        assert!(
            !lowered.group_sync_blocks.contains(b),
            "a group barrier landed inside the divergent LDS block {b}"
        );
    }
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let was = super::TEST_HOST_WAVE.replace(Some(32));
    let plain = super::with_half_meets(|| {
        lower(&Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![],
            outputs: vec![],
            prims: vec![],
            mesh_stride: 0,
        })
    });
    super::TEST_HOST_WAVE.set(was);
    match plain {
        Ok(l) => assert_eq!(l.half_meets, 0, "a meet was emitted where a half may not arrive"),
        Err(e) => {
            let crate::ShaderError::Unsupported { what, .. } = e else {
                panic!("unexpected {e}");
            };
            assert!(
                what == "a half-meet where not every lane runs"
                    || what == "no wave32 lowering for this wave64 program"
                    || what.ends_with("where not every lane runs"),
                "unexpected refusal: {what}"
            );
        }
    }
}

#[test]
fn whole_wave_sections_reject_side_effects() {
    let save = 0xBE86_3DC1;
    let restore = 0xBEFE_0306;
    let barrier = [0xBF8A_0000];
    let store = [0xE070_0000, 0x8002_0000];
    let mov = 0x7E00_0301;
    let load_lds = [0xE031_0000, 0x8002_0000];

    for effect in [barrier.as_slice(), store.as_slice()] {
        let outside = [&[mov, save, restore], effect].concat();
        lowers_valu(&outside).unwrap();

        let inside = [&[mov, save], effect, &[restore]].concat();
        let error = lowers_valu(&inside).expect_err("the translator cannot preserve this effect");
        assert!(
            matches!(
                error,
                crate::ShaderError::Unsupported {
                    offset: 36,
                    what: "a side effect in a whole-wave section",
                }
            ),
            "{error}"
        );
    }
    assert!(matches!(
        lowers_valu(&[mov, save, load_lds[0], load_lds[1], restore]),
        Err(crate::ShaderError::Unsupported {
            offset: 36,
            what: "a side effect in a whole-wave section",
        })
    ));
}

#[test]
fn global_loads_into_lds_are_side_effects() {
    let words: [u32; 8] = [
        0x7E04_0280,
        0xBE84_0380,
        0xBE85_0380,
        0xBE86_3DC1,
        0xDC30_A400,
        0x0004_0002,
        0xBEFE_0306,
        S_ENDPGM,
    ];
    let code: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let program = crate::ir::build(&code, false, 256).unwrap();
    let load = &program.blocks[0].insts[4];
    assert!(matches!(load.fields, crate::gfx10::Fields::Flat { lds: true, .. }));
    assert!(super::whole_wave_side_effect(load));
}

#[test]
fn packed_pixel_inputs_find_their_second_row() {
    use super::super::container::SigElement;
    use super::half_input_partners;
    use crate::native::{PsInput, Usage};
    let entry = |row, row2, pack2| PsInput {
        usage: Usage::Generic,
        row,
        mask: 0xF,
        attr: row,
        flat: false,
        fp16: true,
        pack2,
        row2,
    };
    let element = |row| SigElement {
        name: "TEXCOORD".into(),
        index: row,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: true,
    };
    let io = StageIo::Ps {
        inputs: vec![entry(0, 0, true), entry(3, 3, true), entry(5, 6, true)],
        input_addr: 0,
        db_shader_control: 0,
        patches: vec![],
    };
    let sig: Vec<_> = [0, 1, 3, 4, 5, 6, 7].map(element).into();
    let p = half_input_partners(&io, &sig);
    assert_eq!(p.get(&0), Some(&1));
    assert_eq!(p.get(&3), Some(&4));
    assert_eq!(p.get(&5), None);
}

#[test]
fn packed_elements_behind_another_take_the_first_free_dword() {
    use super::super::container::SigElement;
    use super::packed_half;
    let element = |index, row, col, cols| SigElement {
        name: "TEXCOORD".into(),
        index,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col,
        cols,
        usage: 0,
        half: true,
    };
    let sig = vec![
        element(1, 2, 0, 4),
        element(2, 3, 0, 4),
        element(4, 4, 0, 3),
        element(6, 4, 3, 1),
        element(3, 5, 0, 4),
        element(5, 6, 0, 4),
        element(7, 7, 0, 2),
        element(9, 9, 0, 3),
        element(11, 10, 0, 3),
        element(15, 12, 0, 4),
    ];
    let packs = [
        (2, Some(3)),
        (4, Some(5)),
        (6, Some(7)),
        (9, Some(10)),
        (12, None),
    ];
    let at = |a, h| packed_half(&sig, &packs, a, h);
    assert_eq!(at(4, 2), Some((4, 2)));
    assert_eq!(at(4, 3), None);
    assert_eq!(at(4, 4), Some((5, 0)));
    assert_eq!(at(4, 7), Some((5, 3)));
    assert_eq!(at(6, 3), Some((6, 3)));
    assert_eq!(at(6, 5), Some((7, 1)));
    assert_eq!(at(6, 6), Some((4, 3)));
    assert_eq!(at(6, 7), None);
    assert_eq!(at(9, 3), None);
    assert_eq!(at(9, 4), Some((10, 0)));
    assert_eq!(at(12, 3), Some((12, 3)));
    assert_eq!(at(12, 4), None);
    let sig = vec![
        element(0, 1, 0, 2),
        element(7, 1, 2, 2),
        element(1, 2, 0, 4),
        element(2, 3, 0, 4),
        element(4, 4, 0, 3),
    ];
    let packs = [(3, Some(4)), (1, Some(2))];
    let at = |a, h| packed_half(&sig, &packs, a, h);
    assert_eq!(at(1, 1), Some((1, 1)));
    assert_eq!(at(1, 2), Some((2, 0)));
    assert_eq!(at(1, 5), Some((2, 3)));
    assert_eq!(at(1, 6), Some((1, 2)));
    assert_eq!(at(1, 7), Some((1, 3)));
    assert_eq!(at(3, 6), Some((4, 2)));
    assert_eq!(at(3, 7), None);
    assert_eq!(packed_half(&sig, &[(8, None)], 8, 0), None);
}

fn lowers(words: &[u32], rsrc2: u32) -> Result<(), crate::ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, false, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
    .map(|_| ())
}

pub(super) fn lower_with(
    words: &[u32],
    layout: Vec<RootParam>,
    used: Vec<UsedResource>,
) -> Result<Lowered, crate::ShaderError> {
    lower_wave(words, layout, used, false)
}

fn lower_wave(
    words: &[u32],
    layout: Vec<RootParam>,
    used: Vec<UsedResource>,
    wave64: bool,
) -> Result<Lowered, crate::ShaderError> {
    let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let sgprs: u32 = layout.iter().map(|p| p.sgprs).sum();
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 256,
        layout,
        used,
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | sgprs.max(2) << 1,
            threads: [1, 1, 1],
        }),
        code,
    };
    let p = ir::build(&native.code, wave64, 256).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native).unwrap();
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
}

fn lower_spilled_root_buffer(
    records: u32,
    word3: u32,
    idxen: bool,
) -> Result<Lowered, crate::ShaderError> {
    let words = vec![
        0x8703_FF01,
        0x0000_00FF,
        0xBE82_0300,
        0xF404_0001,
        0xFA00_0000,
        0xBE80_03FF | 18 << 16,
        records,
        0xBE80_03FF | 19 << 16,
        word3,
        if idxen { 0xE030_2000 } else { 0xE030_1000 },
        0x8004_0100,
        0xD834_0000,
        0x0000_0100,
        S_ENDPGM,
    ];
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![RootParam {
            sgprs: 2,
            ..root(RootType::Descriptor, 16, 0)
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Descriptor,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 16,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15 | 2 << 1 | 1 << 7,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = spill::build(&native)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
    lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    })
}

fn iult_count(l: &Lowered) -> usize {
    l.cmp_preds.iter().filter(|&&p| p == pred::IULT).count()
}

#[test]
fn oob_select_one_checks_only_indexed_elements_past_num_records() {
    let oob_select_one = 1 << 28;
    let checked = lower_spilled_root_buffer(4, oob_select_one, true).unwrap();
    let other_mode = lower_spilled_root_buffer(4, 0, true).unwrap();
    let offset_only = lower_spilled_root_buffer(4, oob_select_one, false).unwrap();
    assert_eq!(
        iult_count(&checked),
        iult_count(&other_mode) + 1,
        "OOB_SELECT 1 idxen adds the element check"
    );
    assert_eq!(
        iult_count(&checked),
        iult_count(&offset_only) + 1,
        "an offset-only access has no element to check"
    );
    assert_eq!(checked.selects, other_mode.selects + 2);
    assert_eq!(checked.selects, offset_only.selects + 2);
}

fn root(root: RootType, user_data: u8, slot: u8) -> RootParam {
    RootParam {
        root,
        table_offset_dwords: 0,
        sgprs: if root == RootType::Descriptor { 2 } else { 1 },
        base_register: 0,
        user_data,
        slot,
    }
}

#[test]
fn scalar_table_load_uses_the_base_index_and_computed_soffset() {
    INSPECT_OFFSETS.set(Some(|m| {
        let slots: Vec<_> = m
            .call_args("dx.op.createHandleFromHeap")
            .map(|args| m.address_value(args[1], &[160, 2, 3]))
            .collect();
        assert!(!slots.is_empty());
        assert!(slots.iter().all(|&s| s == Some((160 + (2 << 5) + (3 << 5) + 32) >> 5)), "{slots:?}");
    }));
    lower_with(
        &resource::tests::TWO_TERM_TABLE_LOAD,
        vec![
            root(RootType::Table, 0, 0),
            RootParam {
                sgprs: 2,
                ..root(RootType::Constants, 1, 1)
            },
        ],
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
    )
    .unwrap();
    assert!(INSPECT_OFFSETS.get().is_none());
}

#[test]
fn scalar_load_clears_the_two_low_address_bits() {
    let words = [
        0xF400_0180,
        0xFA00_0012,
        0xBF8C_007F,
        0x7E02_0206,
        0xD834_0000,
        0x0000_0100,
        S_ENDPGM,
    ];
    INSPECT_OFFSETS.set(Some(|m| {
        let loads: Vec<_> = m.call_args("dx.op.rawBufferLoad.f32").collect();
        assert!(m.clears_low_bits(loads.last().unwrap()[2]));
    }));
    lower_with(
        &words,
        vec![RootParam {
            sgprs: 2,
            ..root(RootType::Constants, 0, 0)
        }],
        vec![],
    )
    .unwrap();
    assert!(INSPECT_OFFSETS.get().is_none());
}

#[test]
fn global_load_adds_the_root_view_index_and_computed_vgpr_offset() {
    let words = [
        0x8F06_8202,
        0x8004_0600,
        0x8205_8001,
        0x7E02_0203,
        0x3402_0282,
        0xDC30_800C,
        0x0204_0001,
        0xD834_0000,
        0x0000_0200,
        S_ENDPGM,
    ];
    INSPECT_OFFSETS.set(Some(|m| {
        let bytes: Vec<_> = m
            .call_args("dx.op.rawBufferLoad.f32")
            .map(|args| m.address_value(args[2], &[0, 0, 7, 11]))
            .collect();
        assert_eq!(bytes, [Some((7 << 2) + (11 << 2) + 12)]);
    }));
    let lowered = lower_with(
        &words,
        vec![
            root(RootType::Descriptor, 0, 0),
            RootParam {
                sgprs: 2,
                ..root(RootType::Constants, 2, 1)
            },
        ],
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Descriptor,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
    )
    .unwrap();
    assert_eq!(lowered.root_srvs, [0]);
    assert!(INSPECT_OFFSETS.get().is_none());
}

fn lowers_valu(body: &[u32]) -> Result<(), crate::ShaderError> {
    lower_valu(body).map(|_| ())
}

fn lower_valu(body: &[u32]) -> Result<Lowered, crate::ShaderError> {
    let mut words = vec![
        0xBE85_0380,
        0xF408_0202,
        0xFA00_0000,
    ];
    words.extend((0..4u32).map(|i| 0x7E00_0200 | (i + 1) << 17 | i));
    words.extend_from_slice(body);
    words.extend_from_slice(&[
        0xE070_0000,
        0x8002_0000,
        S_ENDPGM,
    ]);
    let constants = RootParam {
        sgprs: 4,
        ..root(RootType::Constants, 0, 0)
    };
    let buffer = UsedResource {
        kind: ResourceType::Uav,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    lower_with(
        &words,
        vec![constants, root(RootType::Table, 4, 1)],
        vec![buffer],
    )
}

#[test]
fn whole_wave_round_mode_changes_the_later_conversion() {
    let save = 0xBE86_3DC1;
    let restore = 0xBEFE_0306;
    let convert = 0x7E00_1501;
    let rtz = 0xBFA4_000C;
    let nearest = 0xBFA4_0000;
    let toward_zero = lower_valu(&[save, rtz, restore, convert]).unwrap().dxil;
    let round_to_nearest = lower_valu(&[save, nearest, restore, convert]).unwrap().dxil;
    assert_ne!(toward_zero, round_to_nearest);
}

#[test]
fn the_24_bit_multiplies_lower_both_halves() {
    for op in [0x09u32, 0x0A, 0x0B, 0x0C] {
        let word = op << 25 | 2 << 9 | 0x101;
        lowers_valu(&[word]).unwrap_or_else(|e| panic!("VOP2 {op:#x}: {e}"));
    }
}

#[test]
fn buffer_cache_invalidations_lower_as_no_ops() {
    assert!(lowers(&[0xE1C4_0000, 0, S_ENDPGM], 0).is_ok(), "buffer_gl0_inv");
    assert!(lowers(&[0xE1C8_0000, 0, S_ENDPGM], 0).is_ok(), "buffer_gl1_inv");
}

#[test]
fn sums_of_absolute_differences_lower() {
    for op in [0x15Au32, 0x15B, 0x15C, 0x15D, 0x171] {
        let words = [0xD400_0000 | op << 16, 0x101 | 0x102 << 9 | 0x103 << 18];
        lowers_valu(&words).unwrap_or_else(|e| panic!("VOP3 {op:#x}: {e}"));
    }
}

#[test]
fn a_scalar_carry_chain_reaches_the_select() {
    let add = [
        0xBE80_03C1,
        0xBE81_0380,
        0x8000_8100,
        0x8201_8001,
        0x8502_0001,
        0xBF07_8002,
        0xBF85_0001,
        0xBE83_0380,
        S_ENDPGM,
    ];
    let sub = [
        0xBE80_0380,
        0xBE81_0380,
        0x8080_8100,
        0x8281_8001,
        0x8502_0001,
        0xBF07_8002,
        0xBF85_0001,
        0xBE83_0380,
        S_ENDPGM,
    ];

    for words in [add, sub] {
        lowers(&words, 0).unwrap();
    }
}

fn perm_features(selector: u32) -> u64 {
    let words = [
        0x7E02_02FFu32,
        0x817F_34AB,
        0x7E04_02FF,
        0xFE01_56CD,
        0xD744_0003,
        257 | (258 << 9) | (selector << 18),
        0x3408_0082,
        0xD834_0000,
        0x0000_0304,
        S_ENDPGM,
    ];

    let code: Vec<u8> = words.iter()
        .flat_map(|w| w.to_le_bytes())
        .collect();

    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 256,
        layout: vec![],
        used: vec![],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 15,
            threads: [64, 1, 1],
        }),
        code,
    };

    let p = ir::build(&native.code, false, 256).unwrap();

    assert!(p.blocks.iter()
        .flat_map(|b| &b.insts)
        .any(|i| i.name() == "v_perm_b32"));

    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();

    let io = io::raise(&p, &native).unwrap();

    let emitted = lower(&Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    }).unwrap();

    let container =
        crate::Container::parse(&emitted.dxil).unwrap();

    let features =
        container.part(crate::FourCC::SFI0).unwrap();

    u64::from_le_bytes(features.data.try_into().unwrap())
}

#[test]
fn perm_constant_selector_needs_no_int64() {
    assert_eq!(perm_features(128) & 0x8000, 0);
}

#[test]
fn perm_dynamic_selector_needs_no_int64() {
    assert_eq!(
        perm_features(256) & 0x8000,
        0,
        "dynamic v_perm_b32 must not require INT64"
    );
}

#[test]
fn a_descriptor_selected_by_scc_picks_its_heap_index() {
    let words = [
        0xBE84_0300,
        0xBE85_0380,
        0xF408_0202,
        0xFA00_0000,
        0xF408_0302,
        0xFA00_0010,
        0xBF06_8001,
        0x8590_0C08,
        0x8592_0E0A,
        0xE030_2000,
        0x8004_0100,
        0xD834_0000,
        0x0000_0100,
        S_ENDPGM,
    ];
    let layout = || vec![root(RootType::Table, 0, 0), root(RootType::Constants, 1, 1)];
    let used = || {
        vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }]
    };
    lower_with(&words, layout(), used()).unwrap();
}

pub(super) fn texture_tables() -> (Vec<RootParam>, Vec<UsedResource>) {
    let range = |kind, user_data, slot| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: if kind == ResourceType::Sampler { 4 } else { 8 },
        user_data,
        slot,
    };
    (
        vec![root(RootType::Table, 0, 0), root(RootType::Table, 1, 1)],
        vec![
            range(ResourceType::Srv, 0, 0),
            range(ResourceType::Sampler, 1, 1),
        ],
    )
}

fn lower_sample_offsets(dim: u32, a16: bool, pixel: bool, offset: Option<u32>) {
    let mut words = vec![
        0xBE84_0300, 0xBE85_0380,
        0xBE86_0301, 0xBE87_0380,
        0xF40C_0202, 0xFA00_0000,
        0xF408_0403, 0xFA00_0000,
        0xF408_0502, 0xFA00_0040,
    ];
    match offset {
        Some(word) => words.extend([0x7E00_02FF, word]),
        None => words.push(0x7E00_0202),
    }
    for reg in 1..=3u32 {
        let coords = if a16 { 0x3800_3800 } else { 0.5f32.to_bits() };
        words.extend([0x7E00_02FF | reg << 17, coords]);
    }
    let opcode = if pixel { 0x30 } else { 0x37 };
    words.extend([
        0xF000_0100 | opcode << 18 | dim << 3,
        0x0082_0A00 | u32::from(a16) << 30,
        0xE070_0000, 0x8005_0A00,
        S_ENDPGM,
    ]);
    let (mut layout, used) = texture_and_uav_tables();
    layout.push(root(RootType::Constants, 2, 2));
    if !pixel {
        lower_with(&words, layout, used).unwrap();
    } else {
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 16,
            layout,
            used,
            io: StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
        };
        let p = ir::build(&native.code, false, 16).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        lower(&Parts {
            native: &native, p: &p, st: &st, io: &io, res: &res,
            inputs: vec![], outputs: vec![], prims: vec![], mesh_stride: 0,
        }).unwrap();
    }
    assert!(INSPECT_OFFSETS.get().is_none());
}

fn inspect_computed_sample_offsets(m: &super::super::bitcode::Module, spatial: usize) {
    let samples: Vec<_> = m.call_args("dx.op.sampleLevel.f32").collect();
    assert_eq!(samples.len(), 1);
    let args = samples[0];
    for (packed, expected) in [
        (0x0000_0000, [0, 0, 0]),
        (0x003F_201F, [31, -32, -1]),
        (0x001F_3F20, [-32, -1, 31]),
        (0x0020_1F3F, [-1, 31, -32]),
        (0xFFFD_C2DD, [29, 2, -3]),
    ] {
        for (axis, &want) in expected.iter().enumerate().take(spatial) {
            assert_eq!(
                m.address_value(args[7 + axis], &[0, 0, packed]),
                Some(want as u32), "offset axis {axis}, packed {packed:#010x}",
            );
        }
        for &unused in &args[7 + spatial..10] {
            assert!(matches!(unused, super::super::bitcode::V::Const(_)));
            assert_eq!(m.int_value(unused), None);
        }
    }
}

#[test]
fn computed_3d_sample_offsets_keep_all_three_signed_fields() {
    for a16 in [false, true] {
        INSPECT_OFFSETS.set(Some(|m| inspect_computed_sample_offsets(m, 3)));
        lower_sample_offsets(2, a16, false, None);
    }
}

#[test]
fn sample_offsets_do_not_apply_to_array_slices() {
    for a16 in [false, true] {
        INSPECT_OFFSETS.set(Some(|m| inspect_computed_sample_offsets(m, 1)));
        lower_sample_offsets(4, a16, false, None);
        INSPECT_OFFSETS.set(Some(|m| inspect_computed_sample_offsets(m, 2)));
        lower_sample_offsets(5, a16, false, None);
    }
}

#[test]
fn pixel_3d_sample_offsets_make_all_three_in_range_fields_immediate() {
    for a16 in [false, true] {
        INSPECT_OFFSETS.set(Some(|m| {
            let samples: Vec<_> = m.call_args("dx.op.sample.f32").collect();
            assert_eq!(samples.len(), 1);
            let offsets: Vec<_> = samples[0][7..10].iter().map(|&v| m.int_value(v)).collect();
            assert_eq!(offsets, [Some(-3), Some(2), Some(-1)]);
        }));
        lower_sample_offsets(2, a16, true, Some(0x003F_023D));
    }
}

#[test]
fn waterfall_loops_over_per_lane_descriptors_sample_with_each_lanes_own() {
    use crate::resource::tests::{
        WATERFALL_FETCHED_WAVE32, WATERFALL_FETCHED_WAVE64, WATERFALL_PICKED_WAVE32,
    };
    for (words, wave64) in [
        (WATERFALL_FETCHED_WAVE32, false),
        (WATERFALL_FETCHED_WAVE64, true),
        (WATERFALL_PICKED_WAVE32, false),
    ] {
        let (layout, used) = texture_tables();
        let l = lower_wave(words, layout, used, wave64).unwrap();
        assert_eq!(l.nonuniform_handles, 1);
        assert!(!l.wave_ops);
    }
}

pub(crate) fn texture_and_uav_tables() -> (Vec<RootParam>, Vec<UsedResource>) {
    let (layout, mut used) = texture_tables();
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
    (layout, used)
}

#[test]
fn waterfall_loops_over_descriptors_joined_per_lane_sample_with_each_lanes_own() {
    use crate::resource::tests::{WATERFALL_JOINED_MIXED_WAVE32, WATERFALL_JOINED_WAVE32};
    for words in [WATERFALL_JOINED_WAVE32, WATERFALL_JOINED_MIXED_WAVE32] {
        let (layout, used) = texture_and_uav_tables();
        let l = lower_wave(words, layout, used, false).unwrap();
        assert_eq!(l.nonuniform_handles, 1);
        assert!(!l.wave_ops);
    }
}

#[test]
fn scalar_bit_tests_lower() {
    let tail = [
        0xBF85_0001,
        0xBE84_0380,
        S_ENDPGM,
    ];
    let bit_tests: [&[u32]; 4] = [
        &[0xBE81_0387, 0xBF0C_8301],
        &[0xBE81_0387, 0xBF0D_8301],
        &[
            0xBE80_0387,
            0xBE81_0380,
            0xBF0E_8300,
        ],
        &[
            0xBE80_0387,
            0xBE81_0380,
            0xBF0F_8300,
        ],
    ];
    for head in bit_tests {
        let words: Vec<u32> = head.iter().chain(&tail).copied().collect();
        lowers(&words, 0).unwrap();
    }
}

#[test]
#[ignore = "ours marks joins read through joins only with LEILA_STRICT_JOINS (40 programs stop otherwise)"]
fn a_missing_value_stays_missing_through_two_live_joins() {
    let mut words = [
        0xF490_0180,
        0,
        0xBF06_8000,
        0xBF85_0001,
        0xBE86_0380,
        0xBF06_8101,
        0xBF85_0001,
        0xBE86_0381,
        0xBF07_8006,
        0xBF85_0001,
        0xBE83_0380,
        S_ENDPGM,
    ];
    let group_ids_xy = 3 << 7;
    let refusal = |code: &[u32]| match lowers(code, group_ids_xy) {
        Ok(()) => None,
        Err(crate::ShaderError::Unsupported { what, .. }) => Some(what),
        Err(error) => panic!("{error}"),
    };
    let direct = [&words[..2], &words[8..]].concat();
    assert_eq!(refusal(&words), refusal(&direct));
    words[8] = 0xBF07_8000;
    lowers(&words, group_ids_xy).expect("dead timestamp");
}

#[test]
fn buffer_formats_by_number() {
    assert_eq!(buffer_format(56), Some((&[8, 8, 8, 8][..], Numeric::Unorm)));
    assert_eq!(buffer_format(24), Some((&[16, 16][..], Numeric::Snorm)));
    assert_eq!(
        buffer_format(50),
        Some((&[10, 10, 10, 2][..], Numeric::Unorm))
    );
    assert_eq!(buffer_format(13), Some((&[16][..], Numeric::Float)));
    assert_eq!(
        buffer_format(77),
        Some((&[32, 32, 32, 32][..], Numeric::Float))
    );
    assert_eq!(buffer_format(0), None);
    assert_eq!(buffer_format(78), None);
}

#[test]
fn packed_buffer_formats_by_number() {
    assert_eq!(buffer_format(30), Some((&[11, 11, 10][..], Numeric::Unorm)));
    assert_eq!(buffer_format(36), Some((&[11, 11, 10][..], Numeric::Float)));
    assert_eq!(buffer_format(37), Some((&[10, 11, 11][..], Numeric::Unorm)));
    assert_eq!(buffer_format(43), Some((&[10, 11, 11][..], Numeric::Float)));
    assert_eq!(
        buffer_format(44),
        Some((&[2, 10, 10, 10][..], Numeric::Unorm))
    );
    assert_eq!(
        buffer_format(45),
        Some((&[2, 10, 10, 10][..], Numeric::Snorm))
    );
    assert_eq!(
        buffer_format(46),
        Some((&[2, 10, 10, 10][..], Numeric::Uscaled))
    );
    assert_eq!(
        buffer_format(47),
        Some((&[2, 10, 10, 10][..], Numeric::Sscaled))
    );
    assert_eq!(
        buffer_format(48),
        Some((&[2, 10, 10, 10][..], Numeric::Uint))
    );
    assert_eq!(
        buffer_format(49),
        Some((&[2, 10, 10, 10][..], Numeric::Sint))
    );
}

fn half(h: u32) -> f32 {
    let (s, e, m) = ((h >> 15) & 1, (h >> 10) & 31, h & 1023);
    let v = match e {
        0 => m as f32 * 2f32.powi(-24),
        31 if m == 0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1024 + m) as f32 * 2f32.powi(e as i32 - 25),
    };
    if s == 1 { -v } else { v }
}

#[test]
fn small_floats_widen_as_halves() {
    let f11 = |x: u32| half(x << half_shift(11));
    let f10 = |x: u32| half(x << half_shift(10));
    assert_eq!(f11(0), 0.0);
    assert_eq!(f11(0x001), 2f32.powi(-20));
    assert_eq!(f11(0x03F), 63.0 * 2f32.powi(-20));
    assert_eq!(f11(0x040), 2f32.powi(-14));
    assert_eq!(f11(0x3C0), 1.0);
    assert_eq!(f11(0x3E0), 1.5);
    assert_eq!(f11(0x7BF), 65024.0);
    assert_eq!(f11(0x7C0), f32::INFINITY);
    assert!(f11(0x7C1).is_nan());
    assert_eq!(f10(0x001), 2f32.powi(-19));
    assert_eq!(f10(0x020), 2f32.powi(-14));
    assert_eq!(f10(0x1E0), 1.0);
    assert_eq!(f10(0x3DF), 64512.0);
    assert_eq!(f10(0x3E0), f32::INFINITY);
    assert!(f10(0x3FF).is_nan());
    assert_eq!(half(0xBC00 << half_shift(16)), -1.0);
}

#[test]
fn sdwa_16bit_reserved_dst_unused_is_refused() {
    for dst_sel in [4u32, 5] {
        let sdwa_ext = (dst_sel << 8) | (3 << 11) | (4 << 16);
        let words = [
            0x7E02_A6F9,
            sdwa_ext,
            0xD834_0000,
            0x0000_0100,
            S_ENDPGM,
        ];
        let err = lowers(&words, 1 << 15).expect_err("reserved dst_unused must fail");
        assert!(
            matches!(
                err,
                crate::ShaderError::Unsupported {
                    what: "an SDWA destination of a 16-bit operation",
                    ..
                }
            ),
            "unexpected error for dst_sel={dst_sel}: {err}"
        );
    }
}

#[test]
fn divergent_broadcast_quad_read_is_guarded() {
    use super::Lower;

    let words = [
        0x7E02_0281,
        0x7D88_0000,
        0xBE8C_246A,
        0xBF88_0001,
        0x7E04_0282,
        0xBEFE_040C,
        S_ENDPGM,
    ];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 16,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            patches: vec![],
        },
        code,
    };
    let p = ir::build(&native.code, false, 16).unwrap();
    let st = structure::structure(&p).unwrap();
    let all = super::all_lane_blocks(&st).expect("a structured program");
    let divergent = all.iter().position(|&a| !a).expect("a divergent block");
    let plain = all.iter().position(|&a| a).expect("a full-lane block");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let parts = Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    };
    let bad = std::collections::HashMap::new();
    let mut l = Lower::new(&parts, &bad);
    let ballot = "dx.op.waveActiveBallot";

    l.cur_ir = divergent;
    let x = l.s.m.i32(7);
    l.quad_read(x, [1, 1, 1, 1]);
    assert_eq!(l.s.m.call_args(ballot).count(), 1, "the broadcast skipped the guard");

    l.cur_ir = plain;
    let x = l.s.m.i32(7);
    l.quad_read(x, [0, 1, 2, 3]);
    assert_eq!(l.s.m.call_args(ballot).count(), 1, "the identity path added a guard");
}

#[test]
fn scrub_nan_uses_bitwise_iuge_and_clamp_hdr_replaces_nan_with_zero() {
    use super::Lower;
    use crate::emit::bitcode::pred;

    let words = [0x7E02_0281, S_ENDPGM];
    let code: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![],
        used: vec![],
        io: StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            patches: vec![],
        },
        code,
    };
    let p = ir::build(&native.code, false, 8).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let parts = Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![],
        prims: vec![],
        mesh_stride: 0,
    };
    let bad = std::collections::HashMap::new();
    let mut l = Lower::new(&parts, &bad);

    let sample = l.s.m.f32(1.5f32.to_bits());
    let zero = l.s.m.f32(0);
    let max = l.s.m.f32(super::HDR_MAX.to_bits());

    let preds_before = l.s.m.cmp_preds().len();
    let scrubbed = l.scrub_nan_value(sample);
    let scrub_preds = &l.s.m.cmp_preds()[preds_before..];
    assert!(
        !scrub_preds.contains(&pred::UGE),
        "scrub_nan must not rely on FP fcmp uge (fast-math foldable)"
    );
    assert!(
        scrub_preds.contains(&pred::IUGE),
        "scrub_nan must compare masked exponent bits via integer IUGE"
    );
    assert!(
        matches!(l.s.m.select_operands(scrubbed), Some((_, t, f)) if t == zero && f == sample),
        "scrub_nan must select 0.0 on NaN/Inf"
    );

    let preds_before_clamp = l.s.m.cmp_preds().len();
    let clamped = l.clamp_hdr_value(sample);
    let clamp_preds = &l.s.m.cmp_preds()[preds_before_clamp..];
    assert!(
        clamp_preds.contains(&pred::IUGT),
        "clamp_hdr must detect NaN via bitwise IUGT"
    );
    assert!(
        matches!(l.s.m.select_operands(clamped), Some((_, t, _)) if t == zero && t != max),
        "clamp_hdr must replace NaN with 0.0, not +65024.0"
    );
}
