use windows::Win32::Graphics::Direct3D12::*;

const FEATURE_OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DeviceCaps {
    pub(crate) enhanced_barriers: Option<bool>,
    pub(crate) relaxed_format_casting: Option<bool>,
    pub(crate) barycentrics: Option<bool>,
    pub(crate) mesh_shader_tier: Option<i32>,
    pub(crate) shader_model: Option<u32>,
    pub(crate) raytracing_tier: Option<i32>,
    pub(crate) double_precision: Option<bool>,
    pub(crate) typed_uav_load_additional: Option<bool>,
    pub(crate) rovs: Option<bool>,
    pub(crate) tiled_resources_tier: Option<i32>,
    pub(crate) resource_heap_tier: Option<i32>,
    pub(crate) wave_ops: Option<bool>,
    pub(crate) wave_lanes: Option<(u32, u32)>,
    pub(crate) int64_shader_ops: Option<bool>,
    pub(crate) native_16bit_ops: Option<bool>,
    pub(crate) atomic64_typed: Option<bool>,
    pub(crate) atomic64_group_shared: Option<bool>,
    pub(crate) atomic64_heap: Option<bool>,
    pub(crate) depth_bounds: Option<bool>,
    pub(crate) vrs_tier: Option<i32>,
    pub(crate) additional_shading_rates: Option<bool>,
    pub(crate) gpu_upload_heap: Option<bool>,
    pub(crate) unaligned_block_textures: Option<bool>,
    pub(crate) byte_offset_views: Option<bool>,
}

fn ask<T: Default>(device: &ID3D12Device, feature: D3D12_FEATURE) -> Option<T> {
    let mut data = T::default();
    let asked = unsafe {
        device.CheckFeatureSupport(feature, (&raw mut data).cast(), size_of::<T>() as u32)
    };
    asked.is_ok().then_some(data)
}

fn bool_of(b: windows::core::BOOL) -> bool {
    b.as_bool()
}

impl DeviceCaps {
    pub(crate) fn probe(device: &ID3D12Device) -> Self {
        let options = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS>(device, D3D12_FEATURE_D3D12_OPTIONS);
        let options1 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>(device, D3D12_FEATURE_D3D12_OPTIONS1);
        let options2 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS2>(device, D3D12_FEATURE_D3D12_OPTIONS2);
        let options3 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS3>(device, D3D12_FEATURE_D3D12_OPTIONS3);
        let options4 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS4>(device, D3D12_FEATURE_D3D12_OPTIONS4);
        let options5 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS5>(device, D3D12_FEATURE_D3D12_OPTIONS5);
        let options6 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS6>(device, D3D12_FEATURE_D3D12_OPTIONS6);
        let options7 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>(device, D3D12_FEATURE_D3D12_OPTIONS7);
        let options8 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS8>(device, D3D12_FEATURE_D3D12_OPTIONS8);
        let options9 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS9>(device, D3D12_FEATURE_D3D12_OPTIONS9);
        let options11 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS11>(device, D3D12_FEATURE_D3D12_OPTIONS11);
        let options12 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>(device, D3D12_FEATURE_D3D12_OPTIONS12);
        let options16 = ask::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device, D3D12_FEATURE_D3D12_OPTIONS16);
        let options22 = ask::<[i32; 4]>(device, FEATURE_OPTIONS22);
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        let asked = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_SHADER_MODEL,
                (&raw mut model).cast(),
                size_of_val(&model) as u32,
            )
        };
        let shader_model = if asked.is_ok() {
            Some(model.HighestShaderModel.0 as u32)
        } else {
            let best = model.HighestShaderModel.0 as u32;
            (best != 0 && best != D3D_SHADER_MODEL_6_6.0 as u32).then_some(best)
        };
        Self {
            enhanced_barriers: options12.map(|o| bool_of(o.EnhancedBarriersSupported)),
            relaxed_format_casting: options12.map(|o| bool_of(o.RelaxedFormatCastingSupported)),
            barycentrics: options3.map(|o| bool_of(o.BarycentricsSupported)),
            mesh_shader_tier: options7.map(|o| o.MeshShaderTier.0),
            shader_model,
            raytracing_tier: options5.map(|o| o.RaytracingTier.0),
            double_precision: options.map(|o| bool_of(o.DoublePrecisionFloatShaderOps)),
            typed_uav_load_additional: options.map(|o| bool_of(o.TypedUAVLoadAdditionalFormats)),
            rovs: options.map(|o| bool_of(o.ROVsSupported)),
            tiled_resources_tier: options.map(|o| o.TiledResourcesTier.0),
            resource_heap_tier: options.map(|o| o.ResourceHeapTier.0),
            wave_ops: options1.map(|o| bool_of(o.WaveOps)),
            wave_lanes: options1.map(|o| (o.WaveLaneCountMin, o.WaveLaneCountMax)),
            int64_shader_ops: options1.map(|o| bool_of(o.Int64ShaderOps)),
            native_16bit_ops: options4.map(|o| bool_of(o.Native16BitShaderOpsSupported)),
            atomic64_typed: options9.map(|o| bool_of(o.AtomicInt64OnTypedResourceSupported)),
            atomic64_group_shared: options9.map(|o| bool_of(o.AtomicInt64OnGroupSharedSupported)),
            atomic64_heap: options11.map(|o| bool_of(o.AtomicInt64OnDescriptorHeapResourceSupported)),
            depth_bounds: options2.map(|o| bool_of(o.DepthBoundsTestSupported)),
            vrs_tier: options6.map(|o| o.VariableShadingRateTier.0),
            additional_shading_rates: options6.map(|o| bool_of(o.AdditionalShadingRatesSupported)),
            gpu_upload_heap: options16.map(|o| bool_of(o.GPUUploadHeapSupported)),
            unaligned_block_textures: options8.map(|o| bool_of(o.UnalignedBlockTexturesSupported)),
            byte_offset_views: options22.map(|o| o[1] != 0),
        }
    }

    pub(crate) fn mesh_shaders(&self) -> Option<bool> {
        if self.mesh_shader_tier == Some(D3D12_MESH_SHADER_TIER_NOT_SUPPORTED.0) {
            return Some(false);
        }
        let tier = self.mesh_shader_tier?;
        let model = self.shader_model?;
        Some(tier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED.0 && model >= D3D_SHADER_MODEL_6_6.0 as u32)
    }

    pub(crate) fn missing_required(&self, allow_no_rt: bool) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.enhanced_barriers == Some(false) {
            missing.push("D3D12 enhanced barriers");
        }
        if self.barycentrics == Some(false) {
            missing.push("SV_Barycentrics");
        }
        if self.mesh_shaders() == Some(false) {
            missing.push("mesh shaders (SM 6.6)");
        }
        if !allow_no_rt
            && self.raytracing_tier.is_some_and(|tier| tier < D3D12_RAYTRACING_TIER_1_1.0)
        {
            missing.push("DirectX ray tracing (DXR tier 1.1)");
        }
        missing
    }

    pub(crate) fn missing_shader_caps(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.barycentrics == Some(false) {
            missing.push("SV_Barycentrics");
        }
        if self.mesh_shaders() == Some(false) {
            missing.push("mesh shaders (SM 6.6)");
        }
        missing
    }

    pub(crate) fn has_required_caps(&self) -> bool {
        self.enhanced_barriers != Some(false)
            && self.barycentrics != Some(false)
            && self.mesh_shaders() != Some(false)
    }

    pub(crate) fn missing_shader_features(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.wave_ops == Some(false) {
            missing.push("wave operations (D3D12_OPTIONS1.WaveOps)");
        }
        if self.int64_shader_ops == Some(false) {
            missing.push("64-bit integer shader operations (Int64ShaderOps)");
        }
        if self.double_precision == Some(false) {
            missing.push("double-precision shader operations (DoublePrecisionFloatShaderOps)");
        }
        if self.typed_uav_load_additional == Some(false) {
            missing.push("typed UAV loads of more formats (TypedUAVLoadAdditionalFormats)");
        }
        if self.rovs == Some(false) {
            missing.push("rasterizer-ordered views (ROVsSupported)");
        }
        if self.native_16bit_ops == Some(false) {
            missing.push("native 16-bit shader operations (Native16BitShaderOpsSupported)");
        }
        if self.atomic64_typed == Some(false) {
            missing.push("64-bit atomics on typed resources (AtomicInt64OnTypedResourceSupported)");
        }
        if self.atomic64_group_shared == Some(false) {
            missing.push("64-bit atomics on group shared memory (AtomicInt64OnGroupSharedSupported)");
        }
        if self.atomic64_heap == Some(false) {
            missing.push("64-bit atomics on descriptor-heap resources (AtomicInt64OnDescriptorHeapResourceSupported)");
        }
        missing
    }

    pub(crate) fn barriers_refusal(&self, wine: bool) -> String {
        let mut text = String::from(
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which \
             the layer requires",
        );
        let also: Vec<&str> = self
            .missing_required(false)
            .into_iter()
            .filter(|item| *item != "D3D12 enhanced barriers")
            .collect();
        if !also.is_empty() {
            text.push_str("; this GPU also lacks ");
            text.push_str(&join_or(&also));
            text.push_str(
                ", which translated pipelines require (missing GPU capabilities, not a lost device). Cards such as \
                 the Radeon RX 400 / 500 series (RX 470/480/570/580/590) and Vega lack enhanced barriers, and cards \
                 below SM 6.6 or without DXR tier 1.1 cannot run the translated pipelines; LEILA_ALLOW_NO_RT=1 \
                 lifts only the DXR check, not the rest",
            );
        } else {
            text.push_str(
                ". Cards such as the Radeon RX 400 / 500 series (RX 470/480/570/580/590) and Vega lack enhanced \
                 barriers",
            );
        }
        text.push_str(": https://github.com/tshadofr/Leila");
        if wine {
            text.push_str(" Under Wine/Proton these capabilities come from vkd3d-proton and the Vulkan driver: check that both are current.");
        }
        text
    }

    pub(crate) fn summary(&self) -> String {
        let tri = |v: Option<bool>| match v {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        };
        let tier = |v: Option<i32>| v.map_or_else(|| "unknown".to_owned(), |v| v.to_string());
        let model = match self.shader_model {
            Some(m) if m >= D3D_SHADER_MODEL_6_6.0 as u32 => format!("{:#x} (SM 6.6+)", m),
            Some(m) => format!("{m:#x}"),
            None => "unknown".to_owned(),
        };
        let lanes = self.wave_lanes.map_or_else(|| "unknown".to_owned(), |(a, b)| format!("{a}..{b}"));
        format!(
            "enhanced_barriers={} barycentrics={} mesh_shaders={} shader_model={model} dxr_tier={} \
             wave_ops={} wave_lanes={lanes} int64_ops={} doubles={} typed_uav_loads={} rovs={} fp16_ops={} \
             atomic64_typed={} atomic64_group_shared={} atomic64_heap={} tiled_resources_tier={} \
             resource_heap_tier={} vrs_tier={} additional_shading_rates={} depth_bounds={} gpu_upload_heap={} \
             unaligned_block_textures={} byte_offset_views={} relaxed_format_casting={}",
            tri(self.enhanced_barriers),
            tri(self.barycentrics),
            tri(self.mesh_shaders()),
            tier(self.raytracing_tier),
            tri(self.wave_ops),
            tri(self.int64_shader_ops),
            tri(self.double_precision),
            tri(self.typed_uav_load_additional),
            tri(self.rovs),
            tri(self.native_16bit_ops),
            tri(self.atomic64_typed),
            tri(self.atomic64_group_shared),
            tri(self.atomic64_heap),
            tier(self.tiled_resources_tier),
            tier(self.resource_heap_tier),
            tier(self.vrs_tier),
            tri(self.additional_shading_rates),
            tri(self.depth_bounds),
            tri(self.gpu_upload_heap),
            tri(self.unaligned_block_textures),
            tri(self.byte_offset_views),
            tri(self.relaxed_format_casting),
        )
    }
}

fn join_or(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [one, two] => format!("{one} and {two}"),
        _ => {
            let (last, rest) = items.split_last().expect("at least two items");
            format!("{}, and {last}", rest.join(", "))
        }
    }
}

pub(crate) fn refine_device_error(
    e: windows::core::Error,
    caps: &DeviceCaps,
    wine: bool,
) -> windows::core::Error {
    let message = e.message();
    if message.contains("has no D3D12 enhanced barriers") {
        windows::core::Error::new(e.code(), caps.barriers_refusal(wine))
    } else {
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn polaris() -> DeviceCaps {
        DeviceCaps {
            enhanced_barriers: Some(false),
            relaxed_format_casting: Some(false),
            barycentrics: Some(false),
            mesh_shader_tier: Some(D3D12_MESH_SHADER_TIER_NOT_SUPPORTED.0),
            shader_model: Some(0x60),
            raytracing_tier: Some(D3D12_RAYTRACING_TIER_NOT_SUPPORTED.0),
            double_precision: Some(true),
            typed_uav_load_additional: Some(true),
            rovs: Some(true),
            tiled_resources_tier: Some(3),
            resource_heap_tier: Some(2),
            wave_ops: Some(true),
            wave_lanes: Some((64, 64)),
            int64_shader_ops: Some(true),
            native_16bit_ops: Some(false),
            atomic64_typed: Some(false),
            atomic64_group_shared: Some(false),
            atomic64_heap: Some(false),
            depth_bounds: Some(true),
            vrs_tier: Some(D3D12_VARIABLE_SHADING_RATE_TIER_NOT_SUPPORTED.0),
            additional_shading_rates: Some(false),
            gpu_upload_heap: Some(false),
            unaligned_block_textures: Some(false),
            byte_offset_views: Some(false),
        }
    }

    fn supported() -> DeviceCaps {
        DeviceCaps {
            enhanced_barriers: Some(true),
            relaxed_format_casting: Some(true),
            barycentrics: Some(true),
            mesh_shader_tier: Some(D3D12_MESH_SHADER_TIER_1.0),
            shader_model: Some(D3D_SHADER_MODEL_6_6.0 as u32),
            raytracing_tier: Some(D3D12_RAYTRACING_TIER_1_1.0),
            double_precision: Some(true),
            typed_uav_load_additional: Some(true),
            rovs: Some(true),
            tiled_resources_tier: Some(3),
            resource_heap_tier: Some(2),
            wave_ops: Some(true),
            wave_lanes: Some((32, 32)),
            int64_shader_ops: Some(true),
            native_16bit_ops: Some(true),
            atomic64_typed: Some(true),
            atomic64_group_shared: Some(true),
            atomic64_heap: Some(true),
            depth_bounds: Some(true),
            vrs_tier: Some(D3D12_VARIABLE_SHADING_RATE_TIER_2.0),
            additional_shading_rates: Some(true),
            gpu_upload_heap: Some(false),
            unaligned_block_textures: Some(true),
            byte_offset_views: Some(true),
        }
    }

    #[test]
    fn polaris_lists_every_missing_requirement_at_once() {
        let p = polaris();
        let missing = p.missing_required(false);
        assert_eq!(
            missing,
            vec![
                "D3D12 enhanced barriers",
                "SV_Barycentrics",
                "mesh shaders (SM 6.6)",
                "DirectX ray tracing (DXR tier 1.1)",
            ]
        );
        assert_eq!(
            p.missing_required(true),
            vec!["D3D12 enhanced barriers", "SV_Barycentrics", "mesh shaders (SM 6.6)"]
        );
        let text = p.barriers_refusal(false);
        for part in [
            "has no D3D12 enhanced barriers",
            "SV_Barycentrics",
            "mesh shaders (SM 6.6)",
            "DirectX ray tracing (DXR tier 1.1)",
            "RX 470/480/570/580/590",
            "not a lost device",
            "LEILA_ALLOW_NO_RT",
        ] {
            assert!(text.contains(part), "{part:?} in {text}");
        }
        assert!(!text.contains("vkd3d"), "{text}");
        assert!(p.barriers_refusal(true).contains("vkd3d"));
    }

    #[test]
    fn a_supported_card_misses_nothing_required() {
        let s = supported();
        assert_eq!(s.missing_required(false), Vec::<&str>::new());
        assert_eq!(s.missing_required(true), Vec::<&str>::new());
        assert_eq!(s.mesh_shaders(), Some(true));
        assert!(s.summary().contains("enhanced_barriers=yes"));
        assert!(s.summary().contains("wave_lanes=32..32"));
        assert!(s.summary().contains("shader_model=0x66 (SM 6.6+)"));
    }

    #[test]
    fn sm_below_6_6_is_missing_mesh_shaders_even_with_a_mesh_tier() {
        let mut c = supported();
        c.shader_model = Some(0x65);
        c.mesh_shader_tier = Some(D3D12_MESH_SHADER_TIER_1.0);
        assert_eq!(c.mesh_shaders(), Some(false));
        assert_eq!(c.missing_required(false), vec!["mesh shaders (SM 6.6)"]);
        let mut unknown = supported();
        unknown.shader_model = None;
        assert_eq!(unknown.mesh_shaders(), None);
        assert_eq!(unknown.missing_required(false), Vec::<&str>::new());
    }

    #[test]
    fn a_dxr_tier_1_0_card_is_reported_only_as_missing_dxr() {
        let mut c = supported();
        c.raytracing_tier = Some(D3D12_RAYTRACING_TIER_1_0.0);
        assert_eq!(c.missing_required(false), vec!["DirectX ray tracing (DXR tier 1.1)"]);
        assert_eq!(c.missing_required(true), Vec::<&str>::new());
    }

    #[test]
    fn adapter_selection_checks_shader_caps_separately_from_dxr() {
        let mut bary_only = supported();
        bary_only.barycentrics = Some(false);
        assert!(!bary_only.has_required_caps());
        assert_eq!(bary_only.missing_shader_caps(), vec!["SV_Barycentrics"]);
        let mut no_dxr = supported();
        no_dxr.raytracing_tier = Some(D3D12_RAYTRACING_TIER_NOT_SUPPORTED.0);
        assert!(no_dxr.has_required_caps());
        assert!(no_dxr.missing_shader_caps().is_empty());
        assert_eq!(no_dxr.missing_required(false), vec!["DirectX ray tracing (DXR tier 1.1)"]);
        let mut unknown = supported();
        unknown.shader_model = None;
        unknown.barycentrics = None;
        assert!(unknown.has_required_caps());
    }

    #[test]
    fn optional_shader_features_are_named_when_missing() {
        let p = polaris();
        let missing = p.missing_shader_features();
        for part in [
            "native 16-bit shader operations (Native16BitShaderOpsSupported)",
            "64-bit atomics on typed resources (AtomicInt64OnTypedResourceSupported)",
            "64-bit atomics on group shared memory (AtomicInt64OnGroupSharedSupported)",
            "64-bit atomics on descriptor-heap resources (AtomicInt64OnDescriptorHeapResourceSupported)",
        ] {
            assert!(missing.contains(&part), "{part:?} in {missing:?}");
        }
        assert!(supported().missing_shader_features().is_empty());
    }

    #[test]
    fn the_barriers_refusal_only_rewrites_its_own_error() {
        let p = polaris();
        let original = windows::core::Error::new(
            windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED,
            "the host device has no D3D12 enhanced barriers (D3D12_OPTIONS12.EnhancedBarriersSupported), which the \
             layer requires",
        );
        let refined = refine_device_error(original, &p, false);
        assert!(refined.message().contains("SV_Barycentrics"));
        assert!(refined.message().contains("has no D3D12 enhanced barriers"));
        let other = windows::core::Error::new(
            windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED,
            "something else",
        );
        assert_eq!(refine_device_error(other, &p, false).message(), "something else");
    }

    #[test]
    fn the_shader_model_query_accepts_a_failed_query_without_a_value() {
        let caps = DeviceCaps::default();
        assert_eq!(caps.mesh_shaders(), None);
        assert_eq!(caps.missing_required(false), Vec::<&str>::new());
        assert!(caps.summary().contains("enhanced_barriers=unknown"));
    }
}
