use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM};

use super::{Fallback, GraphicsState, with_rect_fallback};

#[test]
fn cbv_fallback_builds_once_only_on_a_miss() {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    let (raw, tries) = (OnceLock::new(), Default::default());
    let builds = AtomicUsize::new(0);
    let select = |miss| super::select_table_pso(miss, false, &raw, &tries, || {
        builds.fetch_add(1, Relaxed);
        Ok(42)
    });
    assert_eq!(select(false), Ok(None));
    assert!(raw.get().is_none());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| assert_eq!(select(true), Ok(Some(&42))));
        }
    });
    assert_eq!(select(false), Ok(None));
    assert_eq!(select(true), Ok(Some(&42)));
    assert_eq!(builds.load(Relaxed), 1);

    let (refused, tries) = (OnceLock::<u32>::new(), Default::default());
    assert_eq!(super::select_table_pso(true, false, &refused, &tries, || Err(super::Unbuilt::Now)), Err(()));
    assert_eq!(super::select_table_pso(true, false, &refused, &tries, || unreachable!()), Err(()));
}

#[test]
fn fallbacks_built_ahead_are_those_of_dispatched_programs_and_the_named_ones() {
    let often = |shaders: &[(&'static str, &'static str)], dispatched| super::misses_often(shaders.iter().copied(), dispatched);
    assert!(often(&[("compute", "0000000000000001")], true));
    assert!(!often(&[("compute", "0000000000000001")], false));
    assert!(often(&[("vertex", "0000000000000001"), ("pixel", "5ad3a82b1c3cc63a")], false));
    assert!(!often(&[("vertex", "0000000000000001"), ("pixel", "0000000000000002")], true));
    assert!(often(&[("mesh", "c98d45f9c0757861")], false));
}

#[test]
fn a_refused_fallback_is_asked_for_a_few_times_more_and_one_that_cannot_change_never() {
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let mut tries = super::Tries::default();
    assert!(tries.due(start));
    let mut now = start;
    for wait in super::RETRIES {
        tries.fail(super::Unbuilt::Now, now);
        assert!(!tries.due(now + wait - Duration::from_millis(1)));
        now += wait;
        assert!(tries.due(now));
    }
    tries.fail(super::Unbuilt::Now, now);
    assert!(!tries.due(now + Duration::from_secs(3600)));

    let mut never = super::Tries::default();
    never.fail(super::Unbuilt::Never, start);
    assert!(!never.due(start + Duration::from_secs(3600)));

    let raw = std::sync::OnceLock::new();
    let tries = std::sync::Mutex::new(super::Tries { failed: 1, again: Some(start) });
    assert_eq!(super::select_table_pso(true, false, &raw, &tries, || Ok(42)), Ok(Some(&42)));
    assert_eq!(super::select_table_pso(true, false, &raw, &tries, || unreachable!()), Ok(Some(&42)));
}

#[test]
fn intel_blend_writes_a_masked_colour_target_without_changing_it() {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BLEND_DESC, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD, D3D12_BLEND_ZERO, D3D12_COLOR_WRITE_ENABLE_ALL,
        D3D12_LOGIC_OP_NOOP, D3D12_RT_FORMAT_ARRAY,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0].RenderTargetWriteMask = 0;
    blend.RenderTarget[0].BlendEnable = false.into();
    let mut targets = D3D12_RT_FORMAT_ARRAY::default();
    targets.NumRenderTargets = 1;
    targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    let off = super::host_blend_for(&blend, &targets, false);
    assert_eq!(off.RenderTarget[0].RenderTargetWriteMask, 0);
    assert!(!off.IndependentBlendEnable.as_bool());
    let on = super::host_blend_for(&blend, &targets, true);
    let rt = on.RenderTarget[0];
    assert!(on.IndependentBlendEnable.as_bool());
    assert!(rt.BlendEnable.as_bool());
    assert_eq!(rt.RenderTargetWriteMask, D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8);
    assert_eq!(rt.SrcBlend, D3D12_BLEND_ZERO);
    assert_eq!(rt.DestBlend, D3D12_BLEND_ONE);
    assert_eq!(rt.BlendOp, D3D12_BLEND_OP_ADD);
    assert_eq!(rt.SrcBlendAlpha, D3D12_BLEND_ZERO);
    assert_eq!(rt.DestBlendAlpha, D3D12_BLEND_ONE);
    assert_eq!(rt.BlendOpAlpha, D3D12_BLEND_OP_ADD);
    assert_eq!(rt.LogicOp, D3D12_LOGIC_OP_NOOP);
    let mut written = blend;
    written.RenderTarget[0].RenderTargetWriteMask = 0xF;
    assert_eq!(super::host_blend_for(&written, &targets, true).RenderTarget[0].RenderTargetWriteMask, 0xF);
}

fn state_with(fields: &[[u32; 6]]) -> GraphicsState {
    let names: Vec<_> = fields
        .iter()
        .map(|f| std::ffi::CString::new(format!("SEM{}", f[0])).unwrap())
        .collect();
    let mut graphics = GraphicsState::default();
    graphics.set_input_layout(names, fields.iter().copied());
    graphics
}

const PER_VERTEX: u32 = 0;

#[test]
fn elements_keeps_the_offsets_of_valid_records() {
    let graphics = state_with(&[
        [0, 41, 0, 16, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, 16);
    assert_eq!(elements[1].offset, 20);
    assert_eq!(elements[0].slot, 0);
    assert_eq!(elements[1].slot, 0);
}

#[test]
fn elements_saturates_the_running_offset_near_u32_max() {
    let graphics = state_with(&[
        [0, 41, 0, u32::MAX - 1, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, u32::MAX - 1);
    assert_eq!(elements[1].offset, u32::MAX);
}

#[derive(Clone, Copy)]
enum Outcome {
    Made,
    Refused,
    PassedOver,
}

fn run(gs: bool, outcomes: &[Outcome]) -> (Fallback<u32>, Vec<bool>, u32) {
    let passed = Cell::new(false);
    let asked = RefCell::new(Vec::new());
    let retries = Cell::new(0);
    let made = with_rect_fallback(
        gs,
        |with_gs| {
            let mut asked = asked.borrow_mut();
            let outcome = outcomes[asked.len()];
            asked.push(with_gs);
            passed.set(matches!(outcome, Outcome::PassedOver));
            match outcome {
                Outcome::Made => Ok(7),
                Outcome::Refused => Err(E_INVALIDARG.into()),
                Outcome::PassedOver => Err(E_ABORT.into()),
            }
        },
        || passed.get(),
        || retries.set(retries.get() + 1),
    );
    (made, asked.into_inner(), retries.get())
}

#[test]
fn the_fallback_without_the_geometry_stage_passed_over_is_not_refused() {
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn a_pipeline_passed_over_with_the_geometry_stage_is_not_tried_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn a_geometry_stage_the_host_refuses_falls_back_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn refused_with_and_without_the_geometry_stage_is_refused() {
    let (made, asked, _) = run(true, &[Outcome::Refused, Outcome::Refused]);
    assert!(
        matches!(made, Fallback::Refused(ref e) if e.code() == E_INVALIDARG),
        "{made:?}"
    );
    assert_eq!(asked, [true, false]);
}

#[test]
fn a_pipeline_made_with_the_geometry_stage_keeps_it() {
    let (made, asked, retries) = run(true, &[Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, true)), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn without_a_geometry_stage_a_refusal_is_not_retried() {
    let (made, asked, retries) = run(false, &[Outcome::Refused]);
    assert!(matches!(made, Fallback::Refused(_)), "{made:?}");
    assert_eq!(asked, [false]);
    assert_eq!(retries, 0);
    let (made, ..) = run(false, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
}

#[test]
fn root_descriptor_flags_marks_only_read_only_layer_srvs_static_and_serializes() {
    use windows::Win32::Graphics::Direct3D12::*;

    for slot in [
        leila_shader::emit::SLOT_STRIDES,
        leila_shader::emit::SLOT_SHIFTS,
    ] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        );
    }
    for slot in [0u8, 1, 7, 15] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_CBV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }
    for slot in [
        0u8,
        3,
        leila_shader::emit::SLOT_MEMORY,
        leila_shader::emit::sites::SLOT_RTAS,
        leila_shader::emit::sites::SLOT_RTAS + 1,
    ] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }
    for slot in [
        0u8,
        leila_shader::emit::SLOT_STRIDES,
        leila_shader::emit::SLOT_SHIFTS,
        leila_shader::emit::SLOT_FAULTS,
        leila_shader::emit::sites::SLOT_RT_COUNTS,
        crate::rt::SLOT_POOL,
    ] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }

    let params = [
        (D3D12_ROOT_PARAMETER_TYPE_CBV, 0u8),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, leila_shader::emit::SLOT_STRIDES),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, leila_shader::emit::SLOT_SHIFTS),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, leila_shader::emit::SLOT_MEMORY),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, 1u8),
        (D3D12_ROOT_PARAMETER_TYPE_UAV, leila_shader::emit::SLOT_FAULTS),
    ]
    .map(|(kind, slot)| D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(slot),
                RegisterSpace: 1,
                Flags: super::root_descriptor_flags(kind, slot),
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    });
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
                ..Default::default()
            },
        },
    };
    let mut blob = None;
    let mut err = None;
    let res = unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err)) };
    assert!(res.is_ok(), "root signature serialization failed: {res:?}");
    assert!(blob.is_some());
}

#[test]
fn stages_that_bind_a_host_structure_view_or_heap_structures_need_ray_queries() {
    use leila_shader::emit::sites::{RTAS_VIEWS, SLOT_RTAS, SLOT_RT_COUNTS};
    assert!(!super::needs_ray_queries(&[], &[], false));
    assert!(!super::needs_ray_queries(
        &[0, 1, 7, leila_shader::emit::SLOT_TABLES, leila_shader::emit::SLOT_MEMORY],
        &[0, 1, 10],
        false
    ));
    for k in 0..RTAS_VIEWS {
        let slot = SLOT_RTAS + k;
        assert!(super::needs_ray_queries(&[slot], &[], false), "slot {slot}");
        assert!(
            super::needs_ray_queries(&[leila_shader::emit::SLOT_TABLES, slot], &[], false),
            "slot {slot}"
        );
    }
    assert!(!super::needs_ray_queries(&[SLOT_RTAS - 1, SLOT_RTAS + RTAS_VIEWS], &[], false));
    assert!(super::needs_ray_queries(&[], &[crate::rt::SLOT_POOL], false));
    assert!(super::needs_ray_queries(&[], &[crate::rt::SLOT_INSTANCES], false));
    assert!(super::needs_ray_queries(&[], &[crate::rt::SLOT_INSTANCES + RTAS_VIEWS - 1], false));
    assert!(super::needs_ray_queries(&[], &[SLOT_RT_COUNTS], false));
    assert!(!super::needs_ray_queries(&[], &[SLOT_RT_COUNTS + 1], false));
    assert!(!super::needs_ray_queries(&[], &[crate::rt::SLOT_INSTANCES - 1], false));
    assert!(super::needs_ray_queries(&[], &[], true));
}

#[test]
fn dynamic_depth_bias_moves_a_biased_depth_pipeline_bias_to_the_list() {
    let mut g = GraphicsState::default();
    g.depth_format = DXGI_FORMAT_D32_FLOAT;
    g.rasterizer.DepthBias = -16;
    g.rasterizer.DepthBiasClamp = 0.5;
    g.rasterizer.SlopeScaledDepthBias = 2.0;
    let (raster, bias) = g.host_raster(true);
    assert_eq!(bias, Some([-16.0, 0.5, 2.0]));
    assert_eq!(raster.DepthBias, 0);
    assert_eq!(raster.DepthBiasClamp, 0.0);
    assert_eq!(raster.SlopeScaledDepthBias, 0.0);
    assert_eq!(raster.FillMode, g.rasterizer.FillMode);
    assert_eq!(raster.CullMode, g.rasterizer.CullMode);
    assert_eq!(raster.FrontCounterClockwise, g.rasterizer.FrontCounterClockwise);
    assert_eq!(raster.DepthClipEnable, g.rasterizer.DepthClipEnable);
    let (raster, bias) = g.host_raster(false);
    assert_eq!(bias, None);
    assert_eq!(raster.DepthBias, -16);
    assert_eq!(raster.DepthBiasClamp, 0.5);
    assert_eq!(raster.SlopeScaledDepthBias, 2.0);
}

#[test]
fn dynamic_depth_bias_leaves_zero_biases_and_non_depth_targets_static() {
    let mut g = GraphicsState::default();
    g.depth_format = DXGI_FORMAT_D32_FLOAT;
    let (_, bias) = g.host_raster(true);
    assert_eq!(bias, None);
    g.depth_format = DXGI_FORMAT_R8G8B8A8_UNORM;
    g.rasterizer.DepthBias = 8;
    let (raster, bias) = g.host_raster(true);
    assert_eq!(bias, None);
    assert_eq!(raster.DepthBias, 8);
}

#[test]
fn dynamic_depth_bias_value_bounds_match_the_list_api() {
    let mut g = GraphicsState::default();
    g.depth_format = DXGI_FORMAT_D32_FLOAT;
    g.rasterizer.DepthBias = 1 << 24;
    let (raster, bias) = g.host_raster(true);
    assert_eq!(bias, Some([(1 << 24) as f32, 0.0, 0.0]));
    assert_eq!(raster.DepthBias, 0);
    for bias in [(1 << 24) + 1, -(1 << 24) - 1, i32::MIN] {
        g.rasterizer.DepthBias = bias;
        let (raster, dynamic) = g.host_raster(true);
        assert_eq!(dynamic, None, "{bias}");
        assert_eq!(raster.DepthBias, bias);
    }
    g.rasterizer.DepthBias = 1;
    g.rasterizer.DepthBiasClamp = f32::NAN;
    assert_eq!(g.host_raster(true).1, None);
    g.rasterizer.DepthBiasClamp = 0.0;
    g.rasterizer.SlopeScaledDepthBias = f32::INFINITY;
    assert_eq!(g.host_raster(true).1, None);
}

#[test]
fn conservative_rasterization_is_for_opaque_sun_casters() {
    assert!(super::OPAQUE_SUN_CASTERS.is_sorted());
    let caster = super::OPAQUE_SUN_CASTERS[3];
    let sun = || GraphicsState { depth_format: DXGI_FORMAT_D16_UNORM, ..Default::default() };
    let g = sun();
    let own = g.rasterizer;
    let wide = g.covering_raster(caster, own).expect("a caster");
    assert_eq!(wide.ConservativeRaster, D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON);
    assert_eq!(D3D12_RASTERIZER_DESC { ConservativeRaster: own.ConservativeRaster, ..wide }, own);
    assert_ne!(g.describe_raster(wide), g.describe_raster(own));
    assert_eq!(g.describe_raster(own), g.describe());

    assert!(g.covering_raster("922e1d0ee1e19a85", own).is_none());
    let wire = D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_WIREFRAME, ..own };
    assert!(g.covering_raster(caster, wire).is_none());
    let mut other = sun();
    other.targets.NumRenderTargets = 1;
    assert!(other.covering_raster(caster, own).is_none());
    let mut other = sun();
    other.depth_format = DXGI_FORMAT_D32_FLOAT;
    assert!(other.covering_raster(caster, own).is_none());
    let mut other = sun();
    other.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
    assert!(other.covering_raster(caster, own).is_none());
}

#[test]
fn a_widened_caster_keeps_its_dynamic_depth_bias() {
    let mut g = GraphicsState { depth_format: DXGI_FORMAT_D16_UNORM, ..Default::default() };
    g.rasterizer.DepthBias = -16;
    let (raster, bias) = g.host_raster(true);
    let wide = g.covering_raster(super::OPAQUE_SUN_CASTERS[0], raster).expect("a caster");
    assert_eq!((wide.DepthBias, bias), (0, Some([-16.0, 0.0, 0.0])));
}

#[test]
fn conservative_rasterization_needs_tier_2() {
    assert!(!super::covers_exactly(D3D12_CONSERVATIVE_RASTERIZATION_TIER_NOT_SUPPORTED));
    assert!(!super::covers_exactly(D3D12_CONSERVATIVE_RASTERIZATION_TIER_1));
    assert!(super::covers_exactly(D3D12_CONSERVATIVE_RASTERIZATION_TIER_2));
    assert!(super::covers_exactly(D3D12_CONSERVATIVE_RASTERIZATION_TIER_3));
}

#[test]
fn root_layout_switch_defaults_off_and_parses_amd_and_all() {
    use super::RootLayout;
    assert_eq!(super::parse_root_layout(None), RootLayout::Off);
    assert_eq!(super::parse_root_layout(Some("")), RootLayout::Off);
    for off in ["0", "off", "false", "no", " 0 "] {
        assert_eq!(super::parse_root_layout(Some(off)), RootLayout::Off, "{off:?}");
    }
    assert_eq!(super::parse_root_layout(Some("amd")), RootLayout::Amd);
    assert_eq!(super::parse_root_layout(Some(" AMD ")), RootLayout::Amd);
    for on in ["1", "on", "true", "yes", "all", " ALL "] {
        assert_eq!(super::parse_root_layout(Some(on)), RootLayout::All, "{on:?}");
    }
    assert_eq!(super::parse_root_layout(Some("garbage")), RootLayout::Off);
}

#[test]
fn root_layout_amd_mode_stays_off_on_non_amd() {
    use super::RootLayout;
    assert!(!super::root_layout_applies(RootLayout::Off, false));
    assert!(!super::root_layout_applies(RootLayout::Off, true));
    assert!(!super::root_layout_applies(RootLayout::Amd, false));
    assert!(super::root_layout_applies(RootLayout::Amd, true));
    assert!(super::root_layout_applies(RootLayout::All, false));
    assert!(super::root_layout_applies(RootLayout::All, true));
}

#[test]
fn denied_stages_deny_absent_graphics_stages_and_keep_geometry() {
    use windows::Win32::Graphics::Direct3D12::*;

    let always_denied = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;

    let vs_ps = super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_PIXEL]);
    assert_eq!(
        vs_ps,
        always_denied | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
    );
    assert_eq!(
        vs_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS,
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    );

    let ms_ps = super::denied_stages(&[D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL]);
    assert_eq!(
        ms_ps,
        always_denied | D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
    );

    let vs_only = super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX]);
    assert_eq!(
        vs_only,
        always_denied
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
    );

    let ms_only = super::denied_stages(&[D3D12_SHADER_VISIBILITY_MESH]);
    assert_eq!(
        ms_only,
        always_denied
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
    );
}

#[test]
fn root_signature_with_denied_stages_serializes() {
    use windows::Win32::Graphics::Direct3D12::*;

    let params = [
        super::user_data_param(4, D3D12_SHADER_VISIBILITY_VERTEX),
        super::user_data_param(6, D3D12_SHADER_VISIBILITY_PIXEL),
    ];
    let cases: &[&[D3D12_SHADER_VISIBILITY]] = &[
        &[D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_PIXEL],
        &[D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL],
        &[D3D12_SHADER_VISIBILITY_VERTEX],
        &[D3D12_SHADER_VISIBILITY_PIXEL],
        &[D3D12_SHADER_VISIBILITY_MESH],
    ];
    for visible in cases {
        let deny = super::denied_stages(visible);
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                        | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
                        | deny,
                    ..Default::default()
                },
            },
        };
        let mut blob = None;
        let mut err = None;
        let res = unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err)) };
        assert!(
            res.is_ok(),
            "root signature with denied stages {visible:?} failed to serialize: {res:?}"
        );
        assert!(blob.is_some());
    }
}

#[test]
fn root_cost_counts_constants_tables_and_views_per_stage() {
    use windows::Win32::Graphics::Direct3D12::*;

    let range = D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        super::user_data_param(4, D3D12_SHADER_VISIBILITY_VERTEX),
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
        },
        super::user_data_param(6, D3D12_SHADER_VISIBILITY_PIXEL),
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    assert_eq!(super::root_cost(&params), (15, 9));
}

#[test]
fn user_data_param_targets_user_data_space_b0_with_stage_visibility() {
    use windows::Win32::Graphics::Direct3D12::*;

    let p = super::user_data_param(8, D3D12_SHADER_VISIBILITY_PIXEL);
    assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
    assert_eq!(p.ShaderVisibility, D3D12_SHADER_VISIBILITY_PIXEL);
    let c = unsafe { p.Anonymous.Constants };
    assert_eq!(c.ShaderRegister, 0);
    assert_eq!(c.RegisterSpace, leila_shader::emit::USER_DATA_SPACE);
    assert_eq!(c.Num32BitValues, 8);
}

#[test]
fn hoisted_user_data_takes_the_first_root_indices_in_stage_order() {
    use windows::Win32::Graphics::Direct3D12::*;

    let mut params = Vec::new();
    let at = super::hoist_user_data(
        &mut params,
        &[
            (4, D3D12_SHADER_VISIBILITY_VERTEX),
            (0, D3D12_SHADER_VISIBILITY_PIXEL),
            (6, D3D12_SHADER_VISIBILITY_PIXEL),
        ],
    );
    assert_eq!(at, [Some((0, 4)), None, Some((1, 6))]);
    assert_eq!(params.len(), 2);
    for (p, (dwords, visibility)) in params
        .iter()
        .zip([(4, D3D12_SHADER_VISIBILITY_VERTEX), (6, D3D12_SHADER_VISIBILITY_PIXEL)])
    {
        assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
        assert_eq!(p.ShaderVisibility, visibility);
        assert_eq!(unsafe { p.Anonymous.Constants.Num32BitValues }, dwords);
    }
}
