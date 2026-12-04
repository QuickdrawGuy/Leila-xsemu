use super::host::{Stride, View};
use super::waterfall_tests::run;
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

fn build(words: &[u32], srv: (u8, u32)) -> Result<HostShader, ShaderError> {
    let param = |root, user_data| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data,
        slot: 0,
    };
    let range = |kind, table_offset_dwords, dwords, stride| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride,
        dwords,
        user_data: 0,
        slot: 0,
    };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![param(RootType::Table, 0), param(RootType::ResourceHeap, 1)],
        used: vec![
            range(ResourceType::Srv, 0, srv.0, srv.1),
            range(ResourceType::Uav, 16, 4, 0),
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 2 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, &native)?;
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
    })?;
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
    Ok(shader)
}

const TABLE: &[u32] = &[
    0xBE82_0300,
    0xBE83_0380,
    0xF408_0501,
    0xFA00_0040,
];

const STORE: &[u32] = &[
    0x7E08_0204,
    0x7E0A_0205,
    0xE070_0000,
    0x8005_0400,
    0xE070_0004,
    0x8005_0500,
    0xBF81_0000,
];

const SIZES: &[u32] = &[
    0x9004_9E09,
    0x8F05_820A,
    0x8804_0504,
    0x8704_FF04,
    0x0000_FFFF,
    0x9385_FF0A,
    0x0010_000E,
    0x9386_FF0B,
    0x0004_000C,
    0x8104_8104,
    0x8105_8105,
    0x9004_0604,
    0x9005_0605,
];

const FROM_HEAP: &[u32] = &[
    0xBE86_0301,
    0xBE87_0380,
    0xBE8C_03A0,
    0xF40C_0203,
    0x1800_0000,
];

const COUNT: &[u32] = &[
    0xF408_0201,
    0xFA00_0000,
    0xBE84_030A,
    0xBE85_0380,
];

#[test]
fn the_size_of_a_heap_texture_nothing_reads() {
    let words = [TABLE, FROM_HEAP, SIZES, STORE].concat();
    let shader = build(&words, (8, 0)).expect("translates");
    let (one, texels) = ([[0.0; 4]; 1], [[0.0; 4]; 15]);
    let views = [
        View::Texture(1, 1, &one),
        View::Texture(5, 3, &texels),
        View::RawUav(2),
    ];
    for (label, got) in run(&shader, &views) {
        assert_eq!(got[..2], [5, 3], "{label}");
    }
}

#[test]
fn guest_address_from_a_computed_heap_slot() {
    use super::host::{Dispatch, Host, Root};

    let program = |shift: u32, mask: u32, extra: &[u32]| {
        let load = [
            0xF408_0201, 0xFA00_0000,
            0xE030_0000, 0x8002_0400,
            0x7E18_0504,
            0xBE86_0301,
            0xBE87_0380,
            0x8F0C_800C | shift << 8,
            0xF408_0203, 0x1800_0000,
            0x8709_FF09, mask,
            0x9084_8808,
        ];
        [TABLE, &load, extra, STORE].concat()
    };
    assert!(build(&program(4, 0xffff, &[]), (4, 0)).is_err());
    assert!(build(&program(5, 0x1ffff, &[]), (4, 0)).is_err());
    assert!(build(&program(5, 0xffff, &[0x8804_0A04]), (4, 0)).is_err());
    let two_offsets = |shift| {
        let mut words = program(shift, 0xffff, &[]);
        let base = words.iter().position(|&w| w == 0xBE86_0301).expect("heap-base move");
        words.splice(base..=base, [
            0x8F0D_850C,
            0x8006_0D01,
        ]);
        words
    };
    assert!(build(&two_offsets(4), (4, 0)).is_err());
    let one_term = build(&program(5, 0xffff, &[]), (4, 0)).expect("address read translates");
    let two_terms = build(&two_offsets(5), (4, 0)).expect("two aligned offsets translate");
    let address_views: Vec<_> = one_term.root_srvs.iter().copied()
        .filter(|&slot| slot != super::SLOT_TABLE_STRIDES).collect();
    assert_eq!(address_views, [super::SLOT_VIEW_ADDRESSES]);
    assert_eq!(two_terms.root_srvs, one_term.root_srvs);
    let addresses = [0x0000_0123_8910_ab00u64, 0x0000_0034_abcd_ef00, 0x0000_0056_7812_3400];
    let table: Vec<u32> = [3, addresses[0], addresses[1], addresses[2], 0]
        .into_iter().flat_map(|v| [v as u32, (v >> 32) as u32]).collect();
    let _serial = super::valu_tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("WARP", true)] {
        let Ok(host) = Host::new(warp) else { continue };
        for (shader, terms) in [(&one_term, 1), (&two_terms, 2)] {
            let (root, pso) = host.compute_pipeline(shader).expect("create compute pipeline");
            for index in [0, 1, 2, 3, u32::MAX] {
                let arg = [index];
                let views = [
                    View::Buffer { data: &arg, stride: Stride::Raw },
                    View::Buffer { data: &arg, stride: Stride::Raw },
                    View::RawUav(2),
                ];
                let dispatch = Dispatch {
                    roots: vec![
                        (0, Root::Constants(vec![0; shader.user_data_dwords() as usize])),
                        (1, Root::View { srv: true, data: table.clone() }),
                    ],
                    views: &views,
                    samplers: &[],
                    groups: [1, 1, 1],
                };
                let result = host.dispatch(&root, &pso, &dispatch).expect("dispatch");
                let slot = index.wrapping_mul(32 * terms) / 32;
                let want = addresses.get(slot as usize).copied().unwrap_or(0) >> 8;
                assert_eq!(result[0][..2], [want as u32, (want >> 32) as u32], "{label} slot {slot}");
            }
        }
        eprintln!("guest view address readback passed on {label}");
    }
}

#[test]
fn sizes_of_a_volume_or_an_array_stay_untranslated() {
    let width = [
        0x9004_9E09,
        0x8F05_820A,
        0x8804_0504,
    ];
    let words = [TABLE, FROM_HEAP, &width, STORE].concat();
    assert!(build(&words, (8, 0)).is_ok());
    let depth = [
        0x8805_0C05,
    ];
    let words = [TABLE, FROM_HEAP, SIZES, &depth, STORE].concat();
    assert!(build(&words, (8, 0)).is_err());
}

#[test]
fn the_record_count_of_a_structured_buffer_nothing_reads() {
    let words = [TABLE, COUNT, STORE].concat();
    let shader = build(&words, (4, 16)).expect("translates");
    let (data, texel) = ([0u32; 12], [[0.0; 4]; 1]);
    let views = [
        View::Buffer {
            data: &data,
            stride: Stride::Raw,
        },
        View::Texture(1, 1, &texel),
        View::RawUav(2),
    ];
    for (label, got) in run(&shader, &views) {
        assert_eq!(got[..2], [3, 0], "{label}");
    }
    assert!(build(&words, (4, 4)).is_err());
    assert!(build(&words, (4, 0)).is_err());
}

#[test]
fn the_record_count_of_a_structured_buffer_read_by_index() {
    let load = [
        0x7E06_0280,
        0xE030_2000,
        0x8002_0503,
        0x7E0A_0505,
    ];
    let words = [TABLE, COUNT, &load, STORE].concat();
    let shader = build(&words, (4, 16)).expect("translates");
    let (mut data, texel) = ([0u32; 12], [[0.0; 4]; 1]);
    data[0] = 77;
    let views = [
        View::Buffer {
            data: &data,
            stride: Stride::Raw,
        },
        View::Texture(1, 1, &texel),
        View::RawUav(2),
    ];
    for (label, got) in run(&shader, &views) {
        assert_eq!(got[..2], [3, 77], "{label}");
    }
}

#[test]
fn a_counter_texture_is_set_by_a_store_of_one_channel() {
    let program = |store: [u32; 2], value: u32| {
        let words = [
            0xF40C_0201u32,
            0xFA00_0000,
            0x7E00_0280,
            0x7E02_0280,
            0x7E04_0283,
            0xF044_3108,
            0x0002_0200,
            value,
            store[0],
            store[1],
            0x7E08_0281,
            0xF044_3108,
            0x0002_0400,
            0xBE84_0380,
            0xBE85_0380,
        ];
        build(&[TABLE, &words, STORE].concat(), (8, 0))
    };
    for store in [[0xF020_1108, 0x0002_0300], [0xF020_1108, 0x8002_0300]] {
        let shader = program(store, 0x7E06_0289).expect("translates");
        let texel = [[0.0; 4]; 1];
        let views = [
            View::UintTextureUav(1, 1),
            View::Texture(1, 1, &texel),
            View::RawUav(2),
        ];
        for (label, got) in run(&shader, &views) {
            assert_eq!(got[0], 10, "{label}");
        }
    }
    assert!(program([0xF020_1108, 0x8002_0300], 0x7E06_0302).is_err());
    assert!(program([0xF020_1308, 0x0002_0300], 0x7E06_0289).is_err());
}

#[test]
fn a_packed_word_is_stored_bit_for_bit() {
    let words = [
        0xF40C_0201u32,
        0xFA00_0000,
        0x7E00_0280,
        0x7E02_0280,
        0x7E0C_02FF,
        0x7F80_0000,
        0x3806_0C81,
        0x7E08_0303,
        0x7E0A_0303,
        0x7E0C_0303,
        0xF020_1F08,
        0x0002_0300,
        0xBE84_0380,
        0xBE85_0380,
    ];
    let shader = build(&[TABLE, &words, STORE].concat(), (8, 0)).expect("translates");
    let texel = [[0.0; 4]; 1];
    let views = [View::UintTextureUav(1, 1), View::Texture(1, 1, &texel), View::RawUav(2)];
    for (label, got) in run(&shader, &views) {
        assert_eq!(got[0], 0x7F80_0001, "{label}");
    }
}

#[test]
fn a_buffer_loaded_past_the_cache_is_coherent() {
    let program = |load: u32| {
        let words = [
            0x7E04_028Bu32,
            0xE070_0008,
            0x8005_0200,
            load,
            0x8005_0300,
            0x7E08_0503,
            0xBE85_0380,
        ];
        build(&[TABLE, &words, STORE].concat(), (8, 0)).expect("translates")
    };
    let (plain, coherent) = (program(0xE030_0008), program(0xE030_C008));
    assert_ne!(plain.dxil, coherent.dxil);
    let texel = [[0.0; 4]; 1];
    let views = [
        View::Texture(1, 1, &texel),
        View::Texture(1, 1, &texel),
        View::RawUav(3),
    ];
    for shader in [&plain, &coherent] {
        for (label, got) in run(shader, &views) {
            assert_eq!(got[..3], [11, 0, 11], "{label}");
        }
    }
}

#[test]
fn a_picked_buffer_is_read_at_its_raw_twin() {
    let program = |at: u32| {
        let words = [
            0xBE86_0301,
            0xBE87_0380,
            0xBE8C_03FF,
            at,
            0xF408_0203,
            0x1800_0000,
            0xE030_0004,
            0x8002_0500,
            0x7E0A_0505,
            0xBE84_0380,
        ];
        [TABLE, &words, STORE].concat()
    };
    let (title, twin, last, texel) = ([1u32, 2, 3, 4], [5u32, 6, 7, 8], [9u32, 10, 11, 12], [[0.0; 4]; 1]);
    let raw = |data| View::Buffer { data, stride: Stride::Raw };
    let views = |twins: bool| {
        let uav = |here: bool| if here { View::RawUav(2) } else { View::Texture(1, 1, &texel) };
        [
            View::Texture(1, 1, &texel),
            raw(&title),
            uav(!twins),
            View::Texture(1, 1, &texel),
            View::Texture(1, 1, &texel),
            raw(&twin),
            uav(twins),
            raw(&last),
        ]
    };
    for (first, at, expected) in [(0, 32, 2), (4, 32, 6), (4, 32 * 1000, 10)] {
        super::shader::RAW_VIEWS_HERE.set(Some(first));
        let shader = build(&program(at), (8, 0)).expect("translates");
        super::shader::RAW_VIEWS_HERE.set(None);
        for (label, got) in run(&shader, &views(first != 0)) {
            assert_eq!(got[..2], [0, expected], "{label}: twins from {first}, byte {at}");
        }
    }
}

#[test]
fn a_tables_raw_buffer_is_read_at_its_raw_twin() {
    let load = [
        0xF408_0201u32,
        0xFA00_0000,
        0xE030_0004,
        0x8002_0500,
        0x7E0A_0505,
        0xBE84_0380,
    ];
    let words = [TABLE, &load, STORE].concat();
    let (title, twin, texel) = ([1u32, 2, 3, 4], [5u32, 6, 7, 8], [[0.0; 4]; 1]);
    let raw = |data| View::Buffer { data, stride: Stride::Raw };
    super::shader::RAW_VIEWS_HERE.set(Some(4));
    let shader = build(&words, (4, 0)).expect("translates");
    super::shader::RAW_VIEWS_HERE.set(None);
    let other = || View::Texture(1, 1, &texel);
    let views = [raw(&title), other(), other(), other(), raw(&twin), other(), View::RawUav(2)];
    for (label, got) in run(&shader, &views) {
        assert_eq!(got[..2], [0, 6], "{label}");
    }
}
