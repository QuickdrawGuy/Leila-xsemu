fn quotient(a: u32, w: u32) -> (u32, u32) {
    let d = (1u64 << w) - 1;
    let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
    let mut q = a.wrapping_mul(kk as u32);
    let mut rem = a;
    if r != 1 {
        let t = a.wrapping_mul(r as u32);
        q = q.wrapping_add(t / d as u32);
        rem = t % d as u32;
    }
    (q, rem)
}

fn model_quotient(a: u32, w: u32) -> u32 {
    let (q, _) = quotient(a, w);
    let top = ((q >> 8) as f32).to_bits();
    let e = top >> 23;
    let shift = if q < 1 << 24 { 0 } else { e.wrapping_sub(127 + 15) };
    let up = (q << 1) >> shift & 1;
    let m = (q >> shift) + up;
    let scale = f32::from_bits((shift + 127 - 32) << 23);
    (m as f32 * scale).to_bits()
}

fn model_exact(a: u32, w: u32) -> u32 {
    let d = (1u64 << w) - 1;
    let kk = (1u64 << 32) / d;
    let (mut q, mut rem) = quotient(a, w);
    let mut bias = 127 + 23 - 32u32;
    if kk < 1 << 24 && q < 1 << 24 {
        let t = rem << 8;
        q = (q << 8) | (t / d as u32);
        rem = t % d as u32;
        bias = 127 + 23 - 40;
    }
    let shift = 1 + (25..32).filter(|&bit| q >= 1 << bit).count() as u32;
    let mant = q >> shift;
    let half = q >> (shift - 1) & 1;
    let rest = (q & ((1 << (shift - 1)) - 1)) | rem;
    let up = half & if rest != 0 { 1 } else { mant & 1 };
    let mant = mant + up;
    let carry = mant >> 24;
    let mant = mant >> carry;
    let bits = (bias + shift + carry) << 23 | (mant & 0x7F_FFFF);
    if a == 0 { 0 } else { bits }
}

fn nearest(a: u32, d: u32) -> u32 {
    if a == 0 {
        return 0;
    }
    let f = (f64::from(a) / f64::from(d)) as f32;
    let error = |bits: u32| -> u128 {
        let (exp, frac) = (bits >> 23 & 0xFF, bits & 0x7F_FFFF);
        let m = u128::from(frac | 0x80_0000);
        let k = 150 - exp;
        let lhs = m * u128::from(d);
        let rhs = u128::from(a) << k;
        lhs.abs_diff(rhs)
    };
    let b = f.to_bits();
    let mut best = b;
    for c in [b - 1, b + 1] {
        let (ec, eb) = (error(c), error(best));
        if ec < eb || (ec == eb && c & 1 == 0) {
            best = c;
        }
    }
    best
}

#[test]
fn normalized_quotients_are_nearest_for_every_code() {
    for w in 2..=16u32 {
        let d = (1u32 << w) - 1;
        for a in 0..d {
            let want = nearest(a, d);
            let exact = model_exact(a, w);
            assert_eq!(exact, want, "exact_norm: {w}-bit code {a}: {exact:#010x}, want {want:#010x}");
            if !matches!(w, 11 | 12) {
                let got = model_quotient(a, w);
                assert_eq!(got, want, "norm_quotient: {w}-bit code {a}: {got:#010x}, want {want:#010x}");
            }
        }
    }
}

#[cfg(windows)]
pub(super) mod gpu {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    use super::super::host::Host;
    use super::super::{HostShader, lower, validator};
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn sop2(op: u8, sdst: u8, ssrc0: u8, ssrc1: u8) -> u32 {
        0x8000_0000
            | (op as u32 & 0x7F) << 23
            | (sdst as u32 & 0x7F) << 16
            | (ssrc1 as u32) << 8
            | ssrc0 as u32
    }

    const fn sopc(op: u8, ssrc0: u8, ssrc1: u8) -> u32 {
        0xBF00_0000 | (op as u32 & 0x7F) << 16 | (ssrc1 as u32) << 8 | ssrc0 as u32
    }

    const fn sopp(op: u8, simm16: i16) -> u32 {
        0xBF80_0000 | (op as u32 & 0x7F) << 16 | (simm16 as u16) as u32
    }

    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    const fn s_mov_b32_literal(sdst: u8, value: u32) -> [u32; 2] {
        [s_mov_b32(sdst, 255), value]
    }

    const fn image_bvh_intersect_ray(vdata: u8, vaddr: u8, srsrc: u8) -> [u32; 2] {
        [
            0x3C << 26 | (0xE6 & 0x7F) << 18 | 1 << 15 | 0xF << 8 | 1,
            ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    #[test]
    fn bvh_node_test_misses_without_inline_ray_queries() {
        use super::super::lower::intersect;
        let mut body = vec![s_mov_b32(12, 128)];
        body.extend(s_mov_b32_literal(13, crate::bvh::BOX_SORT));
        body.push(s_mov_b32(14, 128));
        body.extend(s_mov_b32_literal(
            15,
            crate::bvh::DESCRIPTOR_TYPE << 28 | crate::bvh::RETURN_BARYCENTRICS,
        ));
        body.extend(image_bvh_intersect_ray(0, 4, 12));
        let names = |shader: &HostShader| -> Vec<String> {
            super::super::lower::int_image_load_tests::dxil_names(&shader.dxil)
                .into_iter()
                .filter(|n| n.starts_with("dx.op."))
                .collect()
        };
        let with_queries = {
            let was = intersect::TEST_INLINE_RT.with(|c| c.replace(Some(true)));
            let shader = build_valu_cs(&body);
            intersect::TEST_INLINE_RT.with(|c| c.set(was));
            names(&shader)
        };
        let walks_miss = {
            let was = intersect::TEST_INLINE_RT.with(|c| c.replace(Some(false)));
            let shader = build_valu_cs(&body);
            intersect::TEST_INLINE_RT.with(|c| c.set(was));
            names(&shader)
        };
        assert!(
            with_queries.iter().any(|n| n == "dx.op.binary.f32"),
            "the node test normally reads its node: {with_queries:?}"
        );
        assert!(
            !walks_miss.iter().any(|n| n == "dx.op.binary.f32" || n == "dx.op.unary.f32"),
            "without inline ray queries the node test reads nothing: {walks_miss:?}"
        );
    }

    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
    }

    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn mtbuf(op: u8, vdata: u8, srsrc: u8, format: u8) -> [u32; 2] {
        [
            0x3A << 26 | (format as u32 & 0x7F) << 19 | (op as u32 & 7) << 16,
            0x80 << 24 | (op as u32 >> 3 & 1) << 21 | (srsrc as u32 >> 2 & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(n: u8) -> u16 {
        n as u16
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    const fn mubuf(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | (op as u32 >> 7 & 1) << 25 | (op as u32 & 0x7F) << 18 | (idxen as u32) << 13 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    const fn s_load_dwordx4_at(dst: u8, base: u8, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25]
    }

    fn build_valu_cs(body: &[u32]) -> HostShader {
        build_cs(body, false)
    }

    #[test]
    fn bvh_node_test_misses_without_host_inline_rt() {
        super::super::lower::TEST_HOST_INLINE_RT.set(Some(false));
        let mut body = vec![s_mov_b32(12, 128)];
        body.extend(s_mov_b32_literal(13, crate::bvh::BOX_SORT));
        body.push(s_mov_b32(14, 128));
        body.extend(s_mov_b32_literal(
            15,
            crate::bvh::DESCRIPTOR_TYPE << 28 | crate::bvh::RETURN_BARYCENTRICS,
        ));
        body.extend(image_bvh_intersect_ray(0, 4, 12));
        let shader = build_valu_cs(&body);
        super::super::lower::TEST_HOST_INLINE_RT.set(None);
        let miss = crate::bvh::MISS[0].to_bits();
        let cases: Vec<[u32; 4]> =
            (0..8u32).flat_map(|kind| [0x40, 0x1234_5680].map(|at| [0, 0, 0, at | kind])).collect();
        run_cases(&shader, &cases, |label, case, got| {
            let want = if case[3] & 6 == 4 { crate::bvh::NONE } else { miss };
            assert_eq!(got, want, "{label}: node pointer {:#x}", case[3]);
        });
    }

    fn build_cs(body: &[u32], heap: bool) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, None, (|_| {}, |_| {}))
    }

    fn build_cs_checked(
        body: &[u32],
        heap: bool,
        check_res: impl FnOnce(&resource::Resources),
        check_lowered: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, None, (check_res, check_lowered))
    }

    fn build_cs_with(body: &[u32], heap: bool, threads: [u32; 3], wave64: bool, emitted: bool) -> HostShader {
        build_cs_full(body, heap, threads, wave64, emitted, None, (|_| {}, |_| {}))
    }

    fn build_cs_with_table_entry(
        body: &[u32],
        heap: bool,
        extra_view: Option<(u32, ResourceType)>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, extra_view, (|_| {}, check))
    }

    fn build_cs_full(
        body: &[u32],
        heap: bool,
        threads: [u32; 3],
        wave64: bool,
        emitted: bool,
        extra_view: Option<(u32, ResourceType)>,
        checks: (impl FnOnce(&resource::Resources), impl FnOnce(&lower::Lowered)),
    ) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 8,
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
                threads,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        if let Some((table_offset_dwords, kind)) = extra_view {
            native.used.push(UsedResource { table_offset_dwords, kind, ..native.used[0] });
        }
        if heap {
            native.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 6,
                slot: 2,
            });
            native.io = StageIo::Cs(ComputeIo {
                rsrc2: 8 << 1,
                threads,
            });
        }
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        (checks.0)(&res);
        let io = io::raise(&p, &native).expect("io::raise");
        if emitted {
            let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
            let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            return shader;
        }
        let l = lower::lower(&lower::Parts {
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
        (checks.1)(&l);
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: l.dxil,
            user_data: l.user_data,
            static_samplers: Vec::new(),
            samplers: l.samplers,
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: l.half_views,
            half_accesses: l.half_accesses,
            lds_meetings: l.lds_meetings,
            constant_reads: l.constant_reads,
            slot_views: l.slot_views,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    fn fixed_pair(offset: u32, lane: u8, limit: u8) -> HostShader {
        let mut descriptor = s_load_dwordx4(12, 4);
        descriptor[1] |= 32;
        let mut body = descriptor.to_vec();
        body.extend([0xf424_0406, (125 << 25) | offset]);
        body.push(vop1(0x001, 0, sgpr(16 + lane)));
        super::super::root_srv::with_limit(limit, || {
            build_cs_with_table_entry(&body, false, Some((8, ResourceType::Cbv)), |_| {})
        })
    }

    #[test]
    fn root_constants_require_a_fixed_cbv_and_keep_the_table_arm() {
        use super::super::root_srv;
        let normal = fixed_pair(252, 1, 0);
        let direct = fixed_pair(252, 1, 1);
        assert!(direct.root_srvs.contains(&root_srv::FIRST));
        assert!(direct.root_srvs.contains(&super::super::SLOT_TABLES));
        assert_eq!(direct.constant_reads, vec![(1, 8, 260, 0)]);
        let size = direct.user_data.iter().find(|u| root_srv::size_index(u) == Some(0)).unwrap();
        assert_eq!((size.slot, size.dword), (1, 8));
        assert_eq!(normal.dxil, fixed_pair(252, 1, 0).dxil);
        assert_ne!(normal.dxil, direct.dxil);
        assert!(normal.root_srvs.contains(&super::super::SLOT_TABLES));
        assert!(!normal.root_srvs.contains(&root_srv::FIRST));
        assert!(!fixed_pair(65532, 0, 1).root_srvs.contains(&root_srv::FIRST));
        for (kind, offset) in [(ResourceType::Srv, (125 << 25) | 8), (ResourceType::Cbv, 0)] {
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= 32;
            let mut body = descriptor.to_vec();
            body.extend([0xf424_0406, offset, vop1(0x001, 0, sgpr(16))]);
            root_srv::with_limit(1, || {
                build_cs_with_table_entry(&body, false, Some((8, kind)), |l| {
                    assert!(!l.root_srvs.contains(&root_srv::FIRST));
                });
            });
        }
    }

    #[test]
    fn root_constants_match_bounded_table_dwords() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let devices: Vec<_> = [false, true].into_iter().filter_map(|warp| device(warp).ok().map(|h| (warp, h))).collect();
        assert!(!devices.is_empty(), "no SM 6.6 device");
        let offsets = [0, 4, 8, 12, 16, 20, 24, 28, 240, 244, 248, 252, 256];
        for offset in offsets {
            for lane in 0..2 {
                let table = fixed_pair(offset, lane, 0);
                let direct = fixed_pair(offset, lane, 1);
                let at = offset + 4 * u32::from(lane);
                for bytes in [12, 16, 20, 28, 32, 252, 256] {
                    let view = Some(Typed { slot: 1, format: DXGI_FORMAT_R32_TYPELESS, stride: 0, view: TestView::Constants { bytes, probe: false } });
                    for (warp, host) in &devices {
                        let cases = [[bytes, 0, 0, 0], [0; 4]];
                        let original = run(host, &table, &cases, view).unwrap();
                        assert_eq!(original[0], original[1]);
                        let expected = original[0];
                        if at + 4 <= bytes {
                            assert_eq!(expected, 0x1234_0000 + at / 4, "in bounds: at {at}, bound {bytes}, warp {warp}");
                        } else if at / 16 * 16 >= bytes && !warp {
                            assert_eq!(expected, 0, "row past the end: at {at}, bound {bytes}, warp {warp}");
                        }
                        assert_eq!(run(host, &direct, &cases, view).unwrap(), original, "at {at}, bound {bytes}, warp {warp}");
                        let probe = Some(Typed { view: TestView::Constants { bytes, probe: true }, ..view.unwrap() });
                        let uses_root = (offset + 8).next_multiple_of(16) <= bytes;
                        let want = if uses_root { 0x1234_0000 + (at + 16) / 4 } else { expected };
                        assert_eq!(run(host, &direct, &cases, probe).unwrap(), [want, expected], "probe at {at}, bound {bytes}, warp {warp}");
                    }
                }
            }
        }
    }

    fn tbuffer_load_of_v1(op: u8, format: u8) -> HostShader {
        let mut body = buffer_store_dword(1, 8, 0).to_vec();
        body.extend(mtbuf(op, 0, 8, format));
        build_valu_cs(&body)
    }

    #[test]
    fn scalar_table_srv_reads_at_computed_offsets_take_a_bounded_view_by_hash() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let mut descriptor = s_load_dwordx4(12, 4);
        descriptor[1] |= 32;
        for listed in [false, true] {
            let _lowering = enter_lowering(Lowering {
                bounded_scalar_reads: listed,
                ..Lowering::default()
            });
            for (offset, computed) in [((125 << 25) | 8, false), (0, true)] {
                let mut body = descriptor.to_vec();
                body.extend([0xf424_0406, offset]);
                body.push(vop1(0x001, 0, sgpr(17)));
                build_cs_with_table_entry(&body, false, Some((8, ResourceType::Srv)), |lowered| {
                    assert_eq!(
                        lowered.slot_views.contains(&(1, 1)),
                        listed && computed,
                        "listed {listed}, computed {computed}"
                    );
                });
                build_cs_with_table_entry(&body, false, Some((8, ResourceType::Cbv)), |lowered| {
                    assert!(!lowered.slot_views.contains(&(1, 1)));
                });
            }
        }
    }

    #[test]
    fn scalar_uint_table_uav_emits_integer_load_and_full_mask_store() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let _lowering = enter_lowering(Lowering {
            uint_buffer: Some((4, 480)),
            ..Lowering::default()
        });
        for (dword, format, ty) in [(480, 0x105, "i32"), (484, 0x409, "f32")] {
            let mut body = vec![vop1(0x001, 5, 128)];
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= dword * 4;
            body.extend(descriptor);
            body.extend(mubuf(0x07, 1, 5, 12, true, 0));
            body.extend(mubuf(0x00, 0, 5, 12, true, 0));
            build_cs_with_table_entry(&body, false, Some((480, ResourceType::Uav)), |lowered| {
                assert_eq!(
                    lowered.typed_buffer_accesses,
                    [
                        (format!("dx.op.bufferStore.{ty}"), [0x100a, format], Some(15)),
                        (format!("dx.op.bufferLoad.{ty}"), [0x100a, format], None),
                    ],
                    "table dword {dword}"
                );
            });
        }
    }

    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(in crate::emit) fn device(warp: bool) -> Result<Host, String> {
        let err = |e: windows::core::Error| e.message().to_string();
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(made) = &device
                    && let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                    && let Ok(desc) = adapter.GetDesc1()
                    && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                {
                    return Err("the default device is the software adapter".to_owned());
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }
            .expect("CreateCommittedResource");
        r.expect("a buffer")
    }

    fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(r) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        }
    }

    #[derive(Clone, Copy)]
    pub(in crate::emit) struct Typed {
        slot: u32,
        format: DXGI_FORMAT,
        stride: u32,
        view: TestView,
    }

    #[derive(Clone, Copy)]
    enum TestView {
        Store,
        Read([u32; 2]),
        Constants { bytes: u32, probe: bool },
        Texture { width: u32, levels: u16 },
    }

    pub(in crate::emit) fn run(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = cases.len() as u64;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;
            let target = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 4 * n.max(1), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&target, None, Some(&uav), cpu);
            for k in 1..16 {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            strides.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            let mut _source = Vec::new();
            if let Some(t) = typed {
                p.cast::<u32>().add(t.slot as usize).write(t.stride);
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + t.slot as usize * step };
                match t.view {
                    TestView::Texture { width, levels } => {
                        let desc = D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(width),
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: levels,
                            Format: t.format,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        };
                        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                        let mut tex: Option<ID3D12Resource> = None;
                        device
                            .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut tex)
                            .map_err(|e| e.to_string())?;
                        let tex = tex.ok_or("a texture")?;
                        for mip in 0..levels {
                            let width = (width >> mip).max(1);
                            let pitch = (4 * width).next_multiple_of(256);
                            let up = buffer(device, u64::from(pitch), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                            let mut q = std::ptr::null_mut();
                            up.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                            for x in 0..width {
                                q.cast::<f32>().add(x as usize).write(x as f32);
                            }
                            up.Unmap(0, None);
                            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: t.format,
                                    Width: width,
                                    Height: 1,
                                    Depth: 1,
                                    RowPitch: pitch,
                                },
                            };
                            let src = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&up),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            let dst = D3D12_TEXTURE_COPY_LOCATION {
                                pResource: std::mem::transmute_copy(&tex),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip.into() },
                            };
                            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                            _source.push(up);
                        }
                        list.ResourceBarrier(&[transition(
                            &tex,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        )]);
                        device.CreateShaderResourceView(&tex, None, at);
                        _source.push(tex);
                    }
                    TestView::Store => {
                        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { FirstElement: 8, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateUnorderedAccessView(&target, None, Some(&view), at);
                    }
                    TestView::Constants { bytes, .. } => {
                        let b = buffer(device, 512, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        for i in 0..128 {
                            q.cast::<u32>().add(i).write(0x1234_0000 + i as u32);
                        }
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: DXGI_FORMAT_R32_TYPELESS,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    NumElements: bytes / 4,
                                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                    ..Default::default()
                                },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source.push(b);
                        p.cast::<u32>().add(1).write(t.slot);
                    }
                    TestView::Read(words) => {
                        let b = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), q.cast::<u32>(), 2);
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source.push(b);
                    }
                }
            }
            strides.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES && matches!(typed.map(|t| t.view), Some(TestView::Constants { .. })) => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 if slot == super::super::root_srv::FIRST => {
                        let probe = matches!(typed.map(|t| t.view), Some(TestView::Constants { probe: true, .. }));
                        list.SetComputeRootShaderResourceView(param, _source[0].GetGPUVirtualAddress() + if probe { 16 } else { 0 })
                    }
                    1 if slot == super::super::SLOT_STRIDES => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        _ if super::super::root_srv::size_index(u).is_some() => case[0],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 4 * i as u64, &target, 0, 4);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), cases.len()).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    #[test]
    fn half_conversion_ignores_the_other_half_of_the_register() {
        let shader = build_valu_cs(&[0x1b << 25 | 1 << 9 | 0xff, 0xffff, vop1(0x00b, 0, vgpr(0))]);
        let cases = [
            (0x0000, 0.0f32),
            (0x8000, -0.0),
            (0x0001, 2.0f32.powi(-24)),
            (0xbc00, -1.0),
            (0x7bff, 65504.0),
            (0x7c00, f32::INFINITY),
            (0x7e00, f32::NAN),
        ];
        let inputs = cases.map(|(low, expected)| [0xa5a5_0000 | low, expected.to_bits(), 0, 0]);
        run_cases(&shader, &inputs, |backend, [word, expected, ..], got| {
            if f32::from_bits(expected).is_nan() {
                assert!(f32::from_bits(got).is_nan(), "{backend}: {word:#x}");
            } else {
                assert_eq!(got, expected, "{backend}: {word:#x}");
            }
        });
    }

    fn run_cases(shader: &HostShader, cases: &[[u32; 4]], check: impl FnMut(&str, [u32; 4], u32)) {
        run_cases_with(shader, cases, None, check);
    }

    fn run_cases_with(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        mut check: impl FnMut(&str, [u32; 4], u32),
    ) {
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let got = run(&host, shader, cases, typed).unwrap_or_else(|e| panic!("{label}: {e}"));
            for (case, got) in cases.iter().zip(got) {
                check(label, *case, got);
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }

    fn integer_median_words(signed: bool, sources: [u16; 3]) -> [u32; 2] {
        let opcode = if signed { 0x158 } else { 0x159 };
        let [a, b, c] = sources.map(u32::from);
        [0x35 << 26 | opcode << 16, a | b << 9 | c << 18]
    }

    #[test]
    fn integer_median_with_one_extreme_matches_the_median_of_three() {
        let cases = [
            [0, u32::MAX, 0x8000_0000, 0], [0x7fff_ffff, 0x8000_0000, 1, 0],
            [5, 5, 3, 0], [3, 5, 5, 0], [5, 3, 5, 0], [u32::MAX; 4],
        ];
        for signed in [false, true] {
            let (floor, ceiling) = if signed { (i32::MIN as u32, i32::MAX as u32) } else { (0, u32::MAX) };
            for wave64 in [false, true] {
                for (slot, literal) in [
                    (0, None), (1, Some(11)), (0, Some(floor)), (1, Some(floor)), (2, Some(floor)),
                    (0, Some(ceiling)), (1, Some(ceiling)), (2, Some(ceiling)),
                ] {
                    let mut sources = [vgpr(1), vgpr(2), vgpr(3)];
                    if literal.is_some() {
                        sources[slot] = 255;
                    }
                    let mut body = integer_median_words(signed, sources).to_vec();
                    body.extend(literal);
                    let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                    run_cases(&shader, &cases, |backend, [a, b, c, _], got| {
                        let mut values = [a, b, c];
                        if let Some(k) = literal {
                            values[slot] = k;
                        }
                        values.sort_by_key(|&v| if signed { i64::from(v as i32) } else { i64::from(v) });
                        assert_eq!(got, values[1], "{backend} signed={signed} sources={sources:?} wave64={wave64}");
                    });
                }
            }
        }
    }

    #[test]
    fn integer_median_folds_constant_bounds_in_every_position() {
        let cases = [0x8000_0000, u32::MAX, 0, 3, 4, 5, 0x7fff_ffff].map(|x| [x, 0, 0, 0]);
        let (x, four, minus_one) = (vgpr(1), 132, 193);
        for wave64 in [false, true] {
            for signed in [false, true] {
                for sources in [
                    [x, four, minus_one], [x, minus_one, four], [four, x, minus_one],
                    [minus_one, x, four], [four, minus_one, x], [minus_one, four, x],
                ] {
                    let body = integer_median_words(signed, sources);
                    let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                    run_cases(&shader, &cases, |backend, [value, ..], got| {
                        let want = if signed { (value as i32).clamp(-1, 4) as u32 } else { value.max(4) };
                        assert_eq!(got, want, "{backend} signed={signed} sources={sources:?} wave64={wave64}");
                    });
                }
                for (sources, expected) in [
                    ([four, x, four], 4), ([four, minus_one, four], 4),
                    ([four, minus_one, 128], if signed { 0 } else { 4 }),
                ] {
                    let body = integer_median_words(signed, sources);
                    let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                    run_cases(&shader, &cases, |backend, _, got| {
                        assert_eq!(got, expected, "{backend} signed={signed} sources={sources:?} wave64={wave64}");
                    });
                }
                let body = integer_median_words(signed, [x, 128, minus_one]);
                let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                run_cases(&shader, &cases, |backend, [value, ..], got| {
                    let expected = if signed { (value as i32).clamp(-1, 0) as u32 } else { value };
                    assert_eq!(got, expected, "{backend} signed={signed} wave64={wave64}");
                });
            }
        }
    }

    fn normalized_codes(bits: u32) -> Vec<u32> {
        if bits <= 10 {
            return (0..1 << bits).collect();
        }
        let edges = [1, 2, 3, 255, 256, 257, 261, 265, 269, 511, 512, 1000, 0x7FFF, 0x8000, 0x8001, 0xFFFE, 0xFFFF];
        (0..=0xFFFF).step_by(257).chain(edges).collect()
    }

    #[test]
    fn normalized_buffer_formats_load_their_ends_exactly() {
        let cases: &[(u8, u32, f32)] = &[
            (1, 0xFF, 1.0),
            (7, 0xFFFF, 1.0),
            (2, 0x7F, 1.0),
            (2, 0x81, -1.0),
            (2, 0x80, -1.0),
            (8, 0x7FFF, 1.0),
            (8, 0x8001, -1.0),
            (8, 0x8000, -1.0),
        ];
        for &(format, stored, want) in cases {
            let shader = tbuffer_load_of_v1(0, format);
            run_cases(&shader, &[[stored, 0, 0, 0]], |backend, _, got| {
                assert_eq!(got, want.to_bits(), "{backend}: format {format} of {stored:#x} = {got:#010x}, want {want}");
            });
        }
    }

    #[test]
    fn normalized_buffer_formats_load_correctly_rounded_quotients() {
        for (format, bits, signed) in [(1u8, 8u32, false), (7, 16, false), (2, 8, true), (8, 16, true), (50, 10, false), (51, 10, true)] {
            let shader = tbuffer_load_of_v1(0, format);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                let (m, d, negative) = if signed {
                    let top = (1i32 << (bits - 1)) - 1;
                    let s = (((a << (32 - bits)) as i32) >> (32 - bits)).max(-top);
                    (s.unsigned_abs(), top as u32, s < 0)
                } else {
                    (a, (1u32 << bits) - 1, false)
                };
                let q = if m == d { 1.0f32.to_bits() } else { super::nearest(m, d) };
                let want = if negative { q | 0x8000_0000 } else { q };
                let sign = if signed { "signed" } else { "unsigned" };
                assert_eq!(got, want, "{backend}: {bits}-bit {sign} normalized {a:#x} loads as {got:#010x}, want {want:#010x}");
            });
        }
    }

    #[test]
    fn half_conversions_preserve_ties_overflow_and_nan_bits() {
        let mut cases = Vec::new();
        for (x, nearest, trunc) in [
            (0, 0, 0), (0x007F_FFFF, 0, 0),
            (0x3300_0000, 0, 0), (0x3300_0001, 1, 0),
            (0x33C0_0000, 2, 1), (0x387F_E000, 0x0400, 0x03FF),
            (0x3F80_1000, 0x3C00, 0x3C00), (0x3F80_3000, 0x3C02, 0x3C01),
            (0x3FFF_F000, 0x4000, 0x3FFF), (0x477F_EFFF, 0x7BFF, 0x7BFF),
            (0x477F_F000, 0x7C00, 0x7BFF), (0x7F7F_FFFF, 0x7C00, 0x7BFF),
            (0x7F80_0000, 0x7C00, 0x7C00), (0x7F80_0001, 0x7E00, 0x7E00),
            (0x7FA5_6000, 0x7F2B, 0x7F2B), (0x7FFF_FFFF, 0x7FFF, 0x7FFF),
        ] {
            for sign in [0, 0x8000] {
                cases.push([x | (sign << 16), x | ((sign ^ 0x8000) << 16), nearest | sign,
                    (trunc | sign) | ((trunc | (sign ^ 0x8000)) << 16)]);
            }
        }
        let nearest = build_valu_cs(&[vop1(1, 0, 0xFF), 0xABCD_0000, vop1(0x0A, 0, vgpr(1))]);
        run_cases(&nearest, &cases, |backend, [x, _, expected, _], got| {
            assert_eq!(got, 0xABCD_0000 | expected, "{backend}: nearest {x:#010x}");
        });
        let trunc = build_valu_cs(&[0x2F << 25 | 2 << 9 | u32::from(vgpr(1))]);
        run_cases(&trunc, &cases, |backend, [x, _, _, expected], got| {
            assert_eq!(got, expected, "{backend}: toward zero {x:#010x}");
        });
    }

    #[test]
    fn packed_integer_sum_discards_each_halfs_carry() {
        let shader = build_valu_cs(&[0xCC0A_0000, 3 << 27 | u32::from(vgpr(2)) << 9 | u32::from(vgpr(1))]);
        let cases = [[0x1234_FFFF, 0x0010_0001, 0, 0], [0x8001_0001, 0xF000_FFFF, 0, 0]];
        run_cases(&shader, &cases, |backend, [a, b, ..], got| {
            let lo = (a as u16).wrapping_add(b as u16);
            let hi = ((a >> 16) as u16).wrapping_add((b >> 16) as u16);
            assert_eq!(got, u32::from(hi) << 16 | u32::from(lo), "{backend}: {a:#x} + {b:#x}");
        });
    }

    #[test]
    fn normalized_codes_truncate_back_to_themselves() {
        for (format, bits) in [(1u8, 8u32), (7, 16)] {
            let scale = (((1u32 << bits) - 1) as f32).to_bits();
            let mut body = buffer_store_dword(1, 8, 0).to_vec();
            body.extend(mtbuf(0, 0, 8, format));
            body.extend([0x07 << 25 | 0xFF, scale]);
            body.push(vop1(0x07, 0, vgpr(0)));
            let shader = build_valu_cs(&body);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                assert_eq!(got, a, "{backend}: {bits}-bit code {a} comes back as {got}");
            });
        }
    }

    fn dot4_i8_reference(a: u32, b: u32, acc: u32) -> u32 {
        let byte = |x: u32, i: u32| i32::from((x >> (8 * i)) as u8 as i8);
        (0..4).fold(acc as i32, |s, i| s.wrapping_add(byte(a, i) * byte(b, i))) as u32
    }

    #[test]
    fn integer_dot4_adds_signed_byte_products_with_wraparound() {
        let dot4c = build_valu_cs(&[vop1(0x001, 0, vgpr(3)), 0x1A00_0501]);
        let dot4 = build_valu_cs(&[0xCC16_4000, 0x1C0E_0501]);
        let swapped = build_valu_cs(&[0xCC16_5000, 0x0C0E_0501]);
        let low_twice = build_valu_cs(&[0xCC16_4000, 0x0C0E_0501]);
        let cases: &[[u32; 4]] = &[
            [0x0102_0304, 0x0506_0708, 10, 0],
            [0x80FF_7F01, 0x80FF_7F01, 0, 0],
            [0x7F7F_7F7F, 0x7F7F_7F7F, 0x7FFF_FFFF, 0],
            [0x8080_8080, 0x7F7F_7F7F, 5, 0],
            [0x12F3_C47A, 0xE5D6_0B91, 0xFFFF_FF00, 0],
            [0x8080_8080, 0x8080_8080, 0, 0],
            [0x8080_8080, 0x8080_8080, 0x7FFF_FFFF, 0],
            [0x8000_0080, 0x80FF_8001, 0xFFFF_0000, 0],
        ];
        let shaders: [(&str, &HostShader, fn(u32) -> u32); 4] = [
            ("v_dot4c_i32_i8", &dot4c, |b| b),
            ("v_dot4_i32_i8", &dot4, |b| b),
            ("v_dot4_i32_i8 swapped", &swapped, |b| b.rotate_left(16)),
            ("v_dot4_i32_i8 low twice", &low_twice, |b| b & 0xFFFF | b << 16),
        ];
        for (label, shader, src1) in shaders {
            run_cases(shader, cases, |backend, [a, b, acc, _], got| {
                let want = dot4_i8_reference(a, src1(b), acc);
                assert_eq!(
                    got, want,
                    "{backend}: {label}({a:#010x}, {b:#010x}, {acc:#010x}) = {got:#010x}, want {want:#010x}",
                );
            });
        }
    }

    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits() {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        let program = |access: [u32; 2], out: [u32; 2]| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend(access);
            body.extend(out);
            build_cs(&body, true)
        };
        let store = mubuf(0x87, 1, 5, 12, true, 0);
        let stores = [mubuf(0x0C, 0, 0, 8, false, 64), mubuf(0x0C, 0, 0, 8, false, 68)];
        let load = mubuf(0x83, 6, 5, 12, true, 0);
        let loads = [6, 7].map(|r| [vop1(0x001, 0, vgpr(r)), vop1(0x001, 0, vgpr(r))]);
        let views = [
            (DXGI_FORMAT_R16G16B16A16_UINT, 8 | VIEW_INTEGER, [0xBEEF_1234u32, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_SINT, 8 | VIEW_INTEGER | VIEW_SIGNED, [0xBEEF_1234, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, [0x4000_3C00, 0x3555_C200]),
        ];
        let mut wrong = Vec::new();
        for (format, stride, data) in views {
            for k in 0..2 {
                for (what, slot, access, out, view) in [
                    ("stored", 1u32, store, stores[k], TestView::Store),
                    ("loaded", 2, load, loads[k], TestView::Read(data)),
                ] {
                    let typed = Typed { slot, format, stride, view };
                    let case = [data[0], data[1], 0, 32 * slot];
                    run_cases_with(&program(access, out), &[case], Some(typed), |backend, _, got| {
                        let want = data[k];
                        if got != want {
                            wrong.push(format!(
                                "{backend}: {format:?} ({stride:#x}), dword {k} {what}: {got:#010x}, want {want:#010x}"
                            ));
                        }
                    });
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn tbuffer_d16_load_packs_two_channels_a_register() {
        let cases: &[u32] = &[0x4000_3C00, 0xBEEF_1234, 0x8001_7FFF, 0x0000_8000, 0x7BFF_0400, 0xFC00_0001];
        for (format, name) in [(27u8, "16_16_UINT"), (28, "16_16_SINT"), (29, "16_16_FLOAT")] {
            let shader = tbuffer_load_of_v1(0x009, format);
            let inputs: Vec<[u32; 4]> = cases.iter().map(|&word| [word, 0, 0, 0]).collect();
            run_cases(&shader, &inputs, |backend, [word, ..], got| {
                assert_eq!(got, word, "{backend}: {name} tbuffer_load_format_d16_xy of {word:#010x} = {got:#010x}");
            });
        }
    }

    #[test]
    fn point_samples_on_a_texel_edge_read_the_texel_after_it() {
        use super::super::by_hash::{Lowering, set_test_lowering};

        struct Restore(Option<Lowering>);
        impl Drop for Restore {
            fn drop(&mut self) {
                set_test_lowering(self.0);
            }
        }
        let listed = Lowering { rounded_points: true, ..Lowering::default() };
        let _restore = Restore(set_test_lowering(Some(listed)));
        let typed = Typed {
            slot: 1,
            format: DXGI_FORMAT_R32_FLOAT,
            stride: 0,
            view: TestView::Texture { width: 80, levels: 3 },
        };
        let mut wrong = Vec::new();
        for (lz, lod, bias, min_mip, max_mip, mip) in [
            (false, 0.0f32, 0, 0, 2, 0),
            (false, 2.0, 0, 0, 2, 2),
            (false, 0.5, 0, 0, 2, 1),
            (false, 0.0, 512, 0, 2, 2),
            (false, 0.0, 0, 2, 2, 2),
            (false, 2.0, 0, 0, 1, 1),
            (false, 8.0, 0, 0, 12, 2),
            (true, 0.0, 0, 0, 2, 0),
            (true, 0.0, 512, 0, 2, 2),
            (true, 0.0, 0, 2, 2, 2),
        ] {
            let mut body = vec![s_mov_b32(7, 0x80)];
            body.extend([0x3D << 26 | 0x03 << 18 | 12 << 6 | 6 >> 1, 3 << 25]);
            let words = [(20, 0x92), (21, min_mip << 8 | max_mip << 20), (22, 1 << 26 | bias)];
            for (reg, word) in words {
                body.extend([s_mov_b32(reg, 0xFF), word]);
            }
            body.push(s_mov_b32(23, 0x80));
            let op: u32 = if lz { 0x27 } else { 0x24 };
            body.extend([0x3C << 26 | op << 18 | 0x108, 1 | 3 << 16 | 5 << 21]);
            let shader = build_cs_full(&body, true, [1, 1, 1], false, true, None, (|_| {}, |_| {}));

            let width = (80 >> mip) as u32;
            let w = width as f32;
            let case = |u: f32| [u.to_bits(), 0.5f32.to_bits(), lod.to_bits(), 32];
            let below = [1024.0, 560.0, 480.0, 256.0];
            let cases: Vec<_> = (0..width)
                .map(|n| case(n as f32 * (1.0 / w)))
                .chain((1..width).flat_map(|n| below.map(|d| case((n as f32 - 1.0 / d) / w))))
                .collect();
            let name = if lz { "_lz" } else { "_l" };
            run_cases_with(&shader, &cases, Some(typed), |backend, [u, ..], got| {
                let u = f32::from_bits(u);
                let scaled = f64::from(u) * f64::from(width);
                let texel = ((scaled * 256.0).round_ties_even() / 256.0).floor() as f32;
                if got != texel.to_bits() {
                    let got = f32::from_bits(got);
                    wrong.push(format!(
                        "{backend}: image_sample{name} lod={lod} bias={bias}/256 \
                         range={min_mip}..{max_mip} mip={mip} u={u}: read {got}, expected {texel}"
                    ));
                }
            });
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    mod host_float_tests {
        use super::*;

        struct ResetFloatBits(Option<u32>);
        impl Drop for ResetFloatBits {
            fn drop(&mut self) {
                crate::emit::lower::set_test_host_float_bits(self.0);
            }
        }

        fn with_float_bits<R>(bits: u32, f: impl FnOnce() -> R) -> R {
            let prev = crate::emit::lower::set_test_host_float_bits(Some(bits));
            let _guard = ResetFloatBits(prev);
            f()
        }

        const fn vop2(op: u32, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
            (op << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (src0 as u32 & 0x1FF)
        }

        #[test]
        fn legacy_integer_times_positive_normal_is_a_plain_multiply() {
            for convert in [0x05, 0x06] {
                let shader = |mul, scale: f32| build_valu_cs(&[
                    vop1(convert, 1, vgpr(1)), vop2(mul, 0, 1, 0xFF), scale.to_bits(),
                ]).dxil;
                assert_eq!(shader(7, 0.25), shader(8, 0.25));
                assert_ne!(shader(7, -0.25), shader(8, -0.25));
            }
        }

        const fn v_mov_lit(vdst: u8, lit: u32) -> [u32; 2] {
            [vop1(0x01, vdst, 0xFF), lit]
        }

        const fn vop3_med3(vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
            [
                (0x35 << 26) | (0x157 << 16) | (vdst as u32),
                ((src2 as u32) << 18) | ((src1 as u32) << 9) | (src0 as u32),
            ]
        }

        fn eval_shader(bits: u32, body: &[u32], cases: &[[u32; 4]]) -> Vec<(&'static str, Vec<u32>)> {
            let shader = with_float_bits(bits, || build_valu_cs(body));
            let mut by_backend: Vec<(&'static str, Vec<u32>)> = Vec::new();
            run_cases(&shader, cases, |label, _, got| {
                let static_label: &'static str = match label {
                    "hardware" => "hardware",
                    "warp" => "warp",
                    other => panic!("unexpected backend {other}"),
                };
                if let Some((_, vec)) = by_backend.iter_mut().find(|(l, _)| *l == static_label) {
                    vec.push(got);
                } else {
                    let mut vec = Vec::with_capacity(cases.len());
                    vec.push(got);
                    by_backend.push((static_label, vec));
                }
            });
            by_backend
        }

        const EDGE_F32: [u32; 13] = [
            0x0000_0000,
            0x8000_0000,
            0x3F80_0000,
            0xBF80_0000,
            0x3F00_0000,
            0x4000_0000,
            f32::MIN_POSITIVE.to_bits(),
            0x0000_0001,
            0x8000_0001,
            f32::INFINITY.to_bits(),
            f32::NEG_INFINITY.to_bits(),
            0x7FC0_0000,
            0xFFC0_0001,
        ];

        fn bits_match_nan_aware(got: u32, want: u32) -> bool {
            if f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan() {
                true
            } else {
                got == want
            }
        }

        #[test]
        fn bitmask_isolates_each_fast_path_in_emitted_dxil() {
            let max_body = [vop2(0x10, 0, 2, vgpr(1))];
            let dxil_0 = with_float_bits(0, || build_valu_cs(&max_body).dxil);
            let dxil_1 = with_float_bits(1, || build_valu_cs(&max_body).dxil);
            let dxil_2 = with_float_bits(2, || build_valu_cs(&max_body).dxil);
            let dxil_4 = with_float_bits(4, || build_valu_cs(&max_body).dxil);
            assert_ne!(dxil_0, dxil_1, "bit 0 must affect v_max_f32 lowering");
            assert_eq!(dxil_0, dxil_2, "bit 1 must not affect v_max_f32 lowering");
            assert_eq!(dxil_0, dxil_4, "bit 2 must not affect v_max_f32 lowering");

            let mul_body = [vop2(0x07, 0, 2, vgpr(1))];
            let m0 = with_float_bits(0, || build_valu_cs(&mul_body).dxil);
            let m1 = with_float_bits(1, || build_valu_cs(&mul_body).dxil);
            let m2 = with_float_bits(2, || build_valu_cs(&mul_body).dxil);
            let m4 = with_float_bits(4, || build_valu_cs(&mul_body).dxil);
            assert_eq!(m0, m1, "bit 0 must not affect v_mul_legacy_f32 lowering");
            assert_eq!(m0, m2, "bit 1 must leave dynamic v_mul_legacy_f32 unchanged");
            assert_eq!(m0, m4, "bit 2 must not affect v_mul_legacy_f32 lowering");

            let sub_const_body = [vop2(0x07, 0, 1, 0xFF), 0x0000_0001];
            let norm_const_body = [vop2(0x07, 0, 1, 244)];
            let sub_dxil = with_float_bits(2, || build_valu_cs(&sub_const_body).dxil);
            let norm_base = with_float_bits(0, || build_valu_cs(&norm_const_body).dxil);
            let norm_dxil = with_float_bits(2, || build_valu_cs(&norm_const_body).dxil);
            assert_ne!(sub_dxil, norm_dxil, "subnormal constant must not use normal-constant shortcut");
            assert!(norm_dxil.len() <= norm_base.len(), "bit 1 constant shortcut must not bloat DXIL");

            for perm in [
                [vgpr(1), 128u16, 242u16],
                [128u16, vgpr(1), 242u16],
                [128u16, 242u16, vgpr(1)],
            ] {
                let med_body = vop3_med3(0, perm[0], perm[1], perm[2]);
                let d0 = with_float_bits(0, || build_valu_cs(&med_body).dxil);
                let d1 = with_float_bits(1, || build_valu_cs(&med_body).dxil);
                let d2 = with_float_bits(2, || build_valu_cs(&med_body).dxil);
                let d4 = with_float_bits(4, || build_valu_cs(&med_body).dxil);
                assert_eq!(d0, d1, "bit 0 must not affect med3 lowering");
                assert_eq!(d0, d2, "bit 1 must not affect med3 lowering");
                assert_ne!(d0, d4, "bit 2 must affect two-constant med3 lowering");
            }

            let mut nan_med = v_mov_lit(2, 0x7FC0_0000).to_vec();
            nan_med.extend_from_slice(&v_mov_lit(3, 1.0f32.to_bits()));
            nan_med.extend_from_slice(&vop3_med3(0, vgpr(1), vgpr(2), vgpr(3)));
            assert_eq!(
                with_float_bits(0, || build_valu_cs(&nan_med).dxil),
                with_float_bits(4, || build_valu_cs(&nan_med).dxil),
                "NaN constant in med3 must fall back to baseline lowering"
            );
            let dyn_med = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            assert_eq!(
                with_float_bits(0, || build_valu_cs(&dyn_med).dxil),
                with_float_bits(4, || build_valu_cs(&dyn_med).dxil),
                "dynamic med3 must fall back to baseline lowering"
            );

            let pkrtz_body = [vop2(0x02f, 0, 2, vgpr(1))];
            let p0 = with_float_bits(0, || build_valu_cs(&pkrtz_body).dxil);
            let (_, ops0) = with_float_bits(0, || {
                crate::emit::shader::recording(|| build_valu_cs(&pkrtz_body))
            });
            assert!(
                !ops0.iter().any(|n| n == "legacyF32ToF16"),
                "baseline pkrtz lowering must not use legacyF32ToF16"
            );
            for bit in [1u32, 2, 4, 7] {
                assert_eq!(
                    with_float_bits(bit, || build_valu_cs(&pkrtz_body).dxil),
                    p0,
                    "bit {bit} must not affect pkrtz lowering"
                );
            }
            let p8 = with_float_bits(8, || build_valu_cs(&pkrtz_body).dxil);
            let (_, ops8) = with_float_bits(8, || {
                crate::emit::shader::recording(|| build_valu_cs(&pkrtz_body))
            });
            assert_ne!(p8, p0, "bit 3 must lower pkrtz through legacyF32ToF16");
            assert_eq!(
                ops8.iter().filter(|n| *n == "legacyF32ToF16").count(),
                2,
                "bit 3 pkrtz lowering must emit legacyF32ToF16 for both halves"
            );
        }

        fn f16_rtz_cases() -> Vec<u32> {
            let mut xs: Vec<u32> = (0..=u32::MAX).step_by(65_521).collect();
            for sign in [0, 0x8000_0000] {
                for e in 0..=255u32 {
                    for j in 0..23 {
                        for m in [
                            1u32 << j,
                            (1 << j) - 1,
                            (1 << j) | 1,
                            3 << j,
                            0x7F_FFFF >> j,
                            0x7F_FFFF ^ (1 << j),
                        ] {
                            xs.push(sign | e << 23 | (m & 0x7F_FFFF));
                        }
                    }
                }
            }
            xs
        }

        fn hardware_is_nvidia() -> bool {
            unsafe {
                let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
                    return false;
                };
                factory.EnumAdapters1(0).and_then(|a| a.GetDesc1()).is_ok_and(|d| d.VendorId == 0x10DE)
            }
        }

        #[test]
        fn f16_rtz_native_matches_the_bit_path() {
            let body = [vop2(0x02f, 0, 2, vgpr(1))];
            let cases: Vec<[u32; 4]> =
                f16_rtz_cases().chunks(2).map(|p| [p[0], *p.get(1).unwrap_or(&0), 0, 0]).collect();
            let bits = with_float_bits(0, || build_valu_cs(&body));
            let native = with_float_bits(8, || build_valu_cs(&body));
            assert_ne!(bits.dxil, native.dxil, "bit 3 changes nothing");
            let compared = |backend: &str| backend != "hardware" || hardware_is_nvidia();
            let mut want = std::collections::HashMap::new();
            run_cases(&bits, &cases, |backend, case, got| {
                want.insert((backend.to_owned(), case), got);
            });
            let mut bad: Vec<String> = Vec::new();
            run_cases(&native, &cases, |backend, case, got| {
                if !compared(backend) {
                    return;
                }
                let w = want[&(backend.to_owned(), case)];
                for (half, x) in [(0, case[0]), (16, case[1])] {
                    let (g, e) = (got >> half & 0xFFFF, w >> half & 0xFFFF);
                    if g != e && bad.len() < 40 {
                        bad.push(format!(
                            "{backend}: {x:#010x} ({}) native {g:#06x} bits {e:#06x}",
                            f32::from_bits(x)
                        ));
                    }
                }
            });
            assert!(bad.is_empty(), "{} mismatches:\n{}", bad.len(), bad.join("\n"));
        }

        #[test]
        fn fmax_fmin_bit0_matches_baseline_across_edge_cases() {
            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    cases.push([a, b, 0, 0]);
                }
            }
            for (op, name) in [(0x10u32, "v_max_f32"), (0x0F, "v_min_f32")] {
                let body = [vop2(op, 0, 2, vgpr(1))];
                let base = eval_shader(0, &body, &cases);
                let fast = eval_shader(1, &body, &cases);
                for ((label_b, b_res), (label_f, f_res)) in base.iter().zip(fast.iter()) {
                    assert_eq!(label_b, label_f);
                    for (idx, (&[a, b, ..], (&g0, &g1))) in cases.iter().zip(b_res.iter().zip(f_res.iter())).enumerate() {
                        let both_zero = (a & 0x7FFF_FFFF) == 0 && (b & 0x7FFF_FFFF) == 0;
                        if both_zero && *label_f == "warp" {
                            assert_eq!(g1 & 0x7FFF_FFFF, 0, "warp {name} case {idx} ({a:#010x}, {b:#010x}): got {g1:#010x}");
                        } else {
                            assert!(
                                bits_match_nan_aware(g1, g0),
                                "{label_f} {name} mismatch at ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn legacy_mul_bit1_matches_baseline_across_edge_cases_and_constants() {
            let mut pair_cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    pair_cases.push([a, b, 0, 0]);
                }
            }
            let dyn_body = [vop2(0x07, 0, 2, vgpr(1))];
            let base = eval_shader(0, &dyn_body, &pair_cases);
            let fast = eval_shader(2, &dyn_body, &pair_cases);
            for ((label_b, b_res), (label_f, f_res)) in base.iter().zip(fast.iter()) {
                assert_eq!(label_b, label_f);
                for (&[a, b, ..], (&g0, &g1)) in pair_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                    assert!(
                        bits_match_nan_aware(g1, g0),
                        "{label_f} dynamic legacy_mul ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                    );
                }
            }

            let single_cases: Vec<[u32; 4]> = EDGE_F32.iter().map(|&a| [a, 0, 0, 0]).collect();
            for (cname, cbits) in [
                ("normal +2.0", 2.0f32.to_bits()),
                ("normal -0.5", (-0.5f32).to_bits()),
                ("subnormal", 0x0000_0001),
                ("zero", 0.0f32.to_bits()),
                ("inf", f32::INFINITY.to_bits()),
                ("qNaN", 0x7FC0_0000),
            ] {
                let body = [vop2(0x07, 0, 1, 0xFF), cbits];
                let base_c = eval_shader(0, &body, &single_cases);
                let fast_c = eval_shader(2, &body, &single_cases);
                for ((_, b_res), (label_f, f_res)) in base_c.iter().zip(fast_c.iter()) {
                    for (&[a, ..], (&g0, &g1)) in single_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        assert!(
                            bits_match_nan_aware(g1, g0),
                            "{label_f} const({cname}) legacy_mul ({a:#010x}): fast={g1:#010x}, base={g0:#010x}"
                        );
                    }
                }
            }
        }

        #[test]
        fn med3_ieee_observes_signaling_nan_order_and_ignores_omod() {
            let snan = 0x7F81_2345;
            let neg_snan = 0xFF82_3456;
            let neg_one = (-1.0f32).to_bits();
            let neg_two = (-2.0f32).to_bits();
            let (zero, quarter, half, one) = (0, 0.25f32.to_bits(), 0.5f32.to_bits(), 1.0f32.to_bits());

            let samples = [
                ([snan, neg_one, one, 0], [neg_one, neg_two], one),
                ([neg_one, snan, one, 0], [neg_one, neg_two], one),
                ([neg_one, one, snan, 0], [neg_one, neg_two], 0x7FC1_2345),
                ([neg_snan, neg_one, one, 0], [neg_one, neg_two], one),
                ([neg_one, neg_snan, one, 0], [neg_one, neg_two], one),
                ([neg_one, one, neg_snan, 0], [neg_one, neg_two], 0xFFC2_3456),
                ([neg_one, quarter, one, 0], [quarter, half], quarter),
                ([neg_one, zero, one, 0], [zero, zero], zero),
            ];
            let inputs = samples.map(|(input, _, _)| input);
            let [op, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            for (guest_wave, wave64) in [(32, false), (64, true)] {
                for (scale, omod) in [0, 1 << 27].into_iter().enumerate() {
                    for ieee in [0, 1] {
                        let body = [0xBA80_0241, ieee, 0xBF80_0007, op, sources | omod];
                        let shader = with_float_bits(0, || build_cs_with(&body, false, [1, 1, 1], wave64, true));
                        run_cases(&shader, &inputs, |backend, input, actual| {
                            let &(_, off, on) = samples.iter().find(|(bits, _, _)| *bits == input).unwrap();
                            let expected = if ieee == 0 { off[scale] } else { on };
                            assert_eq!(
                                actual, expected,
                                "{backend} guest wave{guest_wave} MODE.IEEE={ieee} scale={} inputs {input:08x?}: got {actual:08x}, expected {expected:08x}",
                                1 << scale,
                            );
                        });
                    }
                }
            }
        }

        #[test]
        fn med3_ieee_result_classes_with_fixed_denorm_mode() {
            let snan = 0x7F81_2345;
            let qnan = f32::NAN.to_bits();
            let inf = f32::INFINITY.to_bits();
            let neg_inf = f32::NEG_INFINITY.to_bits();
            let neg_zero = (-0.0f32).to_bits();
            let one = 1.0f32.to_bits();
            let neg_one = (-1.0f32).to_bits();
            let cases = [
                ([snan, neg_inf, inf], [neg_inf, inf]),
                ([neg_inf, snan, inf], [neg_inf, inf]),
                ([neg_inf, inf, snan], [neg_inf, qnan]),
                ([snan, neg_one, one], [neg_one, one]),
                ([snan, neg_inf, neg_zero], [neg_inf, neg_zero]),
                ([snan, neg_inf, 0], [neg_inf, 0]),
                ([inf, neg_zero, neg_inf], [neg_zero, neg_zero]),
                ([inf, 0, neg_inf], [0, 0]),
                ([snan, one, qnan], [one, qnan]),
            ];
            let [op, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            for (guest_wave, wave64) in [(32, false), (64, true)] {
                for ieee in [0, 1] {
                    let body = [
                        0xBA80_0901, 0, 0xBF80_0007, 0xBA80_0241, ieee, 0xBF80_0007, op, sources,
                    ];
                    let shader = with_float_bits(0, || {
                        build_cs_with(&body, false, [1, 1, 1], wave64, true)
                    });
                    let inputs = cases.map(|([a, b, c], expected)| [a, b, c, expected[ieee as usize]]);
                    run_cases(&shader, &inputs, |backend, [a, b, c, expected], actual| {
                        assert!(
                            bits_match_nan_aware(actual, expected),
                            "{backend} guest wave{guest_wave} IEEE={ieee} \
                             ({a:08x}, {b:08x}, {c:08x}): got {actual:08x}, expected {expected:08x}",
                        );
                    });
                }
            }
        }

        #[test]
        fn med3_ieee_follows_sgpr_mode_writes() {
            let one = 1.0f32.to_bits();
            let neg_one = (-1.0f32).to_bits();
            let snan = 0x7F81_2345;
            let neg_snan = 0xFF82_3456;
            let samples = [
                ([snan, neg_one, one, 0], neg_one),
                ([snan, neg_one, one, 1], one),
                ([snan, neg_one, one, 0], neg_one),
                ([snan, neg_one, one, 2], neg_one),
                ([snan, neg_one, one, 3], one),
                ([neg_one, one, neg_snan, 0], neg_one),
                ([neg_one, one, neg_snan, 1], 0xFFC2_3456),
            ];
            let inputs = samples.map(|(input, _)| input);
            let [med3, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            let write_ieee = 0xB983_0241;
            let wait = 0xBF80_0007;
            let arithmetic = [write_ieee, wait, med3, sources];
            let read_ieee = [write_ieee, wait, 0xB906_0241, vop1(0x001, 0, sgpr(6))];

            for (guest_wave, wave64) in [(32, false), (64, true)] {
                let build = |body: &[u32]| with_float_bits(0, || build_cs_with(body, false, [1, 1, 1], wave64, true));
                run_cases(&build(&arithmetic), &inputs, |backend, input, actual| {
                    let &(_, expected) = samples.iter().find(|(bits, _)| *bits == input).unwrap();
                    assert_eq!(
                        actual, expected,
                        "{backend} guest wave{guest_wave} MED3 inputs {input:08x?}: got {actual:08x}, expected {expected:08x}",
                    );
                });
                run_cases(&build(&read_ieee), &inputs, |backend, input, actual| {
                    assert_eq!(
                        actual, input[3] & 1,
                        "{backend} guest wave{guest_wave} MODE.IEEE read after writing s3={:08x}", input[3],
                    );
                });
            }
        }

        #[test]
        fn med3_bit2_matches_baseline_for_all_permutations_and_edge_cases() {
            let single_cases: Vec<[u32; 4]> = EDGE_F32.iter().map(|&a| [a, 0, 0, 0]).collect();
            let configs: [(&str, u32, u32, [u32; 2]); 5] = [
                ("perm0 (v, 0, 1)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, vgpr(1), 128, 242)),
                ("perm1 (0, v, 1)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, 128, vgpr(1), 242)),
                ("perm2 (0, 1, v)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, 128, 242, vgpr(1))),
                ("reversed (v, 1, -1)", 1.0f32.to_bits(), (-1.0f32).to_bits(), vop3_med3(0, vgpr(1), 242, 243)),
                ("signed zeros (v, -0, +0)", 0x8000_0000, 0x0000_0000, vop3_med3(0, vgpr(1), 240, 128)),
            ];
            for (label, c1, c2, body) in configs {
                let body_vec: Vec<u32> = if c1 == 0x8000_0000 {
                    let mut v = v_mov_lit(2, 0x8000_0000).to_vec();
                    v.extend_from_slice(&vop3_med3(0, vgpr(1), vgpr(2), 128));
                    v
                } else {
                    body.to_vec()
                };
                let base = eval_shader(0, &body_vec, &single_cases);
                let fast = eval_shader(4, &body_vec, &single_cases);
                let lo_bits = if f32::from_bits(c1).total_cmp(&f32::from_bits(c2)).is_le() { c1 } else { c2 };
                for ((_, b_res), (backend, f_res)) in base.iter().zip(fast.iter()) {
                    for (&[a, ..], (&g0, &g1)) in single_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        if f32::from_bits(a).is_nan() {
                            if (lo_bits & 0x7FFF_FFFF) == 0 && (c2 & 0x7FFF_FFFF) == 0 && *backend == "warp" {
                                assert_eq!(g1 & 0x7FFF_FFFF, 0, "warp med3 {label} NaN input {a:#010x}: got {g1:#010x}");
                            } else {
                                assert_eq!(
                                    g1, lo_bits,
                                    "{backend} med3 {label} NaN input {a:#010x}: expected lo={lo_bits:#010x}, got {g1:#010x}"
                                );
                            }
                        } else if (g0 & 0x7FFF_FFFF) == 0
                            && (g1 & 0x7FFF_FFFF) == 0
                            && (*backend == "warp" || ((c1 & 0x7FFF_FFFF) == 0 && (c2 & 0x7FFF_FFFF) == 0))
                        {
                        } else {
                            assert_eq!(
                                g1, g0,
                                "{backend} med3 {label} input {a:#010x}: fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn all_bitmask_combinations_match_baseline_on_combined_shader() {
            let body = [
                vop2(0x10, 5, 2, vgpr(1)),
                vop2(0x0F, 6, 2, vgpr(1)),
                vop2(0x07, 7, 6, vgpr(5)),
                vop3_med3(0, vgpr(7), 243, 242)[0],
                vop3_med3(0, vgpr(7), 243, 242)[1],
            ];

            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    cases.push([a, b, 0, 0]);
                }
            }
            let base = eval_shader(0, &body, &cases);
            for mask in 1..=7u32 {
                let fast = eval_shader(mask, &body, &cases);
                for ((_, b_res), (backend, f_res)) in base.iter().zip(fast.iter()) {
                    for (&[a, b, ..], (&g0, &g1)) in cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        let both_zero = (a & 0x7FFF_FFFF) == 0 && (b & 0x7FFF_FFFF) == 0;
                        if both_zero && *backend == "warp" && (mask & 1 != 0) {
                            assert_eq!(g1 & 0x7FFF_FFFF, 0);
                        } else if f32::from_bits(g0).is_nan() && (mask & 4 != 0) {
                            assert_eq!(g1, (-1.0f32).to_bits());
                        } else {
                            assert!(
                                bits_match_nan_aware(g1, g0),
                                "{backend} combined mask={mask} ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn wave32_non_nvidia_keeps_host_float_disabled_while_nvidia_enables_it() {
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, false), 0);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, true), 0b111);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b101, true), 0b101);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b1000, false), 0);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b1000, true), 0b1000);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b1111, true), 0b1111);

            let max_body = [vop2(0x10, 0, 2, vgpr(1))];
            let prev_wave = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(true));
            let base_w32 = with_float_bits(0, || build_valu_cs(&max_body).dxil);
            let non_nv_w32 = with_float_bits(
                crate::emit::lower::resolve_host_float_bits(0b111, false),
                || build_valu_cs(&max_body).dxil,
            );
            let nv_w32 = with_float_bits(
                crate::emit::lower::resolve_host_float_bits(0b111, true),
                || build_valu_cs(&max_body).dxil,
            );
            crate::emit::lower::TEST_HOST_WAVE32.set(prev_wave);

            assert_eq!(base_w32, non_nv_w32, "wave32 non-NVIDIA must match baseline DXIL");
            assert_ne!(base_w32, nv_w32, "wave32 NVIDIA with LEILA_HOST_FLOAT must emit optimized DXIL");
        }
    }

    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;
    const fn v_cmp_eq_v0(k: u32) -> u32 {
        0x7C00_0000 | 0xC2 << 17 | (128 + k)
    }
    const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
    }
    const fn s_or_exec(s: u32) -> u32 {
        0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }
    const fn s_cbranch_execz(skip: u32) -> u32 {
        0xBF80_0000 | 8 << 16 | skip
    }

    const S_BARRIER: u32 = 0xBF8A_0000;
    const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
    }
    const fn s_or_exec64(s: u32) -> u32 {
        0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }

    fn translated(body: &[u32], threads: u32, wave64: bool, host_wave32: bool) -> (Vec<(bool, bool)>, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        build_cs_with(body, false, [threads, 1, 1], wave64, true);
        lower::TEST_HOST_WAVE32.set(was);
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, super::super::WIDENED.get())
    }

    fn handles_of(body: &[u32]) -> (Vec<(bool, bool)>, usize) {
        translated(body, 32, false, false)
    }

    fn all_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| !nonuniform)
    }

    fn all_non_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| nonuniform)
    }

    fn per_lane_skip() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        body
    }

    fn per_lane_skip64() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec64(20));
        body
    }

    #[test]
    fn a_descriptor_joined_from_two_edges_after_a_per_lane_skip_takes_the_skip_wave_wide() {
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_split_join_on_an_amd_host_falls_back_to_non_uniform() {
        for (body, threads, wave64, host_wave32) in
            [(per_lane_skip(), 32, false, false), (per_lane_skip64(), 64, true, false)]
        {
            let was = lower::TEST_SPLIT_JOIN_WIDENING.replace(Some(false));
            let (handles, widened) = translated(&body, threads, wave64, host_wave32);
            lower::TEST_SPLIT_JOIN_WIDENING.set(was);
            let case = format!("{threads} threads, wave64 {wave64}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    #[test]
    fn a_descriptor_joined_after_nested_per_lane_skips_takes_both_wave_wide() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(8)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([v_cmp_eq_v0(1), s_and_saveexec_vcc(21), s_cbranch_execz(2)]);
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_or_exec(21), s_or_exec(20)]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 2, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_wave32_join_on_a_wave32_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip(), 32, false, true);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_wave64_join_on_a_wave64_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip64(), 64, true, false);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_join_in_a_group_of_several_waves_falls_back_to_non_uniform() {
        for (body, threads, wave64, host_wave32) in [
            (per_lane_skip(), 128, false, true),
            (per_lane_skip(), 128, false, false),
            (per_lane_skip64(), 128, true, false),
        ] {
            let (handles, widened) = translated(&body, threads, wave64, host_wave32);
            let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    #[test]
    fn a_join_after_a_skip_holding_a_group_barrier_in_several_waves_falls_back_to_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([S_BARRIER, s_or_exec(20)]);
        for host_wave32 in [true, false] {
            let (handles, widened) = translated(&body, 128, false, host_wave32);
            assert_eq!(widened, 0, "wave32 host {host_wave32}: {handles:?}");
            assert!(all_non_uniform(&handles), "wave32 host {host_wave32}: {handles:?}");
        }
    }

    #[test]
    fn a_panic_inside_with_split_joins_restores_the_setting_before() {
        let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
        assert!(caught.is_err());
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
        lower::with_split_joins(|| {
            let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
            assert!(caught.is_err());
            let (handles, widened) = handles_of(&per_lane_skip());
            assert_eq!(widened, 0, "{handles:?}");
            assert!(all_non_uniform(&handles), "{handles:?}");
        });
    }

    fn mesh_handles_of(body: &[u32]) -> Vec<(bool, bool)> {
        let mut words = vec![s_mov_b32(9, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(12, 8));
        words.extend([0xD765_0000, 193 | 128 << 9]);
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 12, 0));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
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
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 32,
                max_vertices: 3,
                max_primitives: 1,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        assert_eq!(super::super::WIDENED.get(), 0, "a mesh program is not widened");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    fn mesh_export_folds(threads: u32, wave64: bool, host_wave32: bool) -> bool {
        let mut words = vec![0xD765_0000, 193 | 128 << 9];
        if wave64 {
            words.extend([0xD766_0000, 193 | 256 << 9]);
        }
        let exp = |target: u32, en: u32| [0xF800_0000 | 1 << 11 | target << 4 | en, 0];
        words.extend(exp(12, 0xF));
        words.extend(exp(20, 0x1));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads,
                max_vertices: threads,
                max_primitives: threads,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        let folds_before = super::super::shader::MESH_FOLDS.get();
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res);
        lower::TEST_HOST_WAVE32.set(was);
        let shader = shader.expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        super::super::shader::MESH_FOLDS.get() > folds_before
    }

    #[test]
    fn a_console_mesh_program_of_128_lanes_folds_through_emit_on_waves_of_32() {
        for wave64 in [false, true] {
            assert!(mesh_export_folds(128, wave64, true), "wave64 {wave64}, host wave32");
            assert!(!mesh_export_folds(128, wave64, false), "wave64 {wave64}, host wave64");
        }
        assert!(!mesh_export_folds(32, false, true), "one host wave");
    }

    #[test]
    fn mesh_wave32_switch_declares_wave_size_32_in_psv() {
        let mesh_psv = |enabled: bool, wave64: bool| -> (u32, u32) {
            let mut words: Vec<u32> = vec![0xD765_0000, 193 | 128 << 9];
            words.extend([0xF800_0000 | 1 << 11 | 12 << 4 | 0xF, 0]);
            words.push(0xBF81_0000);
            let native = NativeProgram {
                stage: HwStage::Ms,
                wave64,
                vgprs: 8,
                layout: Vec::new(),
                used: Vec::new(),
                io: StageIo::Ms(crate::native::MeshIo {
                    outputs: Vec::new(),
                    clip_cntl: 0,
                    threads: 32,
                    max_vertices: 32,
                    max_primitives: 32,
                    topology: 2,
                    lds_bytes: 0,
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let was = lower::TEST_MESH_WAVE32.replace(Some(enabled));
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
            let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
            lower::TEST_MESH_WAVE32.set(was);
            let out = crate::dxbc::Container::parse(&shader.dxil).expect("container");
            let psv = out.part(crate::dxbc::FourCC::PSV0).expect("PSV0");
            let u = |at: usize| u32::from_le_bytes(psv.data[at..at + 4].try_into().unwrap());
            (u(4 + 16), u(4 + 20))
        };
        assert_eq!(mesh_psv(false, false), (0, u32::MAX));
        assert_eq!(mesh_psv(true, false), (32, 32));
        assert_eq!(mesh_psv(true, true), (0, u32::MAX));
        assert!(lower::mesh_wave32_gate(true, true));
        assert!(!lower::mesh_wave32_gate(true, false));
        assert!(!lower::mesh_wave32_gate(false, true));
    }

    #[test]
    fn mesh_exact_switch_uses_the_request_counts() {
        let words: [u32; 8] = [
            0xBE80_0000u32 | 2 << 16 | 0x03 << 8 | 129,
            0x8000_0000 | 0x01e << 23 | 3 << 16 | 140 << 8 | 2,
            0x8000_0000 | 0x010 << 23 | 4 << 16 | 3 << 8 | 2,
            0xBE80_0000 | 124 << 16 | 0x03 << 8 | 4,
            0xBF84_0002,
            0xBF90_0009,
            0xBF81_0000,
            0xBF81_0000,
        ];
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 32,
                max_vertices: 32,
                max_primitives: 32,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let run = |on: bool| -> (Vec<u8>, Option<bool>) {
            let was = lower::meshexact::TEST_MESH_EXACT.replace(Some(on));
            let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
            lower::meshexact::TEST_MESH_EXACT.set(was);
            (shader.dxil, lower::meshexact::TEST_MESH_TOOK.get())
        };
        let (off, took_off) = run(false);
        let (on_dxil, took_on) = run(true);
        assert_eq!(took_off, Some(false));
        assert_eq!(took_on, Some(true), "the plan is live and the counts are taken");
        assert_ne!(off, on_dxil, "the count call and guards differ");
    }

    #[test]
    fn a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(12, 8));
        body.push(s_or_exec(20));
        let handles = mesh_handles_of(&body);
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_descriptor_loaded_once_in_a_mesh_program_is_uniform() {
        let handles = mesh_handles_of(&[]);
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_wave64_join_split_across_wave32_halves_falls_back_to_non_uniform() {
        for threads in [64, 128] {
            let (handles, widened) = translated(&per_lane_skip64(), threads, true, true);
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    #[test]
    fn a_descriptor_joined_after_a_skip_left_per_lane_falls_back_to_non_uniform() {
        let (handles, widened) = lower::with_split_joins(|| handles_of(&per_lane_skip()));
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_descriptor_joined_after_a_scalar_branch_stays_uniform() {
        let mut body = vec![
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
        ];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_descriptor_joined_beside_another_escaping_scalar_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![s_mov_b32(12, 128), v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_mov_b32(12, 133), s_or_exec(20), vop1(0x001, 0, sgpr(12))]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    #[test]
    fn a_descriptor_joined_after_an_execnz_skip_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), 0xBF80_0000 | 9 << 16 | 2];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    fn build_two_view_cs(body: &[u32]) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.push(S_ENDPGM);
        let used = |at: u32| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used: vec![used(0), used(8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    fn checked_device(warp: bool) -> Result<Host, String> {
        let gbv = std::env::var_os("LEILA_TEST_GBV").is_some();
        if gbv {
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug)
                    .map_err(|e| format!("LEILA_TEST_GBV: no debug interface: {}", e.message()))?;
                let d = debug.ok_or("LEILA_TEST_GBV: no ID3D12Debug1 for GPU-based validation")?;
                d.EnableDebugLayer();
                d.SetEnableGPUBasedValidation(true);
            }
        }
        let host = device(warp)?;
        if gbv {
            host.device
                .cast::<ID3D12InfoQueue>()
                .map_err(|e| format!("LEILA_TEST_GBV: the device has no info queue: {}", e.message()))?;
        }
        Ok(host)
    }

    fn clear_debug_messages(host: &Host) {
        if let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() {
            unsafe { queue.ClearStoredMessages() };
        }
    }

    fn debug_messages(host: &Host) -> Result<Vec<(i32, String)>, String> {
        let queue = host.device.cast::<ID3D12InfoQueue>().map_err(|e| format!("no info queue: {}", e.message()))?;
        let mut out = Vec::new();
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let m = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(m), &mut len).is_ok() {
                    let m = &*m;
                    let b = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    out.push((m.Severity.0, String::from_utf8_lossy(b).into_owned()));
                }
            }
        }
        Ok(out)
    }

    fn run_two_views(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 512, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 512, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let samplers: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            for k in 0..2u64 {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 64 * k,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k as usize * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            p.cast::<u32>().add(1).write(1);
            lists.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress()),
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) | (RootType::Table, 1) => 0,
                    (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &target, 0, 512);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), 128).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    #[test]
    fn lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded() {
        let gbv = std::env::var_os("LEILA_TEST_GBV").is_some();
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let body = [
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            s_mov_b32(13, 128 + 32),
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            0xBF80_0000 | 8 << 16 | 2,
            s_load_dwordx4_at(8, 4, 13)[0],
            s_load_dwordx4_at(8, 4, 13)[1],
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            0x1A << 25 | 1 << 17 | (128 + 2),
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ];
        let shader = build_two_view_cs(&body);
        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("{backend}: no device: {e}");
                    skipped.push(format!("{backend}: no device: {e}"));
                    continue;
                }
            };
            clear_debug_messages(&host);
            if let Err(e) = host.compute_pipeline(&shader) {
                eprintln!("{backend}: no pipeline: {e}");
                skipped.push(format!("{backend}: no pipeline: {e}"));
                continue;
            }
            let got = run_two_views(&host, &shader);
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(e) if gbv => panic!("{backend}: LEILA_TEST_GBV: {e}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!("{backend}: debug layer message of severity {severity}: {m}"));
                }
            }
            ran.push(backend);
            let words = match got {
                Ok(words) => words,
                Err(e) => panic!("{backend}: {e}"),
            };
            let by: Vec<char> = (0..32)
                .map(|lane| match (words[lane + 1], words[64 + lane + 1]) {
                    (0, 1) => 'B',
                    (1, 0) => 'A',
                    (0, 0) => '-',
                    _ => '?',
                })
                .collect();
            let by: String = by.into_iter().collect();
            eprintln!("{backend}: lanes 0..31 stored through {by}");
            if by != "B".repeat(32) {
                wrong.push(format!("{backend}: a lane that skipped the region stored through another view: {by}"));
            }
        }
        if gbv {
            assert!(ran.contains(&"hardware"), "LEILA_TEST_GBV: the hardware backend did not run ({})", skipped.join("; "));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    const fn buffer_atomic(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, glc: bool) -> [u32; 2] {
        let [w0, w1] = mubuf(op, vdata, vaddr, srsrc, idxen, 0);
        [w0 | (glc as u32) << 14, w1]
    }

    fn atomic_ops(op: u8, heap: bool) -> Vec<String> {
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 129), vop1(0x001, 0, 135), vop1(0x001, 1, 131)];
        let srsrc = if heap {
            body.extend(s_load_dwordx4_at(12, 6, 3));
            12
        } else {
            8
        };
        body.extend(buffer_atomic(op, 0, 5, srsrc, heap, true));
        let (_, ops) = super::super::shader::recording(|| build_cs(&body, heap));
        ops
    }

    fn after<'a>(ops: &'a [String], handle: &str) -> Vec<&'a str> {
        let at = ops.iter().position(|o| o == handle).unwrap_or_else(|| panic!("no {handle} in {ops:?}"));
        ops[at + 1..].iter().map(String::as_str).collect()
    }

    #[test]
    fn heap_atomics_go_typed_through_integer_views_and_raw_elsewhere() {
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let ops = atomic_ops(op, true);
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&ops, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {ops:?}");
            }
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {ops:?}");
            assert!(ops.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {ops:?}");

            let ops = atomic_ops(op, false);
            assert!(!ops.iter().any(|o| o.starts_with("handle 0x100a")), "no typed handle: {ops:?}");
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 1, "{ops:?}");
        }
    }

    #[test]
    fn scoped_reachability_witness() {
        let plain: Vec<u32> = Vec::new();
        let skip32 = per_lane_skip();
        let skip64 = per_lane_skip64();
        let cross_half = [0xD765_0001u32, 193 | (128 << 9)];
        let mut saw_own_positive = false;
        for wave64 in [false, true] {
            let skip = if wave64 { &skip64 } else { &skip32 };
            let bodies: [(&str, &[u32]); 3] = [
                ("plain", &plain),
                ("per_lane_skip", skip),
                ("cross_half", &cross_half),
            ];
            for threads in [32u32, 64, 128] {
                for host_wave32 in [false, true] {
                    for (label, body) in bodies {
                        super::super::own_bits::FIND_HITS.set(0);
                        super::super::alike::FIND_HITS.set(0);
                        lower::rayquery::SYNTHETIC_HITS.set(0);
                        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
                        let _ = build_cs_with(body, false, [threads, 1, 1], wave64, true);
                        lower::TEST_HOST_WAVE32.set(was);

                        let program = NativeProgram {
                            stage: HwStage::Cs,
                            wave64,
                            vgprs: 8,
                            layout: Vec::new(),
                            used: Vec::new(),
                            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [threads, 1, 1] }),
                            code: Vec::new(),
                        };
                        let gate13 = super::super::by_hash::tag13_gate(&program, host_wave32);
                        let own_hits = super::super::own_bits::FIND_HITS.get();
                        let alike_hits = super::super::alike::FIND_HITS.get();
                        let syn_hits = lower::rayquery::SYNTHETIC_HITS.get();
                        assert!(
                            own_hits == 0 || gate13,
                            "own_bits ran without tag 13 gate ({label}, wave64={wave64}, threads={threads}, host32={host_wave32})"
                        );
                        if own_hits > 0 {
                            saw_own_positive = true;
                        }
                        assert_eq!(alike_hits, 0, "alike ran for unlisted shader");
                        assert_eq!(syn_hits, 0, "synthetic ran for unlisted shader");
                    }
                }
            }
        }
        assert!(saw_own_positive, "expected at least one wave64>32 on wave32-host case to run own_bits::find");
    }

    mod cmp_class_gpu_tests {
        use super::*;
        use crate::emit::host;

        const fn vop2(op: u32, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
            ((op & 0x3F) << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (src0 as u32 & 0x1FF)
        }

        #[test]
        fn cmp_class_constant_masks_match_dynamic_mask_on_gpu() {
            let _one = host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Ok(host) = device(false).or_else(|_| device(true)) else {
                return;
            };
            let pos = [
                0x003, 0x002, 0x001, 0x204, 0x207, 0x060, 0x040, 0x020, 0x200, 0x004, 0x108, 0x090, 0x0F0, 0x30C,
                0x1C0, 0x3C0, 0x180, 0x380, 0x100, 0x080, 0x0C0, 0x038, 0x03C, 0x018, 0x01C, 0x008, 0x010, 0x030,
            ];
            let mut masks = vec![0x000, 0x3FF, 0x3FC, 0x1F8, 0x1FB, 0x39F];
            masks.extend(pos);
            masks.extend(pos.map(|m| 0x3FF ^ m));
            let f32_bits = [
                0x0000_0000, 0x0000_0001, 0x0040_0000, 0x007F_FFFF, 0x0080_0000, 0x3F80_0000, 0x7F7F_FFFF,
                0x7F80_0000, 0x7F80_0001, 0x7FBF_FFFF, 0x7FC0_0000, 0x7FFF_FFFF,
            ];
            let f16_bits = [
                0x0000, 0x0001, 0x0200, 0x03FF, 0x0400, 0x3C00, 0x7BFF, 0x7C00, 0x7C01, 0x7DFF, 0x7E00, 0x7FFF,
            ];
            for (op, f16, bits) in [
                (0x088u32, false, f32_bits.map(|b| b as u32).to_vec()),
                (0x08F, true, f16_bits.map(|b| b as u32).to_vec()),
            ] {
                let sign = if f16 { 0x8000 } else { 0x8000_0000 };
                let bits: Vec<u32> = bits.iter().flat_map(|&b| [b, b | sign]).collect();
                let program = |src1: u32, literal: Option<u32>| {
                    let mut body = vec![vop1(0x001, 5, 129), 0x35 << 26 | op << 16 | 106, src1 << 9 | 257];
                    body.extend(literal);
                    body.push(vop2(0x01, 0, 128, 5));
                    build_valu_cs(&body)
                };
                let generic = program(258, None);
                for &mask in &masks {
                    let cases: Vec<[u32; 4]> = bits.iter().map(|&b| [b, mask, 0, 0]).collect();
                    let fast = run(&host, &program(0xFF, Some(mask)), &cases, None).expect("constant mask");
                    let want = run(&host, &generic, &cases, None).expect("mask in a register");
                    assert_eq!(fast, want, "f16 {f16} mask {mask:#05x} bits {bits:x?}");
                }
            }
        }
    }

    #[test]
    fn p4_4_wave64_readfirstlane_cached_ballot_exec_halves() {
        let _gpu_lock = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sop1 = |op: u32, sdst: u8, src0: u8| -> u32 {
            0xBE80_0000 | (u32::from(sdst) << 16) | (op << 8) | u32::from(src0)
        };
        let sop2 = |op: u32, sdst: u8, src0: u8, src1: u8| -> u32 {
            (2u32 << 30)
                | (op << 23)
                | (u32::from(sdst) << 16)
                | (u32::from(src1) << 8)
                | u32::from(src0)
        };
        let vopc = |op: u32, vsrc1: u8, src0: u16| -> u32 {
            0x7C00_0000 | (op << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let body = |cmp: u32| -> Vec<u32> {
            vec![
                vopc(cmp, 0, 0),
                s_and_saveexec_vcc64(20),
                sop1(0x10, 23, 106),
                vop1(0x002, 22, vgpr(0)),
                sop1(0x04, 126, 20),
                sop2(0x1E, 23, 23, 128 + 8),
                sop2(0x10, 22, 22, 23),
                vop1(0x001, 0, sgpr(22)),
            ]
        };
        struct ResetWave32(Option<bool>);
        impl Drop for ResetWave32 {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _wave_reset = ResetWave32(lower::TEST_HOST_WAVE32.replace(Some(true)));
        let ge = super::super::shader::recording(|| {
            build_cs_with(&body(0xC3), false, [64, 1, 1], true, false)
        })
        .0;
        let lt = super::super::shader::recording(|| {
            build_cs_with(&body(0xC4), false, [64, 1, 1], true, false)
        })
        .0;
        let ge_cases = [[10u32, 0, 0, 0], [40, 0, 0, 0], [64, 0, 0, 0]];
        let ge_expected = [10u32 | (54 << 8), 40 | (24 << 8), 0];
        let lt_cases = [[20u32, 0, 0, 0], [0, 0, 0, 0], [64, 0, 0, 0]];
        let lt_expected = [20u32 << 8, 0, 64 << 8];
        let host = match device(false) {
            Ok(h) => h,
            Err(_) => return,
        };
        let mut opts1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        let supports_wave32 = unsafe {
            host.device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS1,
                    std::ptr::from_mut(&mut opts1).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
                )
                .is_ok()
        } && opts1.WaveLaneCountMin <= 32
            && opts1.WaveLaneCountMax >= 32;
        if !supports_wave32 {
            return;
        }
        let got = run(&host, &ge, &ge_cases, None).expect("cached readfirstlane, s0 <= v0");
        assert_eq!(got, ge_expected, "cached-ballot readfirstlane, lanes s0..63");
        let got = run(&host, &lt, &lt_cases, None).expect("cached readfirstlane, s0 > v0");
        assert_eq!(got, lt_expected, "cached-ballot readfirstlane, lanes 0..s0");
    }

    #[test]
    fn wave_made_removes_the_first_lane_exchange_of_a_scalar_made_value() {
        let vop3 = |op: u32, vdst: u8, src0: u16, src1: u16, src2: u16| -> [u32; 2] {
            [
                0xD400_0000 | (op & 0x3FF) << 16 | u32::from(vdst),
                u32::from(src0) | u32::from(src1) << 9 | u32::from(src2) << 18,
            ]
        };
        let mut body = vec![vop1(0x002, 22, vgpr(1))];
        body.extend(vop3(0x360, 23, 256 + 1, 128, 0));
        body.push(vop1(0x001, 0, sgpr(22)));
        struct Reset(Option<bool>, Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
                lower::TEST_WAVE_MADE.set(self.1);
            }
        }
        let old_wave = lower::TEST_HOST_WAVE32.replace(Some(true));
        let old_made = lower::TEST_WAVE_MADE.replace(Some(false));
        let _reset = Reset(old_wave, old_made);
        let run = |made: bool| -> Vec<String> {
            lower::TEST_WAVE_MADE.set(Some(made));
            super::super::shader::recording(|| build_cs_with(&body, false, [64, 1, 1], true, true)).1
        };
        let off = run(false);
        let on = run(true);
        let count = |names: &[String], what: &str| names.iter().filter(|n| n.as_str() == what).count();
        assert!(
            count(&on, "barrier") <= count(&off, "barrier"),
            "barriers off {} on {}: {on:?}",
            count(&off, "barrier"),
            count(&on, "barrier")
        );
        assert!(
            count(&on, "waveReadLaneFirst.i32") < count(&off, "waveReadLaneFirst.i32"),
            "first-lane reads off {} on {}",
            count(&off, "waveReadLaneFirst.i32"),
            count(&on, "waveReadLaneFirst.i32")
        );
    }

    mod bfe_tests {
        use super::*;
        use crate::emit::{HostShader, host};

        const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
            [
                (0x35 << 26) | ((op as u32 & 0x3FF) << 16) | vdst as u32,
                ((src2 as u32 & 0x1FF) << 18) | ((src1 as u32 & 0x1FF) << 9) | (src0 as u32 & 0x1FF),
            ]
        }
        const fn sop2(op: u8, sdst: u8, src0: u8, src1: u8) -> u32 {
            (0x2 << 30)
                | ((op as u32 & 0x7F) << 23)
                | ((sdst as u32 & 0x7F) << 16)
                | ((src1 as u32) << 8)
                | src0 as u32
        }

        fn run_both_backends(sh: &HostShader, cases: &[[u32; 4]]) -> Vec<(&'static str, Vec<u32>)> {
            let _one = host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::new();
            for (warp, label) in [(false, "hardware"), (true, "warp")] {
                if let Ok(host) = device(warp) {
                    let res = run(&host, sh, cases, None)
                        .unwrap_or_else(|e| panic!("{label} dispatch failed: {e}"));
                    out.push((label, res));
                }
            }
            assert!(!out.is_empty(), "neither hardware nor WARP D3D12 device available");
            out
        }

        #[test]
        fn bfe_ubfe_ibfe_and_sbfe_match_rdna2_on_gpu() {
            let ref_bfe = |a: u32, off: u32, w: u32, signed: bool| -> u32 {
                let off = off & 31;
                if w >= 32 {
                    if signed { ((a as i32) >> off) as u32 } else { a >> off }
                } else if w == 0 {
                    0
                } else if w + off < 32 {
                    if signed {
                        (((a << (32 - w - off)) as i32) >> (32 - w)) as u32
                    } else {
                        (a << (32 - w - off)) >> (32 - w)
                    }
                } else if signed {
                    ((a as i32) >> off) as u32
                } else {
                    a >> off
                }
            };

            let cases: Vec<[u32; 4]> = vec![
                [0xDEAD_BEEF, 0, 8, 0],
                [0xDEAD_BEEF, 4, 12, 0],
                [0xDEAD_BEEF, 24, 10, 0],
                [0x7EAD_BEEF, 24, 10, 0],
                [0x8000_0001, 0, 1, 0],
                [0x8000_0001, 31, 1, 0],
                [0xABCD_1234, 5, 0, 0],
                [0xABCD_1234, 3, 31, 0],
                [0xABCD_1234, 5, 32, 0],
                [0xF000_0000, 4, 48, 0],
            ];

            for (op, signed, label) in [(0x148u16, false, "v_bfe_u32"), (0x149u16, true, "v_bfe_i32")] {
                let body = vop3(op, 0, vgpr(1), vgpr(2), vgpr(3));
                let sh = build_valu_cs(&body);
                for (backend, res) in run_both_backends(&sh, &cases) {
                    for (&[a, off, w, _], &got) in cases.iter().zip(res.iter()) {
                        let want = ref_bfe(a, off, w & 31, signed);
                        assert_eq!(got, want, "{label} ({backend}) a={a:#x} off={off} w={w}");
                    }
                }
            }

            let s_cases: Vec<[u32; 4]> = cases
                .iter()
                .map(|&[a, off, w, _]| [a, (w << 16) | (off & 31), 0, 0])
                .collect();
            for (op, signed, label) in [(0x27u8, false, "s_bfe_u32"), (0x28u8, true, "s_bfe_i32")] {
                let body = [sop2(op, 12, 0, 1), vop1(0x001, 0, sgpr(12))];
                let sh = build_valu_cs(&body);
                for (backend, res) in run_both_backends(&sh, &s_cases) {
                    for (&[a, off, w, _], &got) in cases.iter().zip(res.iter()) {
                        let want = ref_bfe(a, off, w & 0x7F, signed);
                        assert_eq!(got, want, "{label} ({backend}) a={a:#x} off={off} w={w}");
                    }
                }
            }

            let inputs: Vec<[u32; 4]> = vec![
                [0xDEAD_BEEF, 0, 0, 0],
                [0x7EAD_BEEF, 0, 0, 0],
                [0x8000_0001, 0, 0, 0],
                [0x0000_0000, 0, 0, 0],
            ];
            for (off, w) in [(5u32, 0u32), (24, 10), (5, 32), (4, 48)] {
                let lit = (w << 16) | (off & 31);
                for (op, signed, label) in [(0x27u8, false, "s_bfe_u32_lit"), (0x28u8, true, "s_bfe_i32_lit")] {
                    let body = [sop2(op, 12, 0, 0xFF), lit, vop1(0x001, 0, sgpr(12))];
                    let sh = build_valu_cs(&body);
                    for (backend, res) in run_both_backends(&sh, &inputs) {
                        for (&[a, ..], &got) in inputs.iter().zip(res.iter()) {
                            let want = ref_bfe(a, off, w, signed);
                            assert_eq!(got, want, "{label} ({backend}) a={a:#x} off={off} w={w}");
                        }
                    }
                }
            }
        }
    }

    fn scalar_select_body(elem: u32, access: &[u32], out: &[u32]) -> Vec<u32> {
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128 + elem as u16)];
        body.extend(s_load_dwordx4_at(12, 6, 3));
        body.extend(s_load_dwordx4_at(16, 6, 2));
        body.push(sopc(0x07, 3, 0x80));
        for k in 0..4u8 {
            body.push(sop2(0x0A, 20 + k, 12 + k, 16 + k));
        }
        body.extend_from_slice(access);
        body.extend_from_slice(out);
        body
    }

    fn scalar_phi_body(elem: u32, access: &[u32], out: &[u32]) -> Vec<u32> {
        let then_load = s_load_dwordx4_at(20, 6, 3);
        let else_load = s_load_dwordx4_at(20, 6, 2);
        let then_words = (then_load.len() + 1) as i16;
        let else_words = else_load.len() as i16;
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128 + elem as u16)];
        body.push(sopc(0x07, 3, 0x80));
        body.push(sopp(0x04, then_words));
        body.extend(then_load);
        body.push(sopp(0x02, else_words));
        body.extend(else_load);
        body.extend_from_slice(access);
        body.extend_from_slice(out);
        body
    }

    fn assert_scalar_composite_both_arms(use_phi: bool) {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        let label = if use_phi { "Phi" } else { "Select" };
        let build = |elem: u32, access: [u32; 2], out: [u32; 2]| {
            let body = if use_phi {
                scalar_phi_body(elem, &access, &out)
            } else {
                scalar_select_body(elem, &access, &out)
            };
            build_cs_checked(
                &body,
                true,
                |res| {
                    assert!(
                        res.descriptors.iter().any(|d| if use_phi {
                            matches!(d.source, resource::Source::Phi { .. })
                        } else {
                            matches!(d.source, resource::Source::Select { .. })
                        }),
                        "expected Source::{label} descriptor, got {:?}",
                        res.descriptors
                    );
                },
                |_| {},
            )
        };
        let store = mubuf(0x87, 1, 5, 20, true, 0);
        let stores = [mubuf(0x0C, 0, 0, 8, false, 64), mubuf(0x0C, 0, 0, 8, false, 68)];
        let load = mubuf(0x83, 6, 5, 20, true, 0);
        let loads = [6, 7].map(|r| [vop1(0x001, 0, vgpr(r)), vop1(0x001, 0, vgpr(r))]);
        let views = [
            (DXGI_FORMAT_R16G16B16A16_UINT, 8 | VIEW_INTEGER, [0xBEEF_1234u32, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_SINT, 8 | VIEW_INTEGER | VIEW_SIGNED, [0xBEEF_1234, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, [0x4000_3C00, 0x3555_C200]),
        ];
        let mut wrong = Vec::new();
        for (format, stride, data) in views {
            for k in 0..2 {
                for (what, slot, access, out, view) in [
                    ("stored", 1u32, store, stores[k], TestView::Store),
                    ("loaded", 2, load, loads[k], TestView::Read(data)),
                ] {
                    let typed = Typed { slot, format, stride, view };
                    let cases = [
                        [data[0], data[1], 0, 32 * slot],
                        [data[0], data[1], 32 * slot, 0],
                    ];
                    run_cases_with(&build(0, access, out), &cases, Some(typed), |backend, case, got| {
                        let arm = if case[3] != 0 { "arm1(s3!=0)" } else { "arm0(s3==0)" };
                        let want = data[k];
                        if got != want {
                            wrong.push(format!(
                                "{backend} ({label}, {arm}): {format:?} ({stride:#x}), dword {k} {what}: {got:#010x}, want {want:#010x}"
                            ));
                        }
                    });
                }
            }
        }

        let typed_d16 = build(1, mubuf(0x81, 6, 5, 20, true, 0), [vop1(0x001, 0, vgpr(6)), vop1(0x001, 0, vgpr(6))]);
        let indexed_dword = build(1, mubuf(0x0C, 0, 5, 20, true, 0), [vop1(0x001, 0, vgpr(0)), vop1(0x001, 0, vgpr(0))]);
        let typed_pairs: &[([u32; 2], u32, &str)] = &[
            ([1, 0], 0xBEEF_1234, "arm0(s3==0) R16G16_UINT"),
            ([2, 0], 0x4000_3C00, "arm0(s3==0) R16G16B16A16_FLOAT"),
            ([3, 0], 0x8001_7FFF, "arm0(s3==0) R16G16_SINT"),
            ([2, 1], 0xBEEF_1234, "arm1(s3!=0) R16G16_UINT over FLOAT arm0"),
            ([1, 2], 0x4000_3C00, "arm1(s3!=0) FLOAT over UINT arm0"),
            ([2, 3], 0x8001_7FFF, "arm1(s3!=0) SINT over FLOAT arm0"),
        ];
        let stride_pairs: &[([u32; 2], u32, &str)] = &[
            ([4, 0], 0xBEEF_1234, "arm0(s3==0) stride 4|VIEW_INTEGER"),
            ([5, 0], 0x3555_C200, "arm0(s3==0) stride 12"),
            ([5, 4], 0xBEEF_1234, "arm1(s3!=0) stride 4 over stride-12 arm0"),
            ([4, 5], 0x3555_C200, "arm1(s3!=0) stride 12 over stride-4 arm0"),
        ];
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (backend, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {backend} device ({e}); skipped");
                    continue;
                }
            };
            for (mode, shader, cases) in [
                ("typed_d16", &typed_d16, typed_pairs),
                ("indexed_dword", &indexed_dword, stride_pairs),
            ] {
                let pairs: Vec<[u32; 2]> = cases.iter().map(|c| c.0).collect();
                let got = run_multi_slot_cases(&host, shader, &pairs)
                    .unwrap_or_else(|e| panic!("{backend} ({label}, {mode}): {e}"));
                for ((slots, want, desc), words) in cases.iter().zip(got) {
                    let actual = words[0];
                    if actual != *want {
                        wrong.push(format!(
                            "{backend} ({label}, {mode}, {desc}, slots={slots:?}): got {actual:#010x}, want {want:#010x}"
                        ));
                    }
                }
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn d16_integer_view_through_select_keeps_its_bits() {
        assert_scalar_composite_both_arms(false);
    }

    #[test]
    fn d16_integer_view_through_phi_keeps_its_bits() {
        assert_scalar_composite_both_arms(true);
    }

    #[test]
    fn composite_slot_word_reuses_single_phi_or_select_across_stride_and_integer_view() {
        let single_d16 = mubuf(0x83, 6, 5, 20, true, 0);
        let double_d16 = [
            mubuf(0x83, 6, 5, 20, true, 0)[0],
            mubuf(0x83, 6, 5, 20, true, 0)[1],
            mubuf(0x83, 6, 5, 20, true, 0)[0],
            mubuf(0x83, 6, 5, 20, true, 0)[1],
        ];
        let out = [vop1(0x001, 0, vgpr(6))];

        for (label, use_phi) in [("Select", false), ("Phi", true)] {
            for (count_label, access) in [("single d16", &single_d16[..]), ("two d16 loads", &double_d16[..])] {
                let body = if use_phi {
                    scalar_phi_body(0, access, &out)
                } else {
                    scalar_select_body(0, access, &out)
                };
                build_cs_checked(
                    &body,
                    true,
                    |res| {
                        assert!(
                            res.descriptors.iter().any(|d| if use_phi {
                                matches!(d.source, resource::Source::Phi { .. })
                            } else {
                                matches!(d.source, resource::Source::Select { .. })
                            }),
                            "{label} ({count_label}): unexpected descriptors {:?}",
                            res.descriptors
                        );
                    },
                    |lowered| {
                        assert_eq!(
                            lowered.slot_word_composites_emitted, 1,
                            "{label} ({count_label}): expected 1 cached composite slot_word select/phi, got {}",
                            lowered.slot_word_composites_emitted
                        );
                        assert_eq!(
                            lowered.slot_word_loads_emitted, 2,
                            "{label} ({count_label}): expected 2 SLOT_STRIDES loads (1 per arm), got {}",
                            lowered.slot_word_loads_emitted
                        );
                    },
                );
            }
        }

        fn count_composites(src: &resource::Source) -> u32 {
            match src {
                resource::Source::Select { args, .. }
                | resource::Source::Lanes { args, .. }
                | resource::Source::Phi { args, .. } => {
                    1 + args.iter().map(count_composites).sum::<u32>()
                }
                resource::Source::LanePhi { args, .. } => {
                    1 + args.iter().flatten().map(count_composites).sum::<u32>()
                }
                _ => 0,
            }
        }
        let (native, p, st, io, res) = build_lane_phi_ir(0x81, false);
        let expected_lane_phis = res
            .descriptors
            .iter()
            .find(|d| matches!(d.source, resource::Source::LanePhi { .. }))
            .map(|d| count_composites(&d.source))
            .expect("LanePhi descriptor");
        assert!(expected_lane_phis >= 1, "expected at least one LanePhi node");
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
        .expect("lower LanePhi");
        assert_eq!(
            lowered.slot_word_composites_emitted, expected_lane_phis,
            "LanePhi: expected {expected_lane_phis} cached composite slot_word phi(s) (1 per composite node across slot_stride + integer_view), got {}",
            lowered.slot_word_composites_emitted
        );
        assert_eq!(
            lowered.slot_word_loads_emitted, 2,
            "LanePhi: expected 2 SLOT_STRIDES loads (1 per arm), got {}",
            lowered.slot_word_loads_emitted
        );
    }

    fn build_loop_header_phi_cs(load_op: u8) -> HostShader {
        let mut words = vec![
            s_mov_b32(5, 0x80),
            s_mov_b32(7, 0x80),
        ];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.push(vop1(0x001, 5, 128 + 1));
        words.extend_from_slice(&s_load_dwordx4_at(20, 6, 2));
        words.push(s_mov_b32(16, 0x80));

        let header_start = words.len();
        words.extend_from_slice(&mubuf(load_op, 6, 5, 20, true, 0));
        words.push(vop1(0x001, 2, sgpr(16)));
        words.push(0x1A << 25 | 2 << 17 | 2 << 9 | (128 + 2));
        words.extend_from_slice(&[
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 6 << 8 | 2,
        ]);
        let latch_load = s_load_dwordx4_at(20, 6, 3);
        let latch_words = (latch_load.len() + 2) as i16;
        words.push(sopc(0x06, 16, 0x80));
        words.push(sopp(0x04, latch_words));

        words.extend_from_slice(&latch_load);
        words.push(s_mov_b32(16, 0x81));
        let back_offset = -((words.len() - header_start + 1) as i16);
        words.push(sopp(0x02, back_offset));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
                RootParam { root: RootType::ResourceHeap, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 6, slot: 2 },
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
            io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let order = ir::reverse_postorder(&p.blocks);
        let mut rpo = vec![usize::MAX; p.blocks.len()];
        for (n, &b) in order.iter().enumerate() {
            rpo[b] = n;
        }
        let loop_phi = res
            .descriptors
            .iter()
            .find_map(|d| match &d.source {
                resource::Source::Phi { block, args } => Some((*block, args.len())),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected loop-header Source::Phi, got {:?}", res.descriptors));
        assert_eq!(loop_phi.1, 2, "expected 2 predecessors on loop header phi");
        assert!(
            p.blocks[loop_phi.0].preds.iter().any(|&q| rpo[q] >= rpo[loop_phi.0]),
            "expected loop-header phi at block {} to have a back-edge predecessor (preds={:?}, rpo={rpo:?})",
            loop_phi.0,
            p.blocks[loop_phi.0].preds
        );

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
        .expect("lower loop-header phi");
        assert_eq!(
            lowered.slot_word_composites_emitted, 1,
            "loop-header phi: expected 1 cached composite slot_word phi, got {}",
            lowered.slot_word_composites_emitted
        );
        assert_eq!(
            lowered.slot_word_loads_emitted, 2,
            "loop-header phi: expected 2 SLOT_STRIDES loads (entry + back-edge), got {}",
            lowered.slot_word_loads_emitted
        );
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            static_samplers: Vec::new(),
            samplers: lowered.samplers,
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: res.root_indexed_views,
            half_views: lowered.half_views,
            half_accesses: lowered.half_accesses,
            lds_meetings: lowered.lds_meetings,
            constant_reads: lowered.constant_reads,
            slot_views: lowered.slot_views,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    #[test]
    fn resource_heap_view_through_loop_header_phi_patches_back_edge() {
        let typed_shader = build_loop_header_phi_cs(0x81);
        let indexed_shader = build_loop_header_phi_cs(0x0C);
        let typed_cases: &[([u32; 2], u32, u32)] = &[
            ([1, 2], 0xBEEF_1234, 0x4000_3C00),
            ([2, 1], 0x4000_3C00, 0xBEEF_1234),
            ([3, 2], 0x8001_7FFF, 0x4000_3C00),
        ];
        let indexed_cases: &[([u32; 2], u32, u32)] = &[
            ([4, 5], 0xBEEF_1234, 0x3555_C200),
            ([5, 4], 0x3555_C200, 0xBEEF_1234),
        ];

        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        let mut wrong = Vec::new();
        for (backend, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {backend} device ({e}); skipped");
                    continue;
                }
            };
            for (mode, shader, cases) in [
                ("typed_d16", &typed_shader, typed_cases),
                ("indexed_dword", &indexed_shader, indexed_cases),
            ] {
                let pairs: Vec<[u32; 2]> = cases.iter().map(|c| c.0).collect();
                let got = run_multi_slot_cases(&host, shader, &pairs)
                    .unwrap_or_else(|e| panic!("{backend} (loop_phi, {mode}): {e}"));
                for ((slots, want0, want1), out) in cases.iter().zip(got) {
                    if out[0] != *want0 || out[1] != *want1 {
                        wrong.push(format!(
                            "{backend} (loop_phi, {mode}, slots={slots:?}): got [{:#010x}, {:#010x}], want [{want0:#010x}, {want1:#010x}]",
                            out[0], out[1]
                        ));
                    }
                }
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    fn build_lane_phi_ir(
        load_op: u8,
        wave64: bool,
    ) -> (NativeProgram, ir::Program, structure::Structured, io::Io, resource::Resources) {
        let s_mov_mask = |dst: u8, src: u8| -> u32 {
            let op = if wave64 { 0x04 } else { 0x03 };
            0xBE80_0000 | u32::from(dst) << 16 | op << 8 | u32::from(src)
        };
        let save_then = if wave64 {
            s_and_saveexec_vcc64(20)
        } else {
            s_and_saveexec_vcc(20)
        };
        let flip_else = 0xBE80_0000 | 20 << 16 | (if wave64 { 0x27 } else { 0x3F }) << 8 | 20;
        let restore_if = if wave64 { s_or_exec64(20) } else { s_or_exec(20) };
        let retry_exec = sop2(if wave64 { 0x15 } else { 0x14 }, EXEC_LO as u8, 28, EXEC_LO as u8);

        let arm = |srsrc: u8, soffset: u8| -> Vec<u32> {
            let mut v = s_load_dwordx4_at(srsrc, 6, soffset).to_vec();
            for k in 0..4u8 {
                v.push(vop1(0x001, 8 + k, sgpr(srsrc + k)));
            }
            v
        };
        let then_arm = arm(12, 2);
        let else_arm = arm(16, 3);

        let mut words = vec![
            s_mov_b32(5, 0x80),
            s_mov_b32(7, 0x80),
        ];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.push(vop1(0x001, 5, 128 + 1));
        words.push(vop1(0x001, 6, 128));
        for k in 0..4u8 {
            words.push(vop1(0x001, 8 + k, 128));
        }
        words.push(0x1B << 25 | 1 << 17 | (128 + 1));
        words.push(0x7C00_0000 | 0xC2 << 17 | 1 << 9 | 128);
        words.push(save_then);
        words.push(s_cbranch_execz(then_arm.len() as u32));
        words.extend_from_slice(&then_arm);
        words.push(flip_else);
        words.push(s_cbranch_execz(else_arm.len() as u32));
        words.extend_from_slice(&else_arm);
        words.push(restore_if);
        words.push(s_mov_mask(22, EXEC_LO as u8));

        let mut waterfall = vec![s_mov_mask(28, EXEC_LO as u8)];
        for k in 0..4u8 {
            waterfall.push(vop1(0x002, 24 + k, vgpr(8 + k)));
        }
        for k in 0..4u8 {
            waterfall.push(0x7C00_0000 | 0xD2 << 17 | u32::from(8 + k) << 9 | u32::from(24 + k));
        }
        waterfall.extend_from_slice(&mubuf(load_op, 6, 5, 24, true, 0));
        waterfall.push(retry_exec);
        let loop_back = -((waterfall.len() + 1) as i16);
        waterfall.push(sopp(0x09, loop_back));
        words.extend_from_slice(&waterfall);

        words.push(s_mov_mask(EXEC_LO as u8, 22));
        words.push(0x1A << 25 | 2 << 17 | (128 + 2));
        words.extend_from_slice(&[
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 6 << 8 | 2,
        ]);
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 16,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
                RootParam { root: RootType::ResourceHeap, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 6, slot: 2 },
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
            io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [8, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        assert!(
            !res.descriptors.iter().any(|d| matches!(
                d.source,
                resource::Source::Phi { .. } | resource::Source::Select { .. } | resource::Source::Lanes { .. }
            )),
            "expected per-lane Source::LanePhi (not Phi/Select/Lanes), got {:?}",
            res.descriptors
        );
        let lane_phis: Vec<_> = res
            .descriptors
            .iter()
            .filter(|d| matches!(d.source, resource::Source::LanePhi { .. }))
            .collect();
        assert_eq!(
            lane_phis.len(),
            1,
            "expected load descriptor to be tracked as Source::LanePhi, got {:?}",
            res.descriptors
        );
        let load_inst = &p.blocks[lane_phis[0].site.0].insts[lane_phis[0].site.1];
        assert!(
            load_inst.name().starts_with("buffer_load_"),
            "expected Source::LanePhi on buffer_load_*, got {}",
            load_inst.name()
        );
        assert_eq!(lane_phis[0].source.leaves().len(), 2, "expected two joined heap leaves: {lane_phis:?}");
        let io = io::raise(&p, &native).expect("io::raise");
        (native, p, st, io, res)
    }

    fn build_lane_phi_cs(load_op: u8, wave64: bool) -> HostShader {
        let (native, p, st, io, res) = build_lane_phi_ir(load_op, wave64);
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    fn run_multi_slot_cases(host: &Host, shader: &HostShader, pairs: &[[u32; 2]]) -> Result<Vec<[u32; 8]>, String> {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = pairs.len() as u64;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 32 * n.max(1), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

            let src_words: [u32; 6] = [
                0xDEAD_0000,
                0xBEEF_1234,
                0x4000_3C00,
                0x3555_C200,
                0xCAFE_0000,
                0x8001_7FFF,
            ];
            let source_buf = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut q = std::ptr::null_mut();
            source_buf.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
            std::ptr::copy_nonoverlapping(src_words.as_ptr(), q.cast::<u32>(), src_words.len());
            source_buf.Unmap(0, None);

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let handle_at = |slot: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + slot * step };
            for slot in 0..16 {
                device.CreateUnorderedAccessView(&target, None, Some(&raw_uav), handle_at(slot));
            }
            let typed_srv = |format: DXGI_FORMAT, first: u64, count: u32| D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first,
                        NumElements: count,
                        ..Default::default()
                    },
                },
            };
            let raw_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 16,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateShaderResourceView(&source_buf, Some(&typed_srv(DXGI_FORMAT_R16G16_UINT, 0, 4)), handle_at(1));
            device.CreateShaderResourceView(&source_buf, Some(&typed_srv(DXGI_FORMAT_R16G16B16A16_FLOAT, 0, 3)), handle_at(2));
            device.CreateShaderResourceView(&source_buf, Some(&typed_srv(DXGI_FORMAT_R16G16_SINT, 4, 2)), handle_at(3));
            device.CreateShaderResourceView(&source_buf, Some(&raw_srv), handle_at(4));
            device.CreateShaderResourceView(&source_buf, Some(&raw_srv), handle_at(5));

            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            strides.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            let words = p.cast::<u32>();
            words.add(1).write(4 | VIEW_INTEGER);
            words.add(2).write(8);
            words.add(3).write(4 | VIEW_INTEGER | VIEW_SIGNED);
            words.add(4).write(4 | VIEW_INTEGER);
            words.add(5).write(12);
            strides.Unmap(0, None);

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_STRIDES => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, &[slot_a, slot_b]) in pairs.iter().enumerate() {
                let case = [0, 0, 32 * slot_a, 32 * slot_b];
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 32 * i as u64, &target, 0, 32);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let raw = std::slice::from_raw_parts(p.cast::<[u32; 8]>(), pairs.len()).to_vec();
            back.Unmap(0, None);
            Ok(raw)
        }
    }

    #[test]
    fn resource_heap_view_through_lane_phi_uses_each_lanes_stride_and_kind() {
        let typed_cases: &[([u32; 2], u32, u32)] = &[
            ([1, 2], 0xBEEF_1234, 0x4000_3C00),
            ([2, 1], 0x4000_3C00, 0xBEEF_1234),
            ([3, 2], 0x8001_7FFF, 0x4000_3C00),
        ];
        let indexed_cases: &[([u32; 2], u32, u32)] = &[
            ([4, 5], 0xBEEF_1234, 0x3555_C200),
            ([5, 4], 0x3555_C200, 0xBEEF_1234),
        ];

        let mut shaders = Vec::new();
        for wave64 in [false, true] {
            shaders.push(("typed_d16", wave64, build_lane_phi_cs(0x81, wave64), typed_cases));
            shaders.push(("indexed_dword", wave64, build_lane_phi_cs(0x0C, wave64), indexed_cases));
        }

        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        let mut wrong = Vec::new();
        for (backend, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {backend} device ({e}); skipped");
                    continue;
                }
            };
            for &(mode, wave64, ref shader, cases) in &shaders {
                let pairs: Vec<[u32; 2]> = cases.iter().map(|c| c.0).collect();
                let got = run_multi_slot_cases(&host, shader, &pairs)
                    .unwrap_or_else(|e| panic!("{backend} ({mode}, wave64={wave64}): {e}"));
                for ((slots, want_even, want_odd), lanes) in cases.iter().zip(got) {
                    for (lane, actual) in lanes.into_iter().enumerate() {
                        let want = if lane & 1 == 0 { *want_even } else { *want_odd };
                        if actual != want {
                            wrong.push(format!(
                                "{backend} ({mode}, wave64={wave64}, slots={slots:?}, lane={lane}): got {actual:#010x}, want {want:#010x}"
                            ));
                        }
                    }
                }
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    fn build_mixed_heap_table_scalar_cs(load_op: u8, use_phi: bool, table_first: bool) -> HostShader {
        let table_load = |dst: u8| -> [u32; 2] {
            let mut w = s_load_dwordx4(dst, 4);
            w[1] |= 32;
            w
        };
        let mut words = vec![
            s_mov_b32(5, 0x80),
            s_mov_b32(7, 0x80),
        ];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.push(vop1(0x001, 5, 128 + 1));
        words.push(vop1(0x001, 0, 128));
        if use_phi {
            let (then_load, else_load) = if table_first {
                (table_load(20), s_load_dwordx4_at(20, 6, 3))
            } else {
                (s_load_dwordx4_at(20, 6, 3), table_load(20))
            };
            words.push(sopc(0x07, 3, 0x80));
            words.push(sopp(0x04, (then_load.len() + 1) as i16));
            words.extend_from_slice(&then_load);
            words.push(sopp(0x02, else_load.len() as i16));
            words.extend_from_slice(&else_load);
        } else {
            if table_first {
                words.extend_from_slice(&table_load(12));
                words.extend_from_slice(&s_load_dwordx4_at(16, 6, 3));
            } else {
                words.extend_from_slice(&s_load_dwordx4_at(12, 6, 3));
                words.extend_from_slice(&table_load(16));
            }
            words.push(sopc(0x07, 3, 0x80));
            for k in 0..4u8 {
                words.push(sop2(0x0A, 20 + k, 12 + k, 16 + k));
            }
        }
        words.extend_from_slice(&mubuf(load_op, 0, 5, 20, true, 0));
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
                RootParam { root: RootType::ResourceHeap, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 6, slot: 2 },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 1,
                    stride: 12,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let joined = res
            .descriptors
            .iter()
            .find(|d| {
                if use_phi {
                    matches!(d.source, resource::Source::Phi { .. })
                } else {
                    matches!(d.source, resource::Source::Select { .. })
                }
            })
            .unwrap_or_else(|| panic!("expected mixed Phi/Select descriptor, got {:?}", res.descriptors));
        assert_eq!(joined.source.leaves().len(), 2, "expected two leaves: {joined:?}");

        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    fn build_mixed_lane_phi_cs(load_op: u8, wave64: bool, heap_on_even: bool) -> HostShader {
        let s_mov_mask = |dst: u8, src: u8| -> u32 {
            let op = if wave64 { 0x04 } else { 0x03 };
            0xBE80_0000 | u32::from(dst) << 16 | op << 8 | u32::from(src)
        };
        let save_then = if wave64 {
            s_and_saveexec_vcc64(20)
        } else {
            s_and_saveexec_vcc(20)
        };
        let flip_else = 0xBE80_0000 | 20 << 16 | (if wave64 { 0x27 } else { 0x3F }) << 8 | 20;
        let restore_if = if wave64 { s_or_exec64(20) } else { s_or_exec(20) };
        let retry_exec = sop2(if wave64 { 0x15 } else { 0x14 }, EXEC_LO as u8, 28, EXEC_LO as u8);

        let heap_arm = |srsrc: u8, soffset: u8| -> Vec<u32> {
            let mut v = s_load_dwordx4_at(srsrc, 6, soffset).to_vec();
            for k in 0..4u8 {
                v.push(vop1(0x001, 8 + k, sgpr(srsrc + k)));
            }
            v
        };
        let table_arm = |srsrc: u8| -> Vec<u32> {
            let mut load = s_load_dwordx4(srsrc, 4);
            load[1] |= 32;
            let mut v = load.to_vec();
            for k in 0..4u8 {
                v.push(vop1(0x001, 8 + k, sgpr(srsrc + k)));
            }
            v
        };
        let (then_arm, else_arm) = if heap_on_even {
            (heap_arm(12, 2), table_arm(16))
        } else {
            (table_arm(12), heap_arm(16, 3))
        };

        let mut words = vec![
            s_mov_b32(5, 0x80),
            s_mov_b32(7, 0x80),
        ];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.push(vop1(0x001, 5, 128 + 1));
        words.push(vop1(0x001, 6, 128));
        for k in 0..4u8 {
            words.push(vop1(0x001, 8 + k, 128));
        }
        words.push(0x1B << 25 | 1 << 17 | (128 + 1));
        words.push(0x7C00_0000 | 0xC2 << 17 | 1 << 9 | 128);
        words.push(save_then);
        words.push(s_cbranch_execz(then_arm.len() as u32));
        words.extend_from_slice(&then_arm);
        words.push(flip_else);
        words.push(s_cbranch_execz(else_arm.len() as u32));
        words.extend_from_slice(&else_arm);
        words.push(restore_if);
        words.push(s_mov_mask(22, EXEC_LO as u8));

        let mut waterfall = vec![s_mov_mask(28, EXEC_LO as u8)];
        for k in 0..4u8 {
            waterfall.push(vop1(0x002, 24 + k, vgpr(8 + k)));
        }
        for k in 0..4u8 {
            waterfall.push(0x7C00_0000 | 0xD2 << 17 | u32::from(8 + k) << 9 | u32::from(24 + k));
        }
        waterfall.extend_from_slice(&mubuf(load_op, 6, 5, 24, true, 0));
        waterfall.push(retry_exec);
        let loop_back = -((waterfall.len() + 1) as i16);
        waterfall.push(sopp(0x09, loop_back));
        words.extend_from_slice(&waterfall);

        words.push(s_mov_mask(EXEC_LO as u8, 22));
        words.push(0x1A << 25 | 2 << 17 | (128 + 2));
        words.extend_from_slice(&[
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 6 << 8 | 2,
        ]);
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 16,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
                RootParam { root: RootType::ResourceHeap, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 6, slot: 2 },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 1,
                    stride: 12,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [8, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let lane_phis: Vec<_> = res
            .descriptors
            .iter()
            .filter(|d| matches!(d.source, resource::Source::LanePhi { .. }))
            .collect();
        assert_eq!(lane_phis.len(), 1, "expected one Source::LanePhi, got {:?}", res.descriptors);
        assert_eq!(lane_phis[0].source.leaves().len(), 2, "expected heap and table leaves: {lane_phis:?}");

        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    fn run_mixed_lane_phi_case(
        host: &Host,
        shader: &HostShader,
        heap_slot: u32,
        table_slot: u32,
    ) -> Result<[u32; 8], String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 32, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

            let src_words: [u32; 8] = [
                0xDEAD_0000,
                0xBEEF_1234,
                0x4000_3C00,
                0x3555_C200,
                0xCAFE_0000,
                0x8001_7FFF,
                0x1111_2222,
                0x7777_8888,
            ];
            let source_buf = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut q = std::ptr::null_mut();
            source_buf.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
            std::ptr::copy_nonoverlapping(src_words.as_ptr(), q.cast::<u32>(), src_words.len());
            source_buf.Unmap(0, None);

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let raw_srv = |first: u64, count: u32| D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first,
                        NumElements: count,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let handle_at = |slot: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + slot * step };
            for slot in 0..16 {
                device.CreateUnorderedAccessView(&target, None, Some(&raw_uav), handle_at(slot));
            }
            device.CreateShaderResourceView(&source_buf, Some(&raw_srv(4, 12)), handle_at(heap_slot as usize));
            device.CreateShaderResourceView(&source_buf, Some(&raw_srv(0, 16)), handle_at(table_slot as usize));

            let lists = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            p.cast::<u32>().add(1).write(table_slot);
            lists.Unmap(0, None);

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => {
                        list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress())
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let case = [0, 0, 32 * heap_slot, 32 * heap_slot];
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) => case[u.dword as usize],
                    (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyBufferRegion(&back, 0, &target, 0, 32);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut out_ptr = std::ptr::null_mut();
            back.Map(0, None, Some(&mut out_ptr)).map_err(|e| e.to_string())?;
            let out = *out_ptr.cast::<[u32; 8]>();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    #[test]
    fn mixed_heap_and_table_views_omit_slot_strides_and_keep_table_stride() {
        for use_phi in [false, true] {
            let kind = if use_phi { "Phi" } else { "Select" };
            let indexed = build_mixed_heap_table_scalar_cs(0x0C, use_phi, true);
            assert!(
                !indexed.root_srvs.contains(&super::super::SLOT_STRIDES),
                "mixed {kind} indexed load must not read SLOT_STRIDES: {:?}",
                indexed.root_srvs
            );
            assert!(
                indexed.root_srvs.contains(&super::super::SLOT_TABLES),
                "mixed {kind} indexed load must read SLOT_TABLES: {:?}",
                indexed.root_srvs
            );
            for table_first in [true, false] {
                let typed = build_mixed_heap_table_scalar_cs(0x81, use_phi, table_first);
                assert!(
                    !typed.root_srvs.contains(&super::super::SLOT_STRIDES),
                    "mixed {kind} (table_first={table_first}) d16 load must not read SLOT_STRIDES: {:?}",
                    typed.root_srvs
                );
                assert!(
                    typed.root_srvs.contains(&super::super::SLOT_TABLES),
                    "mixed {kind} (table_first={table_first}) d16 load must read SLOT_TABLES: {:?}",
                    typed.root_srvs
                );
            }
        }

        let mut indexed_lane_phis = Vec::new();
        for wave64 in [false, true] {
            for heap_on_even in [true, false] {
                let typed = build_mixed_lane_phi_cs(0x81, wave64, heap_on_even);
                assert!(
                    !typed.root_srvs.contains(&super::super::SLOT_STRIDES),
                    "mixed LanePhi d16 (wave64={wave64}, heap_on_even={heap_on_even}) must not read SLOT_STRIDES: {:?}",
                    typed.root_srvs
                );
                assert!(
                    typed.root_srvs.contains(&super::super::SLOT_TABLES),
                    "mixed LanePhi d16 (wave64={wave64}, heap_on_even={heap_on_even}) must read SLOT_TABLES: {:?}",
                    typed.root_srvs
                );

                let indexed = build_mixed_lane_phi_cs(0x0C, wave64, heap_on_even);
                assert!(
                    !indexed.root_srvs.contains(&super::super::SLOT_STRIDES),
                    "mixed LanePhi indexed (wave64={wave64}, heap_on_even={heap_on_even}) must not read SLOT_STRIDES: {:?}",
                    indexed.root_srvs
                );
                assert!(
                    indexed.root_srvs.contains(&super::super::SLOT_TABLES),
                    "mixed LanePhi indexed (wave64={wave64}, heap_on_even={heap_on_even}) must read SLOT_TABLES: {:?}",
                    indexed.root_srvs
                );
                indexed_lane_phis.push((wave64, heap_on_even, indexed));
            }
        }

        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        let mut wrong = Vec::new();
        for (backend, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {backend} device ({e}); skipped");
                    continue;
                }
            };
            for &(wave64, heap_on_even, ref shader) in &indexed_lane_phis {
                let lanes = run_mixed_lane_phi_case(&host, shader, 4, 5).unwrap_or_else(|e| {
                    panic!("{backend} (wave64={wave64}, heap_on_even={heap_on_even}): {e}")
                });
                for (lane, actual) in lanes.into_iter().enumerate() {
                    let is_even = lane & 1 == 0;
                    let is_heap = if heap_on_even { is_even } else { !is_even };
                    if is_heap {
                        continue;
                    }
                    let want = 0x3555_C200;
                    if actual != want {
                        wrong.push(format!(
                            "{backend} (wave64={wave64}, heap_on_even={heap_on_even}, table lane={lane}): got {actual:#010x}, want {want:#010x}"
                        ));
                    }
                }
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn composite_slot_word_resolves_full_max_joins_depth_and_rejects_excess() {
        let make_phi_chain = |levels: u8| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128 + 1)];
            body.extend(s_load_dwordx4_at(20, 6, 2));
            for step in 0..levels {
                let then_load = s_load_dwordx4_at(20, 6, 3);
                body.push(sopc(0x07, 3, 0x80 + step));
                body.push(sopp(0x04, then_load.len() as i16));
                body.extend(then_load);
            }
            let load = mubuf(0x83, 6, 5, 20, true, 0);
            let out = [vop1(0x001, 0, vgpr(6)), vop1(0x001, 0, vgpr(6))];
            body.extend_from_slice(&load);
            body.extend_from_slice(&out);
            body
        };
        let body8 = make_phi_chain(8);
        build_cs_checked(
            &body8,
            true,
            |res| {
                assert!(
                    res.descriptors.iter().any(|d| matches!(d.source, resource::Source::Phi { .. })),
                    "expected nested Source::Phi descriptor"
                );
            },
            |lowered| {
                assert_eq!(
                    lowered.slot_word_composites_emitted, 8,
                    "all 8 nested Phi levels must emit composite slot_word phis, got {}",
                    lowered.slot_word_composites_emitted
                );
            },
        );
        let body9 = make_phi_chain(9);
        let err = std::panic::catch_unwind(|| {
            build_cs_checked(&body9, true, |_| {}, |_| {});
        })
        .expect_err("expected explicit MAX_JOINS rejection");
        let msg = err
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| err.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            msg.contains("a descriptor joined too often"),
            "expected explicit MAX_JOINS rejection, got {msg:?}"
        );
    }

    #[test]
    fn masked_select_second_wave_use_outside_masked_path_runtime_parity() {
        use super::super::bitcode::{Attr, Bin, Term, opt, pred};
        use super::super::shader::{Shader, TEST_OPT_MASK, flags};
        use crate::emit::UserData;

        fn validate_checked(dxil: &[u8], what: &str) -> bool {
            let path = validator::Validator::default_path();
            match validator::Validator::load(path.as_deref()) {
                Ok(mut v) => {
                    let mut copy = dxil.to_vec();
                    v.validate(&mut copy)
                        .unwrap_or_else(|e| panic!("{what}: dxil.dll validation failed: {e}"));
                    true
                }
                Err(e) => {
                    assert!(
                        std::env::var_os("LEILA_DXIL").is_none(),
                        "{what}: LEILA_DXIL is set ({path:?}) but validator failed to load: {e}"
                    );
                    false
                }
            }
        }

        fn build_shader(host_wave32: bool, masked_select: bool) -> HostShader {
            let prev_w32 = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let explicit_mask = if masked_select {
                opt::DEFAULT | opt::MASKED_SELECT
            } else {
                opt::DEFAULT
            };
            let prev_opt = TEST_OPT_MASK.replace(Some(explicit_mask));
            struct Reset(Option<bool>, Option<u32>);
            impl Drop for Reset {
                fn drop(&mut self) {
                    lower::TEST_HOST_WAVE32.set(self.0);
                    TEST_OPT_MASK.set(self.1);
                }
            }
            let _reset = Reset(prev_w32, prev_opt);

            let mut s = Shader::new(false);
            s.user_data = 4;
            s.threads = Some([32, 1, 1]);
            s.wave_size = Some(32);
            s.flags |= flags::RESOURCE_HEAP | flags::WAVE_OPS;
            let b = s.entry;
            let i32t = s.t.i32;
            let k0 = s.m.i32(0);
            let k1 = s.m.i32(1);
            let k3 = s.m.i32(3);
            let k4 = s.m.i32(4);
            let k7 = s.m.i32(7);
            let k17 = s.m.i32(17);
            let k24 = s.m.i32(24);
            let k31 = s.m.i32(31);
            let k_mask24 = s.m.i32(0x00FF_FFFF);
            let k0_i8 = s.m.i8(0);
            let m1_i8 = s.m.i8(1);
            let iu = s.m.undef(i32t);

            let ud = s.user_data_handle();
            let cbuf_ret = s.m.named_struct("dx.types.CBufRet.i32", vec![i32t; 4]);
            let cb = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, cbuf_ret, 59, &[ud, k0]);
            let c0 = s.m.extract(b, cb, 0);
            let c1 = s.m.extract(b, cb, 1);
            let c2 = s.m.extract(b, cb, 2);
            let c3 = s.m.extract(b, cb, 3);

            let lane = s.op(b, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[k0]);
            let lane_xor = s.m.bin(b, Bin::Xor, lane, c3);
            let lane_bit = s.m.bin(b, Bin::And, lane_xor, k1);
            let pred_c = s.m.cmp(b, pred::EQ, lane_bit, k0);

            let x = s.m.bin(b, Bin::Add, lane, c0);
            let lane_17 = s.m.bin(b, Bin::Mul, lane, k17);
            let old1 = s.m.bin(b, Bin::Add, lane_17, c1);
            let lane_31 = s.m.bin(b, Bin::Mul, lane, k31);
            let old2 = s.m.bin(b, Bin::Add, lane_31, k7);

            let s1 = s.m.select(b, pred_c, x, old1);
            let s1_plus_z = s.m.bin(b, Bin::Add, s1, c2);
            let s_elided = s.m.select(b, pred_c, s1_plus_z, old1);
            let scaled = s.m.bin(b, Bin::Mul, s_elided, k3);
            let masked_out = s.m.select(b, pred_c, scaled, old2);

            let wave_sum = s.op(
                b,
                "waveActiveOp.i32",
                Attr::NoUnwind,
                i32t,
                119,
                &[s1, k0_i8, k0_i8],
            );
            let wave_first = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[s1]);
            let first_tid = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[lane]);
            let outside_wave = s.m.bin(b, Bin::Xor, wave_sum, wave_first);
            let out = s.m.bin(b, Bin::Xor, masked_out, outside_wave);
            let out_low24 = s.m.bin(b, Bin::And, out, k_mask24);
            let tid_hi = s.m.bin(b, Bin::Shl, first_tid, k24);
            let packed = s.m.bin(b, Bin::Or, tid_hi, out_low24);

            let is_first = s.m.cmp(b, pred::EQ, lane, first_tid);
            let store_blk = s.m.new_block();
            let done_blk = s.m.new_block();
            s.m.terminate(b, Term::CondBr(is_first, store_blk, done_blk));
            let uav = s.heap_handle(store_blk, k0, false, false, (11 | 0x1000, 0));
            let _ = s.op(
                store_blk,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[uav, k0, iu, packed, iu, iu, iu, m1_i8, k4],
            );
            s.m.terminate(store_blk, Term::Br(done_blk));
            s.m.terminate(done_blk, Term::Ret);

            let dxil = s.finish();
            let user_data = (0..4)
                .map(|d| UserData {
                    index: d,
                    slot: 0,
                    root: RootType::Constants,
                    dword: d,
                })
                .collect();
            HostShader {
                stage: HwStage::Cs,
                dxil,
                user_data,
                static_samplers: Vec::new(),
                samplers: Vec::new(),
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_indexed_views: Vec::new(),
                half_views: Vec::new(),
                half_accesses: 0,
                lds_meetings: [0, 0],
                constant_reads: Vec::new(),
                slot_views: Vec::new(),
            }
        }

        let w32_off = build_shader(true, false);
        let w32_on = build_shader(true, true);
        let w64_off = build_shader(false, false);
        let w64_on = build_shader(false, true);

        let shape_w32_off = lower::dxil_masked_select_shape(&w32_off.dxil);
        let shape_w32_on = lower::dxil_masked_select_shape(&w32_on.dxil);
        assert_eq!(
            shape_w32_off,
            (3, true, true),
            "Wave32 pass-off must emit 3 selects and feed select `s1` to both wave ops"
        );
        assert_eq!(
            shape_w32_on,
            (2, true, true),
            "Wave32 pass-on must elide `s_elided` (3 -> 2 selects) while keeping `s1` consumed by waveActiveOp and waveReadLaneFirst"
        );
        assert_ne!(
            w32_on.dxil, w32_off.dxil,
            "Wave32 pass-on vs pass-off must differ solely from eliding `s_elided`"
        );
        assert_eq!(
            w64_on.dxil, w64_off.dxil,
            "Wave64 host must mask out MASKED_SELECT so bit 1024 is a bit-exact no-op"
        );

        let mut validated = 0usize;
        for (name, dxil) in [
            ("w32_off", &w32_off.dxil),
            ("w32_on", &w32_on.dxil),
            ("w64_off", &w64_off.dxil),
            ("w64_on", &w64_on.dxil),
        ] {
            if validate_checked(dxil, name) {
                validated += 1;
            }
        }
        assert!(
            std::env::var_os("LEILA_DXIL").is_none() || validated == 4,
            "expected all 4 DXIL variants validated by dxil.dll, got {validated}"
        );

        let cases = [
            [11u32, 23, 5, 0],
            [11, 23, 5, 1],
            [100, 7, 13, 0],
            [0, 999, 3, 1],
        ];
        let expected_for = |[c0, c1, c2, c3]: [u32; 4], first_tid: u32| -> u32 {
            let mut s1_lanes = [0u32; 32];
            for lane in 0..32u32 {
                let pred_c = ((lane ^ c3) & 1) == 0;
                let x = lane.wrapping_add(c0);
                let old1 = lane.wrapping_mul(17).wrapping_add(c1);
                s1_lanes[lane as usize] = if pred_c { x } else { old1 };
            }
            let wave_sum = s1_lanes
                .iter()
                .copied()
                .fold(0u32, u32::wrapping_add);
            let f = first_tid as usize;
            let wave_first = s1_lanes[f];
            let first_pred = ((first_tid ^ c3) & 1) == 0;
            let first_masked = if first_pred {
                s1_lanes[f].wrapping_add(c2).wrapping_mul(3)
            } else {
                first_tid.wrapping_mul(31).wrapping_add(7)
            };
            (first_masked ^ wave_sum ^ wave_first) & 0x00FF_FFFF
        };

        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let mut opts1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            let supports_wave32 = unsafe {
                host.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS1,
                        std::ptr::from_mut(&mut opts1).cast(),
                        std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
                    )
                    .is_ok()
            } && opts1.WaveLaneCountMin <= 32
                && opts1.WaveLaneCountMax >= 32;
            if !supports_wave32 {
                eprintln!("no SM 6.6 Wave32 {label} device; skipped");
                continue;
            }
            let got_off = run(&host, &w32_off, &cases, None)
                .unwrap_or_else(|e| panic!("{label} w32 pass-off: {e}"));
            let got_on = run(&host, &w32_on, &cases, None)
                .unwrap_or_else(|e| panic!("{label} w32 pass-on: {e}"));
            eprintln!(
                "masked_select w32 parity ({label}): dxil_validated={validated}/4, \
                 shape_off={shape_w32_off:?}, shape_on={shape_w32_on:?}, \
                 got_off={got_off:#x?}, got_on={got_on:#x?}"
            );
            for (i, &case) in cases.iter().enumerate() {
                let off_tid = got_off[i] >> 24;
                let on_tid = got_on[i] >> 24;
                assert!(off_tid < 32 && on_tid < 32, "invalid first_tid: {off_tid}, {on_tid}");
                assert_eq!(
                    got_off[i] & 0x00FF_FFFF,
                    expected_for(case, off_tid),
                    "{label}: Wave32 pass-off mismatch for case {case:?} (first_tid={off_tid})"
                );
                assert_eq!(
                    got_on[i] & 0x00FF_FFFF,
                    expected_for(case, on_tid),
                    "{label}: Wave32 pass-on mismatch for case {case:?} (first_tid={on_tid})"
                );
            }
            ran += 1;
        }
        if ran == 0 {
            eprintln!("no SM 6.6 Wave32 device; live dispatch skipped");
        }
    }

    fn build_vop3_acc_cs(body: &[u32]) -> HostShader {
        use crate::emit::shader::TEST_OPT_MASK;
        struct Reset(Option<u32>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_OPT_MASK.set(self.0);
            }
        }
        let prev = TEST_OPT_MASK.replace(Some(
            crate::emit::bitcode::opt::DEFAULT | crate::emit::bitcode::opt::VOP3_ACC,
        ));
        let _reset = Reset(prev);
        build_valu_cs(body)
    }

    #[test]
    fn v_fmac_f16_applies_accumulator_abs_and_neg_modifiers() {
        let v_fmac_f16 = |opsel: u8, abs: u8, neg: u8| -> [u32; 2] {
            let w0 = (0x35u32 << 26)
                | (0x136u32 << 16)
                | (u32::from(opsel & 0xF) << 11)
                | (u32::from(abs & 7) << 8);
            let w1 = (u32::from(neg & 7) << 29) | vgpr(1) as u32 | ((vgpr(2) as u32) << 9);
            [w0, w1]
        };
        let prog = |opsel, abs, neg| {
            let mut body = vec![vop1(0x001, 0, vgpr(3))];
            body.extend(v_fmac_f16(opsel, abs, neg));
            build_vop3_acc_cs(&body)
        };
        let cases = [
            (0u8, 0u8, 0b100u8, 0x1234_4500u32, 0x1234_3C00u32),
            (0, 0b100, 0, 0x0000_C500, 0x0000_4980),
            (0, 0b100, 0b100, 0x0000_C500, 0x0000_3C00),
            (0, 0b100, 0b100, 0x0000_4500, 0x0000_3C00),
            (0b1000, 0, 0b100, 0x4500_1234, 0x3C00_1234),
        ];
        for (opsel, abs, neg, acc, want) in cases {
            let shader = prog(opsel, abs, neg);
            let input = [0x4000, 0x4200, acc, 0];
            run_cases(&shader, &[input], |backend, _, got| {
                assert_eq!(
                    got, want,
                    "{backend}: opsel={opsel:#x} abs={abs:#b} neg={neg:#b} acc={acc:#010x}: got {got:#010x}, want {want:#010x}"
                );
            });
        }
    }

    #[test]
    fn v_fmac_f32_applies_accumulator_abs_and_neg_modifiers() {
        let vop3_mac = |opcode: u32, abs: u8, neg: u8| -> [u32; 2] {
            let w0 = (0x35u32 << 26) | (opcode << 16) | (u32::from(abs & 7) << 8);
            let w1 = (u32::from(neg & 7) << 29) | vgpr(1) as u32 | ((vgpr(2) as u32) << 9);
            [w0, w1]
        };
        let prog = |opcode, abs, neg| {
            let mut body = vec![vop1(0x001, 0, vgpr(3))];
            body.extend(vop3_mac(opcode, abs, neg));
            build_vop3_acc_cs(&body)
        };
        let opcodes = [
            ("v_fmac_f32", 0x12bu32),
            ("v_mac_f32", 0x11fu32),
            ("v_mac_legacy_f32", 0x106u32),
        ];
        let cases = [
            (0u8, 0b100u8, 5.0f32, 1.0f32),
            (0b100, 0, -5.0f32, 11.0f32),
            (0b100, 0b100, -5.0f32, 1.0f32),
            (0b100, 0b100, 5.0f32, 1.0f32),
        ];
        for (name, opcode) in opcodes {
            for (abs, neg, acc, want) in cases {
                let shader = prog(opcode, abs, neg);
                let input = [2.0f32.to_bits(), 3.0f32.to_bits(), acc.to_bits(), 0];
                let want_bits = want.to_bits();
                run_cases(&shader, &[input], |backend, _, got| {
                    assert_eq!(
                        got, want_bits,
                        "{backend} ({name}): abs={abs:#b} neg={neg:#b} acc={acc}: got {got:#010x}, want {want_bits:#010x}"
                    );
                });
            }
        }
    }
}
