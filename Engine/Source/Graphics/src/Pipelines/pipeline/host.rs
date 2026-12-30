use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::{Arc, LazyLock, OnceLock, RwLock};

use leila_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR};

use super::{Shader, Translated};
use crate::host::host;
use crate::listbinds::{Few, Room};

#[cfg(test)]
#[path = "host/tests.rs"]
mod tests;

impl GraphicsState {
    pub(crate) fn draws_world_colour(&self) -> bool {
        self.depth.DepthEnable.as_bool() && self.depth_format != DXGI_FORMAT_UNKNOWN && self.targets.NumRenderTargets > 0
    }
}

pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    samples: DXGI_SAMPLE_DESC,
    described: OnceLock<String>,
}

unsafe impl Send for GraphicsState {}
unsafe impl Sync for GraphicsState {}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            described: OnceLock::new(),
        }
    }
}

const OPAQUE_SUN_CASTERS: [&str; 34] = [
    "05393503e72397a3", "1591e054b91e2c30", "2acecda8040b3e85", "45ace4127ac61cfd", "4616c1b5011f1d90",
    "4adfa13bea1c556a", "55157e536826fe12", "612e7f2f39c4feb5", "656fdcac1e85f2ea", "71c72cdaa13c0def",
    "8361a47172e52f1d", "88aa1ffcc2d179f2", "899bc578934bc5be", "8ded0d53f8c51e1f", "9b330a4c15bc3e97",
    "a466a770c5ef17c2", "a8e5e4f020801f78", "babb8f7ef413ec3b", "bb575c217fa39741", "c18cd31064bf3032",
    "c5cb8831e00573bd", "c98d45f9c0757861", "d46a687792498e95", "d70d71e101ff8672", "db111b089acec79c",
    "db6d4c822a482415", "db875f50a166bd91", "e8468d7df5c4e670", "eea21ef295437d8e", "f2d1a68dd8578797",
    "f33cc8107c7d896c", "f607be37ee4fba77", "f811432cfa6a15b3", "fa746ce8f67dac96",
];

fn shadow_coverage(device: &ID3D12Device) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !leila_core::switch::on("LEILA_SHADOW_COVERAGE") {
            return false;
        }
        let tier = coverage_tier(device);
        let on = covers_exactly(tier);
        tracing::info!(on, tier = tier.0, "sun shadows: opaque casters cover every texel they touch (LEILA_SHADOW_COVERAGE)");
        on
    })
}

fn coverage_tier(device: &ID3D12Device) -> D3D12_CONSERVATIVE_RASTERIZATION_TIER {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    if asked.is_ok() { options.ConservativeRasterizationTier } else { Default::default() }
}

pub fn shadow_coverage_offered() -> bool {
    static CAN: OnceLock<bool> = OnceLock::new();
    crate::host::host_if_initialized().is_some_and(|h| *CAN.get_or_init(|| covers_exactly(coverage_tier(&h.device))))
}

fn covers_exactly(tier: D3D12_CONSERVATIVE_RASTERIZATION_TIER) -> bool {
    tier.0 >= D3D12_CONSERVATIVE_RASTERIZATION_TIER_2.0
}

pub(crate) fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

fn intel_blend_noop_for(host_intel: bool, xe_hpg: bool, switch_on: bool) -> bool {
    host_intel && !xe_hpg && switch_on
}

fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let intel = intel_blend_noop_for(
        crate::host::is_intel(),
        crate::host::is_intel_xe_hpg(),
        leila_core::switch::on("LEILA_INTEL_BLEND_NOOP"),
    );
    host_blend_for(blend, targets, intel)
}

fn host_blend_for(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY, intel: bool) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let of = |i: usize| blend.RenderTarget[if per_target { i } else { 0 }];
    let integer_blend = (0..count).any(|i| integer_format(targets.RTFormats[i]) && of(i).BlendEnable.as_bool());
    let masked =
        intel && (0..count).any(|i| !integer_format(targets.RTFormats[i]) && of(i).RenderTargetWriteMask == 0);
    if !integer_blend && !masked {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    if integer_blend {
        for i in 0..count {
            if integer_format(targets.RTFormats[i]) {
                host.RenderTarget[i].BlendEnable = false.into();
            }
        }
    }
    if masked {
        for i in 0..count {
            if !integer_format(targets.RTFormats[i]) && host.RenderTarget[i].RenderTargetWriteMask == 0 {
                host.RenderTarget[i] = D3D12_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    LogicOpEnable: false.into(),
                    SrcBlend: D3D12_BLEND_ZERO,
                    DestBlend: D3D12_BLEND_ONE,
                    BlendOp: D3D12_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D12_BLEND_ZERO,
                    DestBlendAlpha: D3D12_BLEND_ONE,
                    BlendOpAlpha: D3D12_BLEND_OP_ADD,
                    LogicOp: D3D12_LOGIC_OP_NOOP,
                    RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
            }
        }
    }
    host
}

impl GraphicsState {
    pub(crate) fn takes_quad_mask(&self) -> bool {
        self.depth.DepthEnable.as_bool() && self.depth_format.0 == 20 && self.topology.0 == 3 && self.samples.Count == 1
    }

    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) -> bool {
        self.described.take();
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned(),
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return false;
                    }
                    let elements = std::slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|e| CStr::from_ptr(e.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs = elements
                        .iter()
                        .zip(&self.names)
                        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(name.as_ptr().cast()),
                            Format: DXGI_FORMAT(
                                crate::resource::pc_format(e.Format.0 as u32) as i32
                            ),
                            ..*e
                        })
                        .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(data.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(data.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for f in &mut self.targets.RTFormats {
                        f.0 = crate::resource::target_format(crate::resource::pc_format(
                            f.0 as u32,
                        )) as i32;
                    }
                }
                16 => {
                    let f = data.cast::<u32>().read_unaligned();
                    self.depth_format = DXGI_FORMAT(crate::resource::pc_format(f) as i32);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => return false,
            }
        }
        true
    }

    pub(crate) fn set_input_layout(
        &mut self,
        names: Vec<CString>,
        fields: impl IntoIterator<Item = [u32; 6]>,
    ) {
        self.described.take();
        self.names = names;
        self.inputs = self
            .names
            .iter()
            .zip(fields)
            .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: f[0],
                Format: DXGI_FORMAT(crate::resource::pc_format(f[1]) as i32),
                InputSlot: f[2],
                AlignedByteOffset: f[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
                InstanceDataStepRate: f[5],
            })
            .collect();
    }

    pub(crate) fn host_raster(&self, dynamic_bias: bool) -> (D3D12_RASTERIZER_DESC, Option<[f32; 3]>) {
        let r = self.rasterizer;
        let bias = [r.DepthBias as f32, r.DepthBiasClamp, r.SlopeScaledDepthBias];
        if dynamic_bias
            && matches!(
                self.depth_format,
                DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
            )
            && r.DepthBias.unsigned_abs() <= 1 << 24
            && bias.iter().all(|v| v.is_finite())
            && bias != [0.0; 3]
        {
            (
                D3D12_RASTERIZER_DESC {
                    DepthBias: 0,
                    DepthBiasClamp: 0.0,
                    SlopeScaledDepthBias: 0.0,
                    ..r
                },
                Some(bias),
            )
        } else {
            (r, None)
        }
    }

    fn covering_raster(&self, mesh: &str, raster: D3D12_RASTERIZER_DESC) -> Option<D3D12_RASTERIZER_DESC> {
        let shadow_map = self.depth_format == DXGI_FORMAT_D16_UNORM
            && self.depth.DepthEnable.as_bool()
            && self.depth.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL
            && self.targets.NumRenderTargets == 0
            && self.samples.Count <= 1;
        let takes_it = raster.FillMode == D3D12_FILL_MODE_SOLID && raster.ForcedSampleCount == 0;
        (shadow_map && takes_it && OPAQUE_SUN_CASTERS.binary_search(&mesh).is_ok()).then_some(D3D12_RASTERIZER_DESC {
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON,
            ..raster
        })
    }

    pub(crate) fn describe(&self) -> &str {
        self.described.get_or_init(|| self.format_description())
    }

    pub(super) fn format_description(&self) -> String {
        self.format_with(self.rasterizer)
    }

    pub(crate) fn describe_raster(&self, rasterizer: D3D12_RASTERIZER_DESC) -> String {
        self.format_with(rasterizer)
    }

    fn format_with(&self, rasterizer: D3D12_RASTERIZER_DESC) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(512);
        let bounds = if self.depth_bounds { " depth-bounds" } else { "" };
        let _ = write!(
            out,
            "{:?} {} {:?} {:?}{bounds} [",
            self.blend, self.sample_mask, rasterizer, self.depth,
        );
        let mut input = String::with_capacity(64);
        for (i, (e, name)) in self.inputs.iter().zip(&self.names).enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            input.clear();
            let _ = write!(
                input,
                "{name:?} {} {} {} {} {} {}",
                e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate
            );
            let _ = write!(out, "{input:?}");
        }
        let _ = write!(
            out,
            "] {} {} {:?} {} {:?}",
            self.strip_cut.0, self.topology.0, self.targets, self.depth_format.0, self.samples
        );
        out
    }

    #[cfg(test)]
    fn describe_legacy(&self) -> String {
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if self.depth_bounds {
            " depth-bounds"
        } else {
            ""
        };
        format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            self.blend,
            self.sample_mask,
            self.rasterizer,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            self.depth_format.0,
            self.samples
        )
    }

    fn depth1(&self) -> D3D12_DEPTH_STENCIL_DESC1 {
        let d = &self.depth;
        D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: d.DepthEnable,
            DepthWriteMask: d.DepthWriteMask,
            DepthFunc: d.DepthFunc,
            StencilEnable: d.StencilEnable,
            StencilReadMask: d.StencilReadMask,
            StencilWriteMask: d.StencilWriteMask,
            FrontFace: d.FrontFace,
            BackFace: d.BackFace,
            DepthBoundsTestEnable: self.depth_bounds.into(),
        }
    }

    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    fn elements(&self) -> Vec<Input> {
        let mut next = [0u32; 32];
        self.inputs
            .iter()
            .map(|e| {
                let slot = e.InputSlot.min(31) as usize;
                let format = e.Format.0 as u32;
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                } else {
                    e.AlignedByteOffset
                };
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                next[slot] = offset.saturating_add(bytes);
                Input {
                    slot: slot as u32,
                    offset,
                    format,
                    per_instance: e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

fn input_layout(mut inputs: Vec<Input>) -> (Arc<[Input]>, [(u8, u8); 32]) {
    inputs.retain(|input| !input.per_instance);
    inputs.sort_by_key(|input| input.slot);

    let mut ranges = [(0, 0); 32];
    let mut cursor = 0;
    for (slot, range) in ranges.iter_mut().enumerate() {
        let start = cursor;
        while cursor < inputs.len() && inputs[cursor].slot == slot as u32 {
            cursor += 1;
        }
        *range = (start as u8, cursor as u8);
    }

    (inputs.into(), ranges)
}

const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

#[allow(clippy::vec_box)]
fn view_table(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    ranges: &mut Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    visibility: D3D12_SHADER_VISIBILITY,
    slot: u8,
    uav: bool,
) -> u32 {
    ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
        RangeType: if uav {
            D3D12_DESCRIPTOR_RANGE_TYPE_UAV
        } else {
            D3D12_DESCRIPTOR_RANGE_TYPE_SRV
        },
        NumDescriptors: 1,
        BaseShaderRegister: u32::from(slot),
        RegisterSpace: ROOT_CBV_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: 0,
    }));
    let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last().expect("just pushed");
    let param = params.len() as u32;
    params.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: 1,
                pDescriptorRanges: range,
            },
        },
        ShaderVisibility: visibility,
    });
    param
}

pub(crate) struct DirectView {
    pub(crate) param: u32,
    pub(crate) table: u8,
    pub(crate) dword: u32,
    pub(crate) raw: bool,
    pub(crate) null: bool,
}

pub(crate) struct Bundle {
    pub(crate) param: u32,
    pub(crate) entries: Vec<(leila_shader::emit::promote::Class, u8, u32)>,
}

pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    pub(crate) user_data: Option<(u32, u32)>,
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    pub(crate) bundles: Vec<Bundle>,
    pub(crate) direct_views: Vec<DirectView>,
    pub(crate) fixed: Box<[Option<(u8, u32)>]>,
    pub(crate) root_uavs: Vec<(u8, u32)>,
    pub(crate) walks_listed: bool,
    pub(crate) heap_structures: bool,
    pub(crate) quad: bool,
    pub(super) fallback: bool,
    lists: bool,
    pub(crate) plan: Arc<Plan>,
    pub(crate) plan_together: Option<Arc<Plan>>,
}

impl Stage {
    #[inline]
    pub(crate) fn plan_now(&self, together: bool) -> &Plan {
        match &self.plan_together {
            Some(plan) if together => plan,
            _ => &self.plan,
        }
    }
}

pub(crate) struct Plan {
    room: Room,
    pub(crate) users: Option<Few<leila_shader::emit::UserData>>,
    pub(crate) direct: Few<crate::root_srv::Read>,
    pub(crate) cbvs: bool,
    pub(crate) lists: bool,
    pub(crate) memory: bool,
    pub(crate) structures: bool,
    pub(crate) biased: [u64; 4],
    pub(crate) structure_user: [Option<(u8, u32)>; leila_shader::emit::sites::RTAS_VIEWS as usize],
    pub(crate) table_used: Few<leila_shader::UsedResource>,
    pub(crate) tables: Few<TablePlan>,
}

struct TableLists {
    slot: u8,
    every_slot: bool,
    used: Vec<leila_shader::UsedResource>,
    named: Vec<Option<leila_shader::ResourceType>>,
    named_bits: Vec<u64>,
    indexed: Vec<leila_shader::resource::RootIndexedView>,
    halves: Vec<u32>,
    half_dwords: Vec<u32>,
    slot_bits: Vec<u64>,
    #[cfg(feature = "diagnostics")]
    constant_reads: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct TablePlan {
    pub(crate) slot: u8,
    pub(crate) used: Few<leila_shader::UsedResource>,
    pub(crate) named: Few<Option<leila_shader::ResourceType>>,
    pub(crate) named_bits: Few<u64>,
    pub(crate) indexed: Few<leila_shader::resource::RootIndexedView>,
    pub(crate) halves: Few<u32>,
    pub(crate) half_dwords: Few<u32>,
    pub(crate) slot_bits: Few<u64>,
    pub(crate) every_slot: bool,
    #[cfg(feature = "diagnostics")]
    pub(crate) constant_reads: Few<(u32, u32, u32)>,
}

impl Plan {
    pub(super) fn of(t: &Translated) -> Plan {
        Self::laid(t, false)
    }

    pub(super) fn together(t: &Translated) -> Plan {
        Self::laid(t, true)
    }

    fn laid(t: &Translated, together: bool) -> Plan {
        use leila_shader::RootType;
        use leila_shader::emit::{SLOT_MEMORY, SLOT_TABLES, USER_VIEW_BIAS, sites};
        let host = &t.host;
        let mut biased = [0u64; 4];
        for u in host.user_data.iter().filter(|u| u.root == RootType::Other(USER_VIEW_BIAS)) {
            biased[usize::from(u.slot / 64)] |= 1 << (u.slot % 64);
        }
        let mut structure_user = [None; sites::RTAS_VIEWS as usize];
        for (k, user) in structure_user.iter_mut().enumerate() {
            *user = host
                .user_data
                .iter()
                .find(|u| u.root == RootType::Other(sites::USER_RTAS + k as u32))
                .map(|u| (u.slot, u.dword));
        }
        let table_used: Vec<_> = t.used.iter().filter(|u| u.root == RootType::Table).copied().collect();
        let mut slots: Vec<u8> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .chain(table_used.iter().map(|u| u.slot))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let tables: Vec<TableLists> = slots
            .into_iter()
            .map(|slot| {
                let used: Vec<_> = table_used.iter().filter(|u| u.slot == slot).copied().collect();
                let mut named = Vec::new();
                for u in &used {
                    let k = (u.table_offset_dwords / 8) as usize;
                    if named.len() <= k {
                        named.resize(k + 1, None);
                    }
                    named[k].get_or_insert(u.kind);
                }
                let mut named_bits = vec![0u64; named.len().div_ceil(64)];
                for (k, _) in named.iter().enumerate().filter(|(_, kind)| kind.is_some()) {
                    named_bits[k / 64] |= 1 << (k % 64);
                }
                let half_dwords: Vec<u32> = host.half_views.iter().filter(|h| h.0 == slot).map(|h| h.1).collect();
                let mut halves: Vec<u32> = half_dwords.iter().map(|d| d / 8).collect();
                halves.sort_unstable();
                halves.dedup();
                TableLists {
                    slot,
                    used,
                    named,
                    named_bits,
                    indexed: host.root_indexed_views.iter().filter(|v| v.table_slot == slot).copied().collect(),
                    halves,
                    half_dwords,
                    slot_bits: {
                        let mut bits = Vec::new();
                        for v in host.slot_views.iter().filter(|v| v.0 == slot && v.1 != leila_shader::emit::EVERY_ENTRY) {
                            let at = v.1 as usize / 64;
                            if bits.len() <= at {
                                bits.resize(at + 1, 0u64);
                            }
                            bits[at] |= 1 << (v.1 % 64);
                        }
                        bits
                    },
                    every_slot: host.slot_views.contains(&(slot, leila_shader::emit::EVERY_ENTRY)),
                    #[cfg(feature = "diagnostics")]
                    constant_reads: host
                        .constant_reads
                        .iter()
                        .filter(|r| r.0 == slot)
                        .map(|&(_, dword, end, computed)| (dword, end, computed))
                        .collect(),
                }
            })
            .collect();
        let direct = crate::root_srv::reads(host);
        let mut room = if together {
            let mut end = Room::needs::<TablePlan>(0, tables.len());
            for t in &tables {
                end = Room::needs::<u64>(end, t.named_bits.len());
                end = Room::needs::<u64>(end, t.slot_bits.len());
                end = Room::needs::<u32>(end, t.halves.len());
                end = Room::needs::<u32>(end, t.half_dwords.len());
                end = Room::needs::<leila_shader::resource::RootIndexedView>(end, t.indexed.len());
            }
            end = Room::needs::<leila_shader::emit::UserData>(end, host.user_data.len());
            end = Room::needs::<crate::root_srv::Read>(end, direct.len());
            for t in &tables {
                end = Room::needs::<Option<leila_shader::ResourceType>>(end, t.named.len());
            }
            for t in &tables {
                end = Room::needs::<leila_shader::UsedResource>(end, t.used.len());
                #[cfg(feature = "diagnostics")]
                {
                    end = Room::needs::<(u32, u32, u32)>(end, t.constant_reads.len());
                }
            }
            Room::together(Room::needs::<leila_shader::UsedResource>(end, table_used.len()))
        } else {
            Room::default()
        };
        let mut plans: Vec<TablePlan> = tables
            .iter()
            .map(|t| TablePlan { slot: t.slot, every_slot: t.every_slot, ..TablePlan::default() })
            .collect();
        let held = room.hold(&plans);
        for (p, t) in plans.iter_mut().zip(&tables) {
            p.named_bits = room.put(&t.named_bits);
            p.slot_bits = room.put(&t.slot_bits);
            p.halves = room.put(&t.halves);
            p.half_dwords = room.put(&t.half_dwords);
            p.indexed = room.put(&t.indexed);
        }
        let users = together.then(|| room.put(&host.user_data));
        let direct = room.put(&direct);
        for (p, t) in plans.iter_mut().zip(&tables) {
            p.named = room.put(&t.named);
        }
        for (p, t) in plans.iter_mut().zip(&tables) {
            p.used = room.put(&t.used);
            #[cfg(feature = "diagnostics")]
            {
                p.constant_reads = room.put(&t.constant_reads);
            }
        }
        let table_used = room.put(&table_used);
        let tables = room.fill(held, &plans);
        Plan {
            room,
            users,
            direct,
            cbvs: host.user_data.iter().any(|u| leila_shader::emit::promote::cbv_index(u).is_some()),
            lists: host.root_srvs.contains(&SLOT_TABLES)
                || host.user_data.iter().any(|u| leila_shader::emit::promote::view(u).is_some()),
            memory: host.root_srvs.contains(&SLOT_MEMORY),
            structures: host.root_srvs.iter().any(|&s| sites::is_rtas_slot(s)),
            biased,
            structure_user,
            table_used,
            tables,
        }
    }

    pub(crate) fn biased(&self, slot: u8) -> bool {
        self.biased[usize::from(slot / 64)] & 1 << (slot % 64) != 0
    }
}

fn fixed_sources<'a>(
    hash: &str,
    host: &leila_shader::emit::HostShader,
    bindings: impl Iterator<Item = &'a (u8, u32)>,
) -> Box<[Option<(u8, u32)>]> {
    use leila_shader::emit::promote;
    let mut sources = Vec::new();
    for &(slot, param) in bindings {
        let source = if crate::shader_replace::gi::register(slot) {
            crate::shader_replace::gi::location(hash, host, slot)
        } else if promote::register(slot) || promote::sampler_register(slot) {
            host.user_data.iter().find(|u| {
                promote::view(u) == Some(slot) || promote::sampler_range(u) == Some(slot)
            }).map(|u| (u.slot, u.dword))
        } else {
            continue;
        };
        let i = param as usize;
        if i >= sources.len() {
            sources.resize(i + 1, None);
        }
        sources[i] = source;
    }
    sources.into_boxed_slice()
}

impl Stage {
    fn needs_fallback(&self) -> bool {
        self.plan.cbvs
            || !self.bundles.is_empty()
            || !self.direct_views.is_empty()
            || self.root_cbvs.iter().any(|&(slot, _)| slot == leila_shader::emit::promote::wide_views::SLOT)
    }

    pub(crate) fn translated(&self) -> &Translated {
        if self.fallback {
            return self.shader.translate_unreplaced(self.quad).expect("fallback translation was cached before pipeline construction");
        }
        translation(&self.shader, self.quad, self.lists)
            .expect("host pipelines are made from translated shaders")
    }
}

impl HostPipeline {
    pub(super) fn near(&self, n: u8) -> bool {
        use crate::listahead::fetch;
        if n == 2 {
            for stage in &self.stages {
                fetch(stage, size_of::<Stage>());
            }
            return true;
        }
        let together = crate::listbinds::on();
        for stage in &self.stages {
            let plan = stage.plan_now(together);
            if n == 3 {
                stage.shader.near();
                fetch(plan, size_of::<Plan>());
            } else {
                if let Some(users) = &plan.users {
                    fetch(users.as_ptr(), size_of_val(&users[..]));
                }
                fetch(plan.tables.as_ptr(), size_of_val(&plan.tables[..]));
                fetch(plan.direct.as_ptr(), size_of_val(&plan.direct[..]));
            }
        }
        n == 3
    }
}

fn should_retry_without_replacement(device_healthy: bool, any_replaced: bool) -> bool {
    device_healthy && any_replaced
}

enum BuildOutcome {
    PassedOver,
    Refused,
}

fn translation(s: &Shader, quad: bool, lists: bool) -> Option<&Translated> {
    s.stage_translation(quad, lists)
}

fn dynamic_bias_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_DYNAMIC_DEPTH_BIAS"))
}

type ShadowSlot = std::sync::Mutex<Option<ID3D12PipelineState>>;
static SHADOWS: LazyLock<std::sync::Mutex<HashMap<String, std::sync::Weak<ShadowSlot>>>> =
    LazyLock::new(Default::default);

fn shadow_pipeline(
    name: &str,
    dynamic: bool,
    create: impl FnOnce() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<(ID3D12PipelineState, Option<Arc<ShadowSlot>>)> {
    if !dynamic {
        return create().map(|pso| (pso, None));
    }
    super::blobs::note_name(name);
    let slot = {
        let mut shadows = SHADOWS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = shadows.get(name).and_then(std::sync::Weak::upgrade) {
            slot
        } else {
            if shadows.len() == shadows.capacity() {
                shadows.retain(|_, slot| slot.strong_count() != 0);
            }
            let slot = Arc::new(std::sync::Mutex::new(None));
            shadows.insert(name.to_owned(), Arc::downgrade(&slot));
            slot
        }
    };
    let mut entry = slot.lock().unwrap_or_else(|e| e.into_inner());
    let pso = match entry.as_ref() {
        Some(pso) => pso.clone(),
        None => {
            let pso = create()?;
            *entry = Some(pso.clone());
            pso
        }
    };
    drop(entry);
    Ok((pso, Some(slot)))
}

fn skip_rt_pipelines() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LEILA_SKIP_RT_PIPELINES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "pipelines: ray-tracing pipelines are not made when the host cannot run ray tracing \
                 (LEILA_SKIP_RT_PIPELINES)"
            );
        }
        on
    })
}

fn stage_uses_host_rt(host: &leila_shader::emit::HostShader, hash: &str) -> bool {
    use leila_shader::emit::sites;
    host.root_srvs.iter().any(|&s| sites::is_rtas_slot(s))
        || host
            .root_uavs
            .iter()
            .any(|&s| crate::rt::is_positions_slot(s) || s == sites::SLOT_RT_COUNTS)
        || crate::shader_replace::heap_structures(hash)
}

fn skip_stage_without_host_rt(
    switch_on: bool,
    host_ray_queries: Option<bool>,
    uses_host_rt: impl FnOnce() -> bool,
) -> bool {
    switch_on && host_ray_queries == Some(false) && uses_host_rt()
}

pub(crate) struct TableFallback {
    graphics: Option<Arc<GraphicsState>>,
    quad: bool,
    raw: OnceLock<TablePso>,
    tries: std::sync::Mutex<Tries>,
    pub(crate) stock: Option<OnceLock<Box<HostPipeline>>>,
    building: std::sync::Mutex<()>,
    eager: bool,
}

fn note_cbv_miss() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static MISSES: AtomicU64 = AtomicU64::new(0);
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let misses = MISSES.fetch_add(1, Relaxed) + 1;
    let ms = START.elapsed().as_millis() as u64;
    let next = NEXT.load(Relaxed);
    if ms >= next && NEXT.compare_exchange(next, ms + 5000, Relaxed, Relaxed).is_ok() {
        tracing::info!(misses, elapsed_ms = ms, "promoted CBV: draw and dispatch misses since first short or missing view");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unbuilt {
    Now,
    Never,
}

const RETRIES: [std::time::Duration; 3] =
    [std::time::Duration::from_secs(1), std::time::Duration::from_secs(5), std::time::Duration::from_secs(25)];

#[derive(Debug, Default)]
struct Tries {
    failed: usize,
    again: Option<std::time::Instant>,
}

impl Tries {
    fn due(&self, now: std::time::Instant) -> bool {
        self.failed == 0 || self.again.is_some_and(|at| now >= at)
    }

    fn fail(&mut self, why: Unbuilt, now: std::time::Instant) {
        self.again = match why {
            Unbuilt::Now => RETRIES.get(self.failed).map(|&wait| now + wait),
            Unbuilt::Never => None,
        };
        self.failed += 1;
    }
}

fn build_table_pso<'a, T>(
    raw: &'a OnceLock<T>,
    tries: &std::sync::Mutex<Tries>,
    build: impl FnOnce() -> Result<T, Unbuilt>,
) -> Option<&'a T> {
    if let Some(made) = raw.get() {
        return Some(made);
    }
    let mut tries = tries.lock().unwrap_or_else(|e| e.into_inner());
    if raw.get().is_none() && tries.due(std::time::Instant::now()) {
        match build() {
            Ok(made) => {
                let _ = raw.set(made);
            }
            Err(why) => tries.fail(why, std::time::Instant::now()),
        }
    }
    raw.get()
}

fn select_table_pso<'a, T>(
    miss: bool,
    prepared: bool,
    raw: &'a OnceLock<T>,
    tries: &std::sync::Mutex<Tries>,
    build: impl FnOnce() -> Result<T, Unbuilt>,
) -> Result<Option<&'a T>, ()> {
    if !miss {
        return Ok(None);
    }
    if prepared {
        return raw.get().map(Some).ok_or(());
    }
    note_cbv_miss();
    build_table_pso(raw, tries, build).map(Some).ok_or(())
}

impl TableFallback {
    pub(crate) fn prepare_stock(&self, p: &HostPipeline) {
        let Some(stock) = &self.stock else { return };
        let _building = self.building.lock().unwrap_or_else(|e| e.into_inner());
        if stock.get().is_some() { return }
        let Some(host) = host() else { return };
        let key = self.crash_key(p, "stock");
        if key.as_deref().is_some_and(super::compiler_guard::left_out) { return }
        let guard = super::compiler_guard::Here::new();
        let shaders: Vec<_> = p.stages.iter().take(p.stages.len() - usize::from(p.quad_stage))
            .map(|s| s.shader.clone()).collect();
        if let Some(raw) = HostPipeline::make_variant(
            &host.device, host.mesh_shaders(), host.ray_queries(), host.depth_bounds(),
            p.depth_bias.is_some(), &|| { host.log_messages(); }, &shaders,
            self.graphics.as_deref(), self.quad, true, &mut false,
        ) && raw.rects == p.rects && raw.state == p.state
            && !raw.stages.iter().any(Stage::needs_fallback)
        {
            let _ = stock.set(Box::new(raw));
            crate::descriptor::host::bundle_ready();
        } else {
            if guard.crashed() && let Some(key) = &key {
                super::compiler_guard::crashed_here(key, &p.name);
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(pipeline = %p.name, "stock pipeline unavailable, retrying on bundle miss"));
        }
    }

    fn crash_key(&self, p: &HostPipeline, what: &str) -> Option<String> {
        super::compiler_guard::on().then(|| {
            let title = p.stages.iter().take(p.stages.len() - usize::from(p.quad_stage));
            let key = super::make::key_of(
                title.map(|s| (s.shader.stage, s.shader.hash.as_str())),
                self.graphics.as_deref(),
            );
            format!("{key} {what}{}", if self.quad { " quad mask" } else { "" })
        })
    }

    pub(crate) fn select(&self, pipeline: &HostPipeline, miss: bool) -> Result<Option<&TablePso>, ()> {
        select_table_pso(miss, self.eager, &self.raw, &self.tries, || self.build_noted(pipeline))
    }

    pub(crate) fn prepare_table(&self, p: &HostPipeline) {
        if self.stock.is_none() && !self.eager {
            let _ = build_table_pso(&self.raw, &self.tries, || self.build_noted(p));
        }
    }

    fn build_noted(&self, pipeline: &HostPipeline) -> Result<TablePso, Unbuilt> {
        let primary = super::blobs::take_last_name();
        let start = std::time::Instant::now();
        let key = self.crash_key(pipeline, "fallback");
        let raw = if key.as_deref().is_some_and(super::compiler_guard::left_out) {
            Err(Unbuilt::Never)
        } else {
            let guard = super::compiler_guard::Here::new();
            let raw = self.build(pipeline);
            if guard.crashed() && let Some(key) = &key {
                super::compiler_guard::crashed_here(key, &pipeline.name);
                Err(Unbuilt::Never)
            } else {
                raw
            }
        };
        let build_ms = start.elapsed().as_secs_f64() * 1000.0;
        let _ = super::blobs::take_last_name();
        if let Some(name) = primary {
            super::blobs::note_name(&name);
        }
        match &raw {
            Ok(_) => tracing::info!(pipeline = %pipeline.name, build_ms, "promoted bindings: built fallback PSO"),
            Err(why) => tracing::error!(
                pipeline = %pipeline.name,
                build_ms,
                may_be_tried_again = matches!(why, Unbuilt::Now),
                "promoted bindings: fallback PSO unavailable, dropping affected draws"
            ),
        }
        raw
    }

    fn build(&self, p: &HostPipeline) -> Result<TablePso, Unbuilt> {
        let host = host().ok_or(Unbuilt::Now)?;
        super::blobs::label(p.name.clone());
        let shaders: Vec<_> = p.stages.iter().map(|s| s.shader.clone()).collect();
        let stages: Vec<_> = p.stages.iter().map(|s| {
            let visibility = match s.shader.stage {
                "compute" => D3D12_SHADER_VISIBILITY_ALL,
                "mesh" => D3D12_SHADER_VISIBILITY_MESH,
                "vertex" => D3D12_SHADER_VISIBILITY_VERTEX,
                _ => D3D12_SHADER_VISIBILITY_PIXEL,
            };
            (&s.shader, visibility, s.quad)
        }).collect();
        let raw = HostPipeline::build_once(
            &host.device,
            host.depth_bounds(),
            p.depth_bias.is_some(),
            &|| { host.log_messages(); },
            &shaders,
            &stages,
            p.compute,
            p.mesh,
            p.quad_stage,
            self.graphics.as_deref(),
            self.quad,
            p.stages[0].lists,
            Some(p.stages.iter().map(|s| s.fallback).collect()),
            Some(p),
            None,
        ).map_err(|_| Unbuilt::Now)?;
        if raw.rects != p.rects || raw.state != p.state {
            return Err(Unbuilt::Never);
        }
        Ok(TablePso {
            first_bind: FirstBind::default(),
            pso: raw.pso,
            unk: raw.pso_unk,
            _shared_shadow: raw._shared_shadow,
        })
    }
}

pub(crate) fn fallback_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FALLBACK_AHEAD");
        if on {
            tracing::info!("pipelines: fallbacks are built ahead of the first miss (LEILA_FALLBACK_AHEAD=1)");
        }
        on
    })
}

pub(crate) fn misses_often<'a>(mut shaders: impl Iterator<Item = (&'a str, &'a str)>, dispatched: bool) -> bool {
    const PROGRAMS: [&str; 5] =
        ["c98d45f9c0757861", "659101061154b1f0", "5ad3a82b1c3cc63a", "4af5fbd951bb410a", "3ded230430ee2590"];
    shaders.any(|(stage, hash)| if stage == "compute" { dispatched } else { PROGRAMS.contains(&hash) })
}

fn first_bind_lock() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = leila_core::switch::on("LEILA_FIRST_BIND_LOCK");
        tracing::info!(on, "pipelines: a first bind has its pipeline to itself (LEILA_FIRST_BIND_LOCK)");
        on
    })
}

#[derive(Default)]
pub(crate) struct FirstBind(std::sync::atomic::AtomicBool);

impl FirstBind {
    #[inline]
    pub(crate) fn run(&self, pso: usize, bind: impl FnOnce()) {
        if self.0.load(std::sync::atomic::Ordering::Acquire) {
            bind();
        } else {
            self.first(pso, first_bind_lock(), bind);
        }
    }

    #[cold]
    fn first(&self, pso: usize, lock: bool, bind: impl FnOnce()) {
        static TURNS: [std::sync::Mutex<()>; 64] = [const { std::sync::Mutex::new(()) }; 64];
        let turn = lock.then(|| TURNS[(pso >> 4) % TURNS.len()].lock().unwrap_or_else(|e| e.into_inner()));
        bind();
        self.0.store(true, std::sync::atomic::Ordering::Release);
        drop(turn);
    }
}

#[cfg(test)]
#[test]
fn first_binds_of_a_pipeline_take_turns_and_later_ones_do_not_wait() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let (holders, inside, most, runs) =
        ([FirstBind::default(), FirstBind::default()], AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for i in 0..8 {
            let (holders, inside, most, runs) = (&holders, &inside, &most, &runs);
            s.spawn(move || {
                holders[i % 2].first(0x1230, true, || {
                    most.fetch_max(inside.fetch_add(1, SeqCst) + 1, SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    inside.fetch_sub(1, SeqCst);
                    runs.fetch_add(1, SeqCst);
                });
            });
        }
    });
    assert_eq!((most.load(SeqCst), runs.load(SeqCst)), (1, 8));
    let mut ran = false;
    holders[0].run(0x1230, || holders[1].run(0x1230, || ran = true));
    assert!(ran);
}

struct LabCode<'a> {
    codes: &'a [Option<Arc<[u8]>>],
    rects: bool,
}

impl LabCode<'_> {
    fn of(&self, stage: usize) -> Option<&[u8]> {
        self.codes.get(stage)?.as_deref()
    }
}

pub(crate) struct Recipe {
    pub(crate) name: String,
    shaders: Vec<Arc<Shader>>,
    stages: Vec<(bool, bool)>,
    lists: bool,
    graphics: Option<Arc<GraphicsState>>,
    quad: bool,
    compute: bool,
    mesh: bool,
    quad_stage: bool,
    rects: bool,
    dynamic: bool,
    state: String,
    root: usize,
}

impl Recipe {
    fn of(p: &HostPipeline, graphics: Option<&Arc<GraphicsState>>, quad: bool) -> Self {
        Recipe {
            name: p.name.clone(),
            shaders: p.stages.iter().map(|s| s.shader.clone()).collect(),
            stages: p.stages.iter().map(|s| (s.quad, s.fallback)).collect(),
            lists: p.stages.first().is_some_and(|s| s.lists),
            graphics: graphics.cloned(),
            quad,
            compute: p.compute,
            mesh: p.mesh,
            quad_stage: p.quad_stage,
            rects: p.rects,
            dynamic: p.depth_bias.is_some(),
            state: p.state.clone(),
            root: p.root.as_raw() as usize,
        }
    }

    pub(crate) fn programs(&self) -> impl Iterator<Item = (usize, &str, &'static str)> {
        let own = self.shaders.len() - usize::from(self.quad_stage);
        self.shaders
            .iter()
            .zip(&self.stages)
            .enumerate()
            .take(own)
            .filter(|(_, (_, (quad, fallback)))| !quad && !fallback)
            .map(|(i, (s, _))| (i, s.hash.as_str(), s.stage))
    }

    pub(crate) fn running(&self, i: usize) -> Option<&leila_shader::emit::HostShader> {
        let (quad, fallback) = *self.stages.get(i)?;
        let shader = self.shaders.get(i)?;
        let t = if fallback { shader.translate_unreplaced(quad) } else { translation(shader, quad, self.lists) };
        t.map(|t| &t.host)
    }

    pub(crate) fn state(&self) -> &str {
        &self.state
    }

    pub(crate) fn lean_stages(&self) -> Option<(LeanStage<'_>, Option<LeanStage<'_>>)> {
        let (mesh, pixel) = match &self.shaders[..] {
            [mesh] => (mesh, None),
            [mesh, pixel] => (mesh, Some(pixel)),
            _ => return None,
        };
        let own = self.stages.len() == self.shaders.len() && self.stages.iter().all(|s| *s == (false, false));
        if !own || !self.mesh || self.quad_stage || mesh.stage != "mesh" || pixel.is_some_and(|p| p.stage != "pixel") {
            return None;
        }
        let of = |shader| {
            let t = translation(shader, false, self.lists).filter(|t| !t.replaced)?;
            Some(LeanStage { shader, running: &t.host, lists: self.lists })
        };
        let pixel = match pixel {
            Some(pixel) => Some(of(pixel)?),
            None => None,
        };
        Some((of(mesh)?, pixel))
    }

    pub(crate) fn build(&self, what: &str, codes: &[Option<Arc<[u8]>>]) -> Result<TablePso, &'static str> {
        let host = host().ok_or("no host device")?;
        super::blobs::label(format!("{what}: {}", self.name));
        let guard = super::compiler_guard::Here::new();
        let stages: Vec<_> = self
            .shaders
            .iter()
            .zip(&self.stages)
            .map(|(s, &(quad, _))| {
                let visibility = match s.stage {
                    "compute" => D3D12_SHADER_VISIBILITY_ALL,
                    "mesh" => D3D12_SHADER_VISIBILITY_MESH,
                    "vertex" => D3D12_SHADER_VISIBILITY_VERTEX,
                    _ => D3D12_SHADER_VISIBILITY_PIXEL,
                };
                (s, visibility, quad)
            })
            .collect();
        let own = self.shaders.len() - usize::from(self.quad_stage);
        let made = HostPipeline::build_once(
            &host.device,
            host.depth_bounds(),
            self.dynamic,
            &|| {
                host.log_messages();
            },
            &self.shaders[..own],
            &stages,
            self.compute,
            self.mesh,
            self.quad_stage,
            self.graphics.as_deref(),
            self.quad,
            self.lists,
            Some(self.stages.iter().map(|s| s.1).collect()),
            None,
            Some(&LabCode { codes, rects: self.rects }),
        );
        if guard.crashed() {
            return Err("the driver's compiler crashed on it");
        }
        let made = made.map_err(|_| "the host refused the pipeline")?;
        if made.root.as_raw() as usize != self.root {
            return Err("its root signature is another one");
        }
        if made.rects != self.rects || made.state != self.state || made.depth_bias.is_some() != self.dynamic {
            return Err("its state came out otherwise");
        }
        Ok(TablePso {
            first_bind: FirstBind::default(),
            pso: made.pso,
            unk: made.pso_unk,
            _shared_shadow: made._shared_shadow,
        })
    }
}

pub(crate) struct LeanStage<'a> {
    shader: &'a Shader,
    running: &'a leila_shader::emit::HostShader,
    lists: bool,
}

impl LeanStage<'_> {
    pub(crate) fn running(&self) -> &leila_shader::emit::HostShader {
        self.running
    }

    pub(crate) fn lean(&self, form: leila_shader::emit::lean::Form<'_>) -> Option<Vec<u8>> {
        let mut host = self.shader.lean_translation(self.lists, form)?;
        let code = std::mem::take(&mut host.dxil);
        same_but_code(&host, self.running).then_some(code)
    }
}

fn same_but_code(bare: &leila_shader::emit::HostShader, whole: &leila_shader::emit::HostShader) -> bool {
    let mut whole = whole.clone();
    whole.dxil = Vec::new();
    *bare == whole
}

pub(crate) struct TablePso {
    pub(crate) first_bind: FirstBind,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) unk: Option<windows::core::IUnknown>,
    _shared_shadow: Option<Arc<ShadowSlot>>,
}

pub(crate) struct HostPipeline {
    pub(crate) table_fallback: Option<Box<TableFallback>>,
    pub(crate) depth_bias: Option<[f32; 3]>,
    _shared_shadow: Option<Arc<ShadowSlot>>,
    pub(crate) raw: Option<Box<super::rr_raw::RawSibling>>,
    pub(crate) compute: bool,
    pub(crate) mesh: bool,
    pub(crate) first_bind: FirstBind,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso_unk: Option<windows::core::IUnknown>,
    pub(crate) root_unk: Option<windows::core::IUnknown>,
    pub(crate) stages: Vec<Stage>,
    pub(crate) slots: u32,
    pub(crate) inputs: Arc<[Input]>,
    pub(crate) input_ranges: [(u8, u8); 32],
    pub(crate) rects: bool,
    pub(crate) name: String,
    pub(crate) shared_name: std::sync::OnceLock<Arc<str>>,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) state: String,
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    pub(crate) quad_stage: bool,
    pub(crate) card_name: std::sync::OnceLock<&'static str>,
    pub(crate) world: bool,
    pub(crate) coarse: std::sync::OnceLock<Result<(), crate::vrs::Skip>>,
    pub(crate) no_rt_skip: bool,
    pub(crate) no_rt_barrier: bool,
    pub(crate) light: Option<u8>,
    pub(crate) lab: Option<Arc<crate::lab::Seat>>,
    pub(crate) lean: Option<Arc<crate::meshlean::Seat>>,
}

fn barrier_without_inline_rt(hash: &str, inline_rt: bool) -> bool {
    !inline_rt && hash == "bad01f53f53248e5"
}

fn skip_without_inline_rt(hash: &str, inline_rt: bool) -> bool {
    !inline_rt
        && matches!(
            hash,
            "14264103296aa43a"
                | "715da27a0501263f"
                | "e07a678d3f79d4cd"
                | "5ff1c28eb25904c0"
                | "b58eb3ca6ee46427"
                | "f607780aa8e502d0"
                | "a53a7977fe762268"
                | "a1b20bc47e3c9597"
                | "17829ac71aab4e8d"
                | "e8c962358d862e3f"
                | "afeea48bbb9913ad"
        )
}

#[derive(Debug)]
enum Fallback<T> {
    Made(T, bool),
    PassedOver,
    Refused(windows::core::Error),
}

fn with_rect_fallback<T>(
    gs: bool,
    mut make: impl FnMut(bool) -> windows::core::Result<T>,
    passed_over: impl Fn() -> bool,
    retrying: impl FnOnce(),
) -> Fallback<T> {
    let made = make(gs);
    if made.is_err() && passed_over() {
        return Fallback::PassedOver;
    }
    let (made, gs) = match made {
        Err(_) if gs => {
            retrying();
            (make(false), false)
        }
        made => (made, gs),
    };
    match made {
        Ok(pso) => Fallback::Made(pso, gs),
        Err(_) if passed_over() => Fallback::PassedOver,
        Err(e) => Fallback::Refused(e),
    }
}

pub(super) fn promoted_or_lists<T>(
    mut make: impl FnMut(bool, &mut bool) -> Option<T>,
    passed_over: impl Fn() -> bool,
) -> Option<T> {
    let mut promoted = false;
    let made = make(false, &mut promoted);
    if promoted && made.is_none() && !passed_over() {
        return make(true, &mut false);
    }
    made
}

fn conservative_retry_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LEILA_CONSERVATIVE_RETRY")
            .is_none_or(|_| leila_core::switch::on("LEILA_CONSERVATIVE_RETRY"));
        if !on {
            tracing::info!("host pipeline: conservative retry off (LEILA_CONSERVATIVE_RETRY)");
        }
        on
    })
}

fn needs_ray_queries(root_srvs: &[u8], root_uavs: &[u8], heap_structures: bool) -> bool {
    heap_structures
        || root_srvs
            .iter()
            .any(|&slot| leila_shader::emit::sites::is_rtas_slot(slot))
        || root_uavs
            .iter()
            .any(|&slot| crate::rt::is_positions_slot(slot) || slot == leila_shader::emit::sites::SLOT_RT_COUNTS)
}

fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "host pipeline: none for this pipeline, {reason}");
    }
    None
}

impl HostPipeline {
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&Arc<GraphicsState>>, quad: bool) -> Option<HostPipeline> {
        let host = host()?;
        let mut pipeline = Self::make_on(
            &host.device,
            host.mesh_shaders(),
            host.ray_queries(),
            host.depth_bounds(),
            host.dynamic_depth_bias,
            || {
                host.log_messages();
            },
            shaders,
            g.map(Arc::as_ref),
            quad,
        )?;
        if pipeline.stages.iter().any(Stage::needs_fallback) {
            let eager = leila_core::switch::on("LEILA_DIRECT_EAGER")
                && pipeline.stages.iter().any(|s| !s.direct_views.is_empty());
            let fallback = TableFallback {
                graphics: g.cloned(),
                quad,
                raw: OnceLock::new(),
                tries: Default::default(),
                building: Default::default(),
                stock: pipeline.stages.iter().any(|s| !s.bundles.is_empty()).then(OnceLock::new),
                eager,
            };
            if eager {
                let primary = super::blobs::take_last_name();
                let raw = fallback.build(&pipeline).ok();
                let _ = super::blobs::take_last_name();
                if let Some(name) = primary {
                    super::blobs::note_name(&name);
                }
                let Some(raw) = raw else {
                    if super::blobs::passed_over() { return None }
                    return Self::make_variant(
                        &host.device, host.mesh_shaders(), host.ray_queries(), host.depth_bounds(),
                        pipeline.depth_bias.is_some(), &|| { host.log_messages(); }, shaders,
                        g.map(Arc::as_ref), quad, true, &mut false,
                    );
                };
                let _ = fallback.raw.set(raw);
            }
            pipeline.table_fallback = Some(Box::new(fallback));
        }
        if crate::lab::on() {
            pipeline.lab = Some(Arc::new(crate::lab::Seat::new(Recipe::of(&pipeline, g, quad))));
        } else if pipeline.mesh && !quad && crate::meshlean::wants(pipeline.stages.len()) {
            pipeline.lean = Some(crate::meshlean::Seat::new(Recipe::of(&pipeline, g, quad)));
        }
        if let [stage] = &pipeline.stages[..]
            && pipeline.compute
        {
            pipeline.raw = super::rr_raw::RawSibling::of(stage, &pipeline.root);
        }
        Some(pipeline)
    }

    pub(crate) fn raw_bound(&self, token: crate::rrraw::state::Token) -> Option<&ID3D12PipelineState> {
        self.raw.as_ref()?.bound(token)
    }

    pub(crate) fn raw_program(&self) -> Option<u64> {
        self.raw_programs().next()
    }

    pub(crate) fn raw_programs(&self) -> impl Iterator<Item = u64> + Clone + '_ {
        self.stages.iter().filter_map(super::rr_raw::program_of)
    }

    pub(crate) fn raw_executed(
        &self,
        list: &crate::host::HostList,
        program: u64,
        token: crate::rrraw::state::Token,
        boot: Option<crate::rrraw::state::BootFrame>,
        pso: usize,
    ) {
        use crate::rrraw::state::{BootNote, Taint, boot_note, note_bound, taint};
        let sibling = self.raw_bound(token).is_some_and(|raw| raw.as_raw() as usize == pso);
        match boot {
            Some(frame) => boot_note(list, frame, BootNote::Dispatch { program, sibling }),
            None if sibling => note_bound(program, token),
            None if token.raw => taint(Taint::Refused(crate::rrraw::SIBLING_ABSENT)),
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_on(
        device: &ID3D12Device,
        mesh_shaders: bool,
        ray_queries: bool,
        depth_bounds_supported: bool,
        dynamic_depth_bias: bool,
        log_messages: impl Fn(),
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
    ) -> Option<HostPipeline> {
        let dynamic = dynamic_depth_bias
            && dynamic_bias_wanted()
            && g.is_some_and(|g| g.host_raster(true).1.is_some());
        let attempt = |dynamic: bool| {
            promoted_or_lists(
                |lists, promoted| {
                    Self::make_variant(
                        device,
                        mesh_shaders,
                        ray_queries,
                        depth_bounds_supported,
                        dynamic,
                        &log_messages,
                        shaders,
                        g,
                        quad,
                        lists,
                        promoted,
                    )
                },
                super::blobs::passed_over,
            )
        };
        let made = attempt(dynamic);
        if dynamic && made.is_none() && !super::blobs::passed_over() {
            return attempt(false);
        }
        made
    }

    #[allow(clippy::too_many_arguments)]
    fn make_variant(
        device: &ID3D12Device,
        mesh_shaders: bool,
        ray_queries: bool,
        depth_bounds_supported: bool,
        dynamic: bool,
        log_messages: &dyn Fn(),
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        quad: bool,
        lists: bool,
        promoted: &mut bool,
    ) -> Option<HostPipeline> {
        let _zone = leila_tracy::zone!("host pipeline", "{shaders:?}");
        super::blobs::label(format!("{shaders:?}"));
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return refuse(
                "only vertex, mesh, pixel and compute stages are translated",
                shaders,
            );
        }
        let mesh = find("mesh");
        if quad && compute.is_some() {
            return refuse("a quad mask variant of a compute pipeline", shaders);
        }
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => Some(super::quad_mask_stage(first, false)?),
            _ => None,
        };
        let stages = if let Some(cs) = compute {
            vec![(cs, D3D12_SHADER_VISIBILITY_ALL, false)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH, false),
                (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
                (None, None) => return refuse("no vertex or mesh shader", shaders),
            };
            let mut stages = vec![first];
            stages.extend(find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, quad)));
            stages.extend(quad_stage.as_ref().map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL, false)));
            stages
        };
        if mesh.is_some() && !mesh_shaders {
            return refuse("the host GPU has no mesh shaders (or no shader model 6.6)", shaders);
        }
        let skip_rt = skip_rt_pipelines();
        let host_rt = crate::host::host_if_initialized().map(|h| h.ray_queries());
        let mut dwords = 0;
        for &(s, _, quad) in &stages {
            let t = translation(s, quad, lists)?;
            if skip_stage_without_host_rt(skip_rt, host_rt, || stage_uses_host_rt(&t.host, &s.hash)) {
                return refuse(
                    "the host GPU cannot run ray tracing (DXR tier below 1.1), so its ray-tracing pipeline is not made \
                     (LEILA_SKIP_RT_PIPELINES)",
                    shaders,
                );
            }
            if !ray_queries
                && needs_ray_queries(
                    &t.host.root_srvs,
                    &t.host.root_uavs,
                    crate::shader_replace::heap_structures(&s.hash),
                )
            {
                return refuse(
                    "the host GPU has no ray queries (DXR tier below 1.1); host ray tracing is off and its dispatches \
                     are dropped",
                    shaders,
                );
            }
            if !lists && (crate::root_srv::enabled() || leila_shader::emit::promote::enabled()) {
                dwords += leila_shader::emit::root_srv::dwords(&t.host);
                *promoted |= leila_shader::emit::promote::used(&t.host) || t.host.root_srvs.iter().any(|&r| leila_shader::emit::root_srv::index(r).is_some());
            }
        }
        if *promoted && (dwords > 64 || (crate::root_srv::enabled() && crate::shadow::zeros().is_none())) {
            return None;
        }
        let quad_stage_index = quad_stage.as_ref().map(|_| stages.len() - 1);
        let try_build = |build_stages, fallbacks| {
            Self::build_once(
                device,
                depth_bounds_supported,
                dynamic,
                log_messages,
                shaders,
                build_stages,
                compute.is_some(),
                mesh.is_some(),
                quad_stage.is_some(),
                g,
                quad,
                lists,
                fallbacks,
                None,
                None,
            )
        };
        match try_build(&stages, None) {
            Ok(pso) => Some(pso),
            Err(BuildOutcome::PassedOver) => None,
            Err(BuildOutcome::Refused) => {
                let any_replaced = stages
                    .iter()
                    .any(|&(s, _, q)| translation(s, q, lists).is_some_and(|t| t.replaced));
                let healthy = unsafe { device.GetDeviceRemovedReason() }.is_ok();
                if !should_retry_without_replacement(healthy, any_replaced) {
                    return None;
                }
                let fallbacks: Vec<bool> = stages
                    .iter()
                    .map(|&(s, _, q)| {
                        translation(s, q, lists).is_some_and(|t| t.replaced) && s.translate_unreplaced(q).is_some()
                    })
                    .collect();
                if !fallbacks.iter().any(|&fallback| fallback) {
                    return None;
                }
                let fallback_quad_stage = if quad_stage_index.is_some() && fallbacks[0] {
                    Some(super::quad_mask_stage(stages[0].0, true)?)
                } else {
                    None
                };
                let mut fallback_stages = stages.clone();
                if let (Some(index), Some(stage)) = (quad_stage_index, fallback_quad_stage.as_ref()) {
                    fallback_stages[index].0 = stage;
                }
                tracing::warn!(
                    ?shaders,
                    "host pipeline: refused with shader replacement on healthy device, retrying with translated stages"
                );
                try_build(&fallback_stages, Some(fallbacks)).ok()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_once(
        device: &ID3D12Device,
        depth_bounds_supported: bool,
        dynamic: bool,
        log_messages: &dyn Fn(),
        shaders: &[Arc<Shader>],
        stages: &[(&Arc<Shader>, D3D12_SHADER_VISIBILITY, bool)],
        is_compute: bool,
        is_mesh: bool,
        has_quad_stage: bool,
        g: Option<&GraphicsState>,
        quad: bool,
        lists: bool,
        fallbacks: Option<Vec<bool>>,
        raw_for: Option<&HostPipeline>,
        lab: Option<&LabCode<'_>>,
    ) -> Result<HostPipeline, BuildOutcome> {
        let raw_cbvs = raw_for.is_some();
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
        let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
        let mut bundle_ranges = Vec::new();
        let mut samplers = Vec::new();
        let mut bound = Vec::new();
        let mut places = Vec::new();
        let layout = root_layout();
        let host = crate::host::host_if_initialized();
        let is_amd = host.is_some_and(|h| h.is_amd());
        let layout_on = root_layout_applies(layout, is_amd);
        let vendor = if is_amd {
            "amd"
        } else if host.is_some_and(|h| h.is_discrete_nvidia()) {
            "nvidia"
        } else {
            "other"
        };
        if layout_on {
            static LOGGED: std::sync::Once = std::sync::Once::new();
            LOGGED.call_once(|| {
                tracing::info!(
                    ?layout,
                    vendor,
                    "root signatures (LEILA_ROOT_LAYOUT): root constants first, unused stages denied"
                );
            });
        }
        let user_data = if layout_on {
            let mut wanted = Vec::with_capacity(stages.len());
            for (k, &(shader, visibility, quad)) in stages.iter().enumerate() {
                let fallback = fallbacks.as_ref().is_some_and(|v| v[k]);
                let translated = if fallback {
                    shader.translate_unreplaced(quad)
                } else {
                    translation(shader, quad, lists)
                }
                .ok_or(BuildOutcome::Refused)?;
                wanted.push((translated.host.user_data_dwords(), visibility));
            }
            hoist_user_data(&mut params, &wanted)
        } else {
            vec![None; stages.len()]
        };
        for (k, &(shader, visibility, quad)) in stages.iter().enumerate() {
            let fallback = fallbacks.as_ref().is_some_and(|v| v[k]);
            let translated = if fallback {
                shader.translate_unreplaced(quad)
            } else {
                translation(shader, quad, lists)
            }
            .ok_or(BuildOutcome::Refused)?;
            let t = &translated.host;
            let mut stage = Stage {
                shader: shader.clone(),
                user_data: user_data[k],
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                fixed: Box::default(),
                bundles: Vec::new(),
                direct_views: Vec::new(),
                walks_listed: !leila_shader::emit::sites::no_hit()
                    && !t.root_srvs.iter().any(|&s| leila_shader::emit::sites::is_rtas_slot(s))
                    && u64::from_str_radix(&shader.hash, 16).is_ok_and(leila_shader::emit::sites::listed),
                heap_structures: !fallback && crate::shader_replace::heap_structures(&shader.hash),
                quad,
                lists,
                plan: translated.plan(),
                plan_together: crate::listbinds::ever().then(|| translated.plan_together()),
                fallback,
            };
            let dwords = t.user_data_dwords();
            if dwords > 0 && stage.user_data.is_none() {
                stage.user_data = Some((params.len() as u32, dwords));
                params.push(user_data_param(dwords, visibility));
            }
            for (slots, kind, out) in [
                (
                    &t.root_cbvs,
                    D3D12_ROOT_PARAMETER_TYPE_CBV,
                    &mut stage.root_cbvs,
                ),
                (
                    &t.root_srvs,
                    D3D12_ROOT_PARAMETER_TYPE_SRV,
                    &mut stage.root_srvs,
                ),
                (
                    &t.root_uavs,
                    D3D12_ROOT_PARAMETER_TYPE_UAV,
                    &mut stage.root_uavs,
                ),
            ] {
                for &slot in slots {
                    let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                    let tabled = if uav {
                        !(slot == leila_shader::emit::SLOT_FAULTS
                            || slot == leila_shader::emit::sites::SLOT_RT_COUNTS
                            || crate::rt::is_positions_slot(slot))
                    } else {
                        kind == D3D12_ROOT_PARAMETER_TYPE_SRV
                            && (slot == leila_shader::emit::SLOT_TABLES || leila_shader::emit::promote::register(slot)
                                || crate::shader_replace::gi::register(slot))
                    };
                    if tabled {
                        let param = view_table(&mut params, &mut ranges, visibility, slot, uav);
                        out.push((slot, param));
                        continue;
                    }
                    out.push((slot, params.len() as u32));
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(slot),
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: root_descriptor_flags(kind, slot),
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                }
            }
            for slot in t.user_data.iter().filter_map(leila_shader::emit::promote::sampler_range) {
                ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    BaseShaderRegister: u32::from(slot),
                    RegisterSpace: SAMPLER_SPACE,
                    Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE,
                    OffsetInDescriptorsFromTableStart: 0,
                }));
                let range = &**ranges.last().expect("just pushed") as *const _;
                stage.root_srvs.push((slot, params.len() as u32));
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                            NumDescriptorRanges: 1,
                            pDescriptorRanges: range,
                        },
                    },
                    ShaderVisibility: visibility,
                });
            }
            let wide = u64::from_str_radix(&shader.hash, 16).is_ok_and(leila_shader::emit::promote::wide_views::wide);
            for u in &t.user_data {
                let Some((class, reg)) = leila_shader::emit::promote::direct(u) else { continue };
                stage.direct_views.push(DirectView {
                    param: view_table(&mut params, &mut ranges, visibility, reg, class == Class::Image),
                    table: u.slot,
                    dword: u.dword,
                    raw: class == Class::Raw,
                    null: wide && class != Class::Image,
                });
            }
            use leila_shader::emit::promote::{Class, bundle};
            let mut entries: Vec<_> = t.user_data.iter().filter_map(|u| {
                let (class, reg) = bundle(u)?;
                Some((class, reg, u.slot, u.dword))
            }).collect();
            entries.sort_unstable();
            while !entries.is_empty() {
                let count = entries.iter().take_while(|e| !e.0.is_sampler()).count().max(1);
                let mut table = Bundle { param: params.len() as u32, entries: Vec::with_capacity(count) };
                let mut spans: Vec<D3D12_DESCRIPTOR_RANGE1> = Vec::new();
                for (class, reg, slot, dword) in entries.drain(..count) {
                    let kind = match class {
                        Class::Sampler | Class::HeapSampler => D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
                        Class::Image => D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                        _ => D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    };
                    if let Some(last) = spans.last_mut()
                        && last.RangeType == kind
                        && last.BaseShaderRegister + last.NumDescriptors == u32::from(reg)
                    {
                        last.NumDescriptors += 1;
                    } else {
                        let sampler = class.is_sampler();
                        spans.push(D3D12_DESCRIPTOR_RANGE1 {
                            RangeType: kind,
                            NumDescriptors: 1,
                            BaseShaderRegister: u32::from(reg),
                            RegisterSpace: if sampler { SAMPLER_SPACE } else { ROOT_CBV_SPACE },
                            Flags: if sampler { D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE }
                                else { D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                                    | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE },
                            OffsetInDescriptorsFromTableStart: table.entries.len() as u32,
                        });
                    }
                    table.entries.push((class, slot, dword));
                }
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                            NumDescriptorRanges: spans.len() as u32,
                            pDescriptorRanges: spans.as_ptr(),
                        },
                    },
                    ShaderVisibility: visibility,
                });
                bundle_ranges.push(spans);
                stage.bundles.push(table);
            }
            let own_samplers = super::samplers::asked(&t.static_samplers);
            places.extend(super::samplers::places(device, &own_samplers));
            for (n, s) in own_samplers.iter().enumerate() {
                samplers.push(D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(s.filter as i32),
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                    MipLODBias: s.mip_lod_bias,
                    MaxAnisotropy: s.max_anisotropy,
                    ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                    BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                    MinLOD: s.min_lod,
                    MaxLOD: s.max_lod,
                    ShaderRegister: n as u32,
                    RegisterSpace: SAMPLER_SPACE,
                    ShaderVisibility: visibility,
                });
            }
            stage.fixed = fixed_sources(&shader.hash, t, stage.root_srvs.iter().chain(&stage.root_uavs));
            bound.push(stage);
        }
        if bound.iter().any(|s| s.plan.cbvs)
            && (bound.iter().map(|s| leila_shader::emit::root_srv::dwords(&s.translated().host)).sum::<u32>() > 64
                || crate::shadow::zeros().is_none())
        {
            return Err(BuildOutcome::Refused);
        }
        if layout_on {
            note_root_cost(&params, vendor);
        }
        let visible: Vec<D3D12_SHADER_VISIBILITY> = stages.iter().map(|&(_, v, _)| v).collect();
        let deny = if is_compute || !layout_on {
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        } else {
            denied_stages(&visible)
        };
        let (root, mut root_blob) = match root_signature(device, &params, &samplers, is_compute, deny) {
            Ok(root) => root,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                return Err(BuildOutcome::Refused);
            }
        };
        root_blob.extend(places);
        if raw_cbvs && bound.iter().any(|s| s.needs_fallback() && translation(&s.shader, s.quad, true).is_none()) {
            return Err(BuildOutcome::Refused);
        }
        let program = |i: usize| {
            let s = bound.get(i)?;
            if raw_cbvs && s.needs_fallback() {
                translation(&s.shader, s.quad, true)
            } else {
                Some(s.translated())
            }
        };
        let code = |i: usize| {
            if let Some(code) = lab.and_then(|l| l.of(i)) {
                return D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() };
            }
            program(i).map_or(D3D12_SHADER_BYTECODE::default(), |t| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: t.host.dxil.as_ptr().cast(),
                    BytecodeLength: t.host.dxil.len(),
                }
            })
        };
        let dxil = |i: usize| lab.and_then(|l| l.of(i)).unwrap_or_else(|| code_slice(program(i)));
        if is_compute {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: code(0),
                ..Default::default()
            };
            let name = super::blobs::name("compute", &root_blob, &[dxil(0)], "");
            tracing::trace!(?shaders, "host pipeline: creating");
            let made = super::blobs::pipeline(
                &name,
                "compute",
                |cached| unsafe {
                    device.CreateComputePipelineState(&*with_cached(&desc, cached, |d, c| d.CachedPSO = c))
                },
            );
            let pso = match made {
                Ok(pso) => pso,
                Err(_) if super::blobs::passed_over() => return Err(BuildOutcome::PassedOver),
                Err(first) => {
                    tracing::warn!(error = %first, ?shaders, "host pipeline: refused");
                    log_messages();
                    if lab.is_some() || !conservative_retry_on() {
                        return Err(BuildOutcome::Refused);
                    }
                    let cs = &shaders[0];
                    let give_up = |why: &str| {
                        tracing::error!(
                            hash = %cs.hash,
                            first = %first,
                            "host pipeline: REFUSED, compute program left without a host pipeline: {why}; its dispatches are dropped"
                        );
                        Err(BuildOutcome::Refused)
                    };
                    let Some(t) = (if raw_cbvs { program(0) } else { cs.translated() }) else {
                        return give_up("it does not translate");
                    };
                    if t.replaced {
                        return give_up("its code is a replacement's, which has no conservative form");
                    }
                    let again = match crate::shader_cache::host_shader_conservative(cs.container()) {
                        Ok(again) => again,
                        Err(e) => return give_up(&format!("the conservative translation failed ({e})")),
                    };
                    if again.dxil == t.host.dxil {
                        return give_up("the conservative translation is the same (no wave-size pin it may leave out)");
                    }
                    if (leila_shader::emit::HostShader { dxil: t.host.dxil.clone(), ..again.clone() }) != t.host {
                        return give_up("the conservative translation binds otherwise");
                    }
                    let cdesc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: again.dxil.as_ptr().cast(),
                            BytecodeLength: again.dxil.len(),
                        },
                        ..Default::default()
                    };
                    let cname = super::blobs::name("compute", &root_blob, &[again.dxil.as_slice()], "conservative");
                    let cmade = super::blobs::pipeline(&cname, "compute", |cached| unsafe {
                        device.CreateComputePipelineState(&*with_cached(&cdesc, cached, |d, c| d.CachedPSO = c))
                    });
                    match cmade {
                        Ok(pso) => {
                            tracing::warn!(
                                ?shaders,
                                first = %first,
                                "host pipeline: REFUSED by the host, made again from the conservative translation \
                                 (no wave-size pin); the program runs"
                            );
                            pso
                        }
                        Err(_) if super::blobs::passed_over() => return Err(BuildOutcome::PassedOver),
                        Err(e) => {
                            log_messages();
                            return give_up(&format!("the conservative translation was refused too ({e})"));
                        }
                    }
                }
            };
            tracing::trace!(?shaders, "host pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            let pso_unk = pso.cast::<windows::core::IUnknown>().ok();
            let root_unk = root.cast::<windows::core::IUnknown>().ok();
            let inline_rt = leila_shader::emit::host_inline_rt();
            let hash = stages.first().map_or("", |(s, _, _)| s.hash.as_str());
            let no_rt_skip = skip_without_inline_rt(hash, inline_rt);
            let no_rt_barrier = barrier_without_inline_rt(hash, inline_rt);
            if no_rt_skip {
                tracing::info!(
                    shader = %hash,
                    "no-rt: skipping all-miss ray-tracing compute pass on host without inline ray queries"
                );
            }
            if no_rt_barrier {
                tracing::info!(
                    shader = %hash,
                    "no-rt: adding global UAV barrier around MaterialTilesInitial on host without inline ray queries"
                );
            }
            return Ok(HostPipeline {
                table_fallback: None,
                first_bind: FirstBind::default(),
                raw: None,
                depth_bias: None,
                _shared_shadow: None,
                compute: true,
                mesh: false,
                pso,
                root,
                pso_unk,
                root_unk,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new().into(),
                input_ranges: [(0, 0); 32],
                rects: false,
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                card_name: std::sync::OnceLock::new(),
                shared_name: std::sync::OnceLock::new(),
                lab: None,
                lean: None,
                world: false,
                coarse: std::sync::OnceLock::new(),
                no_rt_skip,
                no_rt_barrier,
                light: crate::lightwaits::of(hash),
            });
        }
        let Some(g) = g else {
            refuse("graphics state not kept (plain description)", shaders);
            return Err(BuildOutcome::Refused);
        };
        let depth_bounds = if g.depth_bounds {
            if depth_bounds_supported {
                true
            } else {
                static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "depth bounds test: a pipeline enables it and the host GPU does not support it, its draws pass \
                         at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        let sample_mask = if quad { u32::MAX } else { g.sample_mask };
        let (raster, depth_bias) = g.host_raster(dynamic);
        let covering = match shaders {
            [mesh] if is_mesh && shadow_coverage(device) => g.covering_raster(&mesh.hash, raster),
            _ => None,
        };
        let raster = covering.unwrap_or(raster);
        let mut state: Cow<'_, str> = if depth_bias.is_some() || covering.is_some() || quad {
            let mut s = if depth_bias.is_some() || covering.is_some() {
                g.describe_raster(raster)
            } else {
                g.describe().to_owned()
            };
            if quad {
                s.push_str(" quad mask");
            }
            Cow::Owned(s)
        } else {
            Cow::Borrowed(g.describe())
        };
        let flags = if depth_bias.is_some() {
            state.to_mut().push_str(" dynamic depth bias");
            D3D12_PIPELINE_STATE_FLAG_DYNAMIC_DEPTH_BIAS
        } else {
            D3D12_PIPELINE_STATE_FLAG_NONE
        };
        if is_mesh {
            let name = super::blobs::name("mesh triangles", &root_blob, &[dxil(0), dxil(1)], &state);
            tracing::trace!(?shaders, "host pipeline: creating");
            let made = shadow_pipeline(&name, depth_bias.is_some(), || {
                mesh_pipeline(device, &root, code(0), code(1), g, raster, flags, sample_mask, depth_bounds, &name)
            });
            let (pso, shared) = match made {
                Ok(made) => made,
                Err(_) if super::blobs::passed_over() => return Err(BuildOutcome::PassedOver),
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                    log_messages();
                    return Err(BuildOutcome::Refused);
                }
            };
            tracing::trace!(?shaders, "host mesh pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            let pso_unk = pso.cast::<windows::core::IUnknown>().ok();
            let root_unk = root.cast::<windows::core::IUnknown>().ok();
            return Ok(HostPipeline {
                table_fallback: None,
                first_bind: FirstBind::default(),
                raw: None,
                depth_bias,
                _shared_shadow: shared,
                compute: false,
                mesh: true,
                pso,
                root,
                pso_unk,
                root_unk,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new().into(),
                input_ranges: [(0, 0); 32],
                rects: false,
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                quad_stage: has_quad_stage,
                card_name: std::sync::OnceLock::new(),
                shared_name: std::sync::OnceLock::new(),
                lab: None,
                lean: None,
                world: g.draws_world_colour(),
                coarse: std::sync::OnceLock::new(),
                no_rt_skip: false,
                no_rt_barrier: false,
                light: None,
            });
        }

        let mut rect_gs = None;
        if g.topology.0 == RECTANGLES && raw_for.is_none_or(|p| p.rects) && lab.is_none_or(|l| l.rects) {
            let ps = bound.get(1).map(Stage::translated);
            let ps = ps.map(|t| lab.and_then(|l| l.of(1)).unwrap_or(&t.host.dxil));
            let vs = lab.and_then(|l| l.of(0)).unwrap_or(&bound[0].translated().host.dxil);
            match leila_shader::emit::rect_list_gs(vs, ps) {
                Ok(gs) => rect_gs = Some(gs),
                Err(e) => tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back"),
            }
        }
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(0),
            PS: code(1),
            GS: rect_gs.as_ref().map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }
            }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: sample_mask,
            RasterizerState: raster,
            DepthStencilState: g.depth,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: g.inputs.as_ptr(),
                NumElements: g.inputs.len() as u32,
            },
            IBStripCutValue: g.strip_cut,
            PrimitiveTopologyType: match g.topology.0 {
                RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                _ => g.topology,
            },
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            Flags: flags,
            ..Default::default()
        };
        let name = |gs: Option<&Vec<u8>>| match gs {
            Some(gs) => super::blobs::name("graphics rectangles", &root_blob, &[dxil(0), dxil(1), &gs[..]], &state),
            None => super::blobs::name("graphics", &root_blob, &[dxil(0), dxil(1)], &state),
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            shadow_pipeline(name, depth_bias.is_some(), || {
                if depth_bounds {
                    return graphics_depth_bounds_pipeline(device, &root, desc, g.depth1(), name);
                }
                super::blobs::pipeline(
                    name,
                    "graphics",
                    |cached| unsafe {
                        device.CreateGraphicsPipelineState(&*with_cached(desc, cached, |d, c| d.CachedPSO = c))
                    },
                )
            })
        };
        tracing::trace!(?shaders, "host pipeline: creating");
        let made = with_rect_fallback(
            rect_gs.is_some(),
            |with_gs| {
                if !with_gs {
                    desc.GS = D3D12_SHADER_BYTECODE::default();
                }
                make(&desc, &name(rect_gs.as_ref().filter(|_| with_gs)))
            },
            super::blobs::passed_over,
            || {
                tracing::warn!(?shaders, "host pipeline: refused with the rectangle geometry stage, made again without it");
                log_messages();
            },
        );
        let (pso, shared) = match made {
            Fallback::Made((pso, shared), with_gs) => {
                if !with_gs {
                    rect_gs = None;
                }
                (pso, shared)
            }
            Fallback::PassedOver => return Err(BuildOutcome::PassedOver),
            Fallback::Refused(e) => {
                tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                log_messages();
                return Err(BuildOutcome::Refused);
            }
        };
        tracing::trace!(?shaders, "host pipeline: made");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::trace!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host pipeline: graphics state"
        );
        let pso_unk = pso.cast::<windows::core::IUnknown>().ok();
        let root_unk = root.cast::<windows::core::IUnknown>().ok();
        let (inputs, input_ranges) = input_layout(g.elements());
        Ok(HostPipeline {
            table_fallback: None,
            first_bind: FirstBind::default(),
            raw: None,
            depth_bias,
            _shared_shadow: shared,
            compute: false,
            mesh: false,
            pso,
            root,
            pso_unk,
            root_unk,
            stages: bound,
            name: format!("{shaders:?}"),
            slots: g.slots(),
            inputs,
            input_ranges,
            rects: rect_gs.is_some(),
            samples: g.samples.Count.max(1),
            sample_mask: g.sample_mask,
            quad_stage: has_quad_stage,
            card_name: std::sync::OnceLock::new(),
            shared_name: std::sync::OnceLock::new(),
            lab: None,
            lean: None,
            world: g.draws_world_colour(),
            coarse: std::sync::OnceLock::new(),
            no_rt_skip: false,
            no_rt_barrier: false,
            light: None,
            state: {
                let (d, r, b) = (&g.depth, &g.rasterizer, &g.blend.RenderTarget[0]);
                let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
                    format!(
                        "fail {} depth-fail {} pass {} func {}",
                        f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0
                    )
                };
                let bounds = if depth_bounds { " bounds true" } else { "" };
                format!(
                    "depth {} write {} func {}{bounds}; stencil {} read {:#x} write {:#x} front [{}] back [{}]; cull {} front-ccw {}; blend {} src {} dst {} op {} mask {:#x}",
                    d.DepthEnable.as_bool(),
                    d.DepthWriteMask.0,
                    d.DepthFunc.0,
                    d.StencilEnable.as_bool(),
                    d.StencilReadMask,
                    d.StencilWriteMask,
                    face(&d.FrontFace),
                    face(&d.BackFace),
                    r.CullMode.0,
                    r.FrontCounterClockwise.as_bool(),
                    b.BlendEnable.as_bool(),
                    b.SrcBlend.0,
                    b.DestBlend.0,
                    b.BlendOp.0,
                    b.RenderTargetWriteMask
                )
            },
        })
    }
}

fn cached_pso(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |bytes| D3D12_CACHED_PIPELINE_STATE {
        pCachedBlob: bytes.as_ptr().cast(),
        CachedBlobSizeInBytes: bytes.len(),
    })
}

fn with_cached<D>(
    desc: &D,
    cached: Option<&[u8]>,
    set: impl FnOnce(&mut D, D3D12_CACHED_PIPELINE_STATE),
) -> std::mem::ManuallyDrop<D> {
    let mut copy = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(desc) });
    set(&mut copy, cached_pso(cached));
    copy
}

#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    device: &ID3D12Device,
    stream: &mut S,
    name: &str,
    kind: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Cached<S> {
        stream: std::mem::ManuallyDrop<S>,
        cached: Sub<D3D12_CACHED_PIPELINE_STATE>,
    }
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(stream).cast(),
    };
    let cast;
    let device = match device2(device) {
        Some(device) => device,
        None => {
            cast = device.cast::<ID3D12Device2>()?;
            &cast
        }
    };
    super::blobs::pipeline(
        name,
        kind,
        |cached| match cached {
            None => unsafe { device.CreatePipelineState(&desc) },
            Some(_) => {
                let mut with = Cached {
                    stream: std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&*stream) }),
                    cached: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, cached_pso(cached)),
                };
                let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of::<Cached<S>>(),
                    pPipelineStateSubobjectStream: std::ptr::from_mut(&mut with).cast(),
                };
                unsafe { device.CreatePipelineState(&desc) }
            }
        },
    )
}

struct Device2(ID3D12Device2);

fn device2(device: &ID3D12Device) -> Option<&'static ID3D12Device2> {
    use windows::core::Interface;
    static DEVICE2: OnceLock<(usize, Option<Device2>)> = OnceLock::new();
    let raw = device.as_raw() as usize;
    let (saved, device2) = DEVICE2.get_or_init(|| (raw, device.cast::<ID3D12Device2>().ok().map(Device2)));
    if *saved == raw { device2.as_ref().map(|d| &d.0) } else { None }
}

fn graphics_depth_bounds_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC1,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        vs: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC1>,
        input: Sub<D3D12_INPUT_LAYOUT_DESC>,
        strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        flags: Sub<D3D12_PIPELINE_STATE_FLAGS>,
    }
    #[repr(C)]
    struct StreamGs {
        base: Stream,
        gs: Sub<D3D12_SHADER_BYTECODE>,
    }
    let targets = D3D12_RT_FORMAT_ARRAY {
        RTFormats: d.RTVFormats,
        NumRenderTargets: d.NumRenderTargets,
    };
    let base = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, d.VS),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, d.PS),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, d.BlendState),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, d.SampleMask),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, d.RasterizerState),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
        input: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, d.InputLayout),
        strip_cut: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, d.IBStripCutValue),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, d.PrimitiveTopologyType),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
        dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, d.DSVFormat),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, d.SampleDesc),
        flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, d.Flags),
    };
    if d.GS.pShaderBytecode.is_null() {
        let mut stream = base;
        stream_pipeline(device, &mut stream, name, "graphics")
    } else {
        let mut stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        };
        stream_pipeline(device, &mut stream, name, "graphics")
    }
}

fn mesh_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
    raster: D3D12_RASTERIZER_DESC,
    flags: D3D12_PIPELINE_STATE_FLAGS,
    sample_mask: u32,
    depth_bounds: bool,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream<D> {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        flags: Sub<D3D12_PIPELINE_STATE_FLAGS>,
    }
    let build = |depth: Sub<_>| {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
            depth,
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
            flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, flags),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    };
    if depth_bounds {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth1()),
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
            flags: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS, flags),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    } else {
        build(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth))
    }
}

pub(crate) fn mesh_of_our_own(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    mesh: &[u8],
    pixel: Option<&[u8]>,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let code = |c: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: c.as_ptr().cast(), BytecodeLength: c.len() };
    let raster = D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() };
    let mut targets = D3D12_RT_FORMAT_ARRAY::default();
    if pixel.is_some() {
        targets.NumRenderTargets = 2;
        targets.RTFormats[..2].fill(DXGI_FORMAT_R32G32B32A32_FLOAT);
    }
    let mut stream = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(mesh)),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, pixel.map(code).unwrap_or_default()),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, D3D12_DEPTH_STENCIL_DESC::default()),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE),
    };
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<Stream>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(&mut stream).cast(),
    };
    let guard = super::compiler_guard::Here::new();
    let made = unsafe { device.cast::<ID3D12Device2>()?.CreatePipelineState(&desc) };
    if guard.crashed() { Err(windows::core::Error::empty()) } else { made }
}

fn code_slice(t: Option<&Translated>) -> &[u8] {
    t.map_or(&[], |t| &t.host.dxil[..])
}

fn root_descriptor_flags(kind: D3D12_ROOT_PARAMETER_TYPE, slot: u8) -> D3D12_ROOT_DESCRIPTOR_FLAGS {
    match kind {
        D3D12_ROOT_PARAMETER_TYPE_SRV
            if matches!(slot, leila_shader::emit::SLOT_STRIDES | leila_shader::emit::SLOT_SHIFTS) =>
        {
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        }
        _ => D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootLayout {
    Off,
    Amd,
    All,
}

pub(crate) fn parse_root_layout(value: Option<&str>) -> RootLayout {
    let Some(raw) = value else {
        return RootLayout::Off;
    };
    let s = raw.trim();
    if s.is_empty() {
        return RootLayout::Off;
    }
    if s.eq_ignore_ascii_case("amd") {
        return RootLayout::Amd;
    }
    match s.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" | "all" => RootLayout::All,
        "0" | "off" | "false" | "no" => RootLayout::Off,
        _ => {
            tracing::warn!(value = ?raw, "LEILA_ROOT_LAYOUT: none of 0, 1, amd; off");
            RootLayout::Off
        }
    }
}

fn root_layout() -> RootLayout {
    static MODE: OnceLock<RootLayout> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("LEILA_ROOT_LAYOUT").ok();
        parse_root_layout(raw.as_deref())
    })
}

pub(crate) fn root_layout_applies(mode: RootLayout, is_amd: bool) -> bool {
    match mode {
        RootLayout::Off => false,
        RootLayout::Amd => is_amd,
        RootLayout::All => true,
    }
}

pub(crate) fn user_data_param(dwords: u32, visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: USER_DATA_SPACE,
                Num32BitValues: dwords,
            },
        },
        ShaderVisibility: visibility,
    }
}

pub(crate) fn hoist_user_data(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    stages: &[(u32, D3D12_SHADER_VISIBILITY)],
) -> Vec<Option<(u32, u32)>> {
    stages
        .iter()
        .map(|&(dwords, visibility)| {
            (dwords > 0).then(|| {
                let at = params.len() as u32;
                params.push(user_data_param(dwords, visibility));
                (at, dwords)
            })
        })
        .collect()
}

const ROOT_DWORD_BUDGET: u32 = 13;

pub(crate) fn root_cost(params: &[D3D12_ROOT_PARAMETER1]) -> (u32, u32) {
    let mut total = 0u32;
    let mut all = 0u32;
    let mut vs = 0u32;
    let mut ms = 0u32;
    let mut ps = 0u32;
    for p in params {
        let cost = unsafe {
            match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => p.Anonymous.Constants.Num32BitValues,
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
                _ => 2,
            }
        };
        total += cost;
        match p.ShaderVisibility {
            D3D12_SHADER_VISIBILITY_ALL => all += cost,
            D3D12_SHADER_VISIBILITY_VERTEX => vs += cost,
            D3D12_SHADER_VISIBILITY_MESH => ms += cost,
            D3D12_SHADER_VISIBILITY_PIXEL => ps += cost,
            _ => {}
        }
    }
    let most = all + vs.max(ms).max(ps);
    (total, most)
}

fn note_root_cost(params: &[D3D12_ROOT_PARAMETER1], vendor: &'static str) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PIPELINES: AtomicU64 = AtomicU64::new(0);
    static OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
    let n = PIPELINES.fetch_add(1, Ordering::Relaxed) + 1;
    let (total, most) = root_cost(params);
    if most > ROOT_DWORD_BUDGET {
        let over = OVER_BUDGET.fetch_add(1, Ordering::Relaxed) + 1;
        if over.is_power_of_two() {
            tracing::debug!(
                vendor,
                total_dwords = total,
                max_stage_dwords = most,
                budget = ROOT_DWORD_BUDGET,
                over_budget = over,
                pipelines = n,
                "root signature exceeds 13-dword user-data budget"
            );
        }
    }
}

pub(crate) fn denied_stages(visible: &[D3D12_SHADER_VISIBILITY]) -> D3D12_ROOT_SIGNATURE_FLAGS {
    let mut deny = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;
    for (stage, flag) in [
        (D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS),
        (D3D12_SHADER_VISIBILITY_MESH, D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS),
        (D3D12_SHADER_VISIBILITY_PIXEL, D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS),
    ] {
        if !visible.contains(&stage) {
            deny |= flag;
        }
    }
    deny
}

fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
    deny: D3D12_ROOT_SIGNATURE_FLAGS,
) -> windows::core::Result<(ID3D12RootSignature, Vec<u8>)> {
    let input = if compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
                    | deny,
            },
        },
    };
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("host root signature: not serialized: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok((cached_root(device, bytes)?, bytes.to_vec()))
    }
}

struct SharedRoot(ID3D12RootSignature);

fn cached_root(device: &ID3D12Device, bytes: &[u8]) -> windows::core::Result<ID3D12RootSignature> {
    use windows::core::Interface;
    type Roots = HashMap<usize, HashMap<Vec<u8>, SharedRoot>>;
    static ROOTS: LazyLock<RwLock<Roots>> = LazyLock::new(Default::default);
    let raw = device.as_raw() as usize;
    if let Some(root) = ROOTS.read().unwrap_or_else(|e| e.into_inner()).get(&raw).and_then(|roots| roots.get(bytes)) {
        return Ok(root.0.clone());
    }
    let made: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bytes)? };
    let mut roots = ROOTS.write().unwrap_or_else(|e| e.into_inner());
    let kept = roots.entry(raw).or_default().entry(bytes.to_vec()).or_insert(SharedRoot(made));
    Ok(kept.0.clone())
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn borrowed_code_names_blobs_as_copied_code_did() {
        let vs: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
        let ps: Vec<u8> = (0..777u32).map(|i| (i * 7 % 13) as u8).collect();
        let copied = |code: Option<&[u8]>| -> Vec<u8> {
            let desc = code.map_or(D3D12_SHADER_BYTECODE::default(), |c| D3D12_SHADER_BYTECODE {
                pShaderBytecode: c.as_ptr().cast(),
                BytecodeLength: c.len(),
            });
            if desc.pShaderBytecode.is_null() {
                return Vec::new();
            }
            unsafe { std::slice::from_raw_parts(desc.pShaderBytecode.cast::<u8>(), desc.BytecodeLength) }.to_vec()
        };
        let root = [9u8, 8, 7];
        let gs = [5u8; 33];
        for (kind, code, state) in [
            ("compute", vec![Some(&vs[..])], ""),
            ("graphics", vec![Some(&vs[..]), Some(&ps[..])], "state"),
            ("graphics", vec![Some(&vs[..]), None], "state"),
            ("mesh triangles", vec![Some(&ps[..]), Some(&vs[..])], "mesh state"),
        ] {
            let borrowed: Vec<&[u8]> = code.iter().map(|c| c.unwrap_or(&[])).collect();
            let copies: Vec<Vec<u8>> = code.iter().map(|&c| copied(c)).collect();
            let copies: Vec<&[u8]> = copies.iter().map(|c| &c[..]).collect();
            assert_eq!(
                super::super::blobs::name(kind, &root, &borrowed, state),
                super::super::blobs::name(kind, &root, &copies, state),
                "{kind}"
            );
            let mut with_gs = borrowed.clone();
            with_gs.push(&gs);
            let mut copies_gs = copies.clone();
            copies_gs.push(&gs);
            assert_eq!(
                super::super::blobs::name(kind, &root, &with_gs, state),
                super::super::blobs::name(kind, &root, &copies_gs, state),
            );
        }
        assert!(code_slice(None).is_empty());
    }

    fn serialized_root(constants: u32) -> Vec<u8> {
        let param = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: constants },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: &param, ..Default::default() },
            },
        };
        let mut blob: Option<ID3DBlob> = None;
        unsafe {
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).expect("serialized");
            let blob = blob.expect("blob");
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
        }
    }

    #[test]
    #[ignore = "requires a D3D12 hardware adapter and WARP"]
    fn root_signatures_and_device2_are_kept_per_device() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::core::Interface;
        let device = |adapter: Option<&windows::core::IUnknown>| {
            let mut device: Option<ID3D12Device> = None;
            unsafe { D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }.expect("device");
            device.expect("device")
        };
        let hardware = device(None);
        let warp: IDXGIAdapter = unsafe { CreateDXGIFactory1::<IDXGIFactory4>().expect("factory").EnumWarpAdapter() }
            .expect("WARP");
        let warp = device(Some(&warp.cast().expect("IUnknown")));
        let two_devices = hardware.as_raw() != warp.as_raw();
        if !two_devices {
            eprintln!("WARP gave the hardware device itself; the cross-device checks are skipped");
        }

        let (four, eight) = (serialized_root(4), serialized_root(8));
        let a = cached_root(&hardware, &four).expect("made");
        let b = cached_root(&hardware, &four).expect("kept");
        assert_eq!(a.as_raw(), b.as_raw(), "one root signature per device and bytes");
        assert_ne!(a.as_raw(), cached_root(&hardware, &eight).expect("made").as_raw());
        if two_devices {
            let w = cached_root(&warp, &four).expect("made on WARP");
            assert_ne!(a.as_raw(), w.as_raw(), "another device makes its own");
            assert_eq!(
                w.as_raw(),
                cached_root(&warp, &four).expect("kept").as_raw()
            );
        }
        assert!(cached_root(&hardware, b"not a root signature").is_err());
        assert!(cached_root(&hardware, b"not a root signature").is_err(), "a failure is not kept");

        let first = device2(&hardware).expect("ID3D12Device2");
        assert!(std::ptr::eq(first, device2(&hardware).expect("kept")));
        if two_devices {
            assert!(device2(&warp).is_none(), "another device asks afresh");
        }
    }
}

#[cfg(test)]
mod quad_mask_tests {
    use super::*;

    fn eligible() -> GraphicsState {
        let mut g = GraphicsState::default();
        g.depth.DepthEnable = true.into();
        g.depth_format = DXGI_FORMAT(20);
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(3);
        g.samples.Count = 1;
        g
    }

    #[test]
    fn takes_quad_mask_accepts_depth_tested_single_sample_triangles() {
        assert!(eligible().takes_quad_mask());
    }

    #[test]
    fn takes_quad_mask_rejects_each_other_case() {
        let mut g = eligible();
        g.depth.DepthEnable = false.into();
        assert!(!g.takes_quad_mask(), "depth test off");

        let mut g = eligible();
        g.depth_format = DXGI_FORMAT(40);
        assert!(!g.takes_quad_mask(), "other depth format");
        g.depth_format = DXGI_FORMAT(0);
        assert!(!g.takes_quad_mask(), "no depth format");

        for topology in [0, 1, 2, 4] {
            let mut g = eligible();
            g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(topology);
            assert!(!g.takes_quad_mask(), "topology type {topology}");
        }

        for count in [2, 4, 8] {
            let mut g = eligible();
            g.samples.Count = count;
            assert!(!g.takes_quad_mask(), "{count} samples");
        }
    }

    #[test]
    fn the_default_state_does_not_take_the_quad_mask() {
        assert!(!GraphicsState::default().takes_quad_mask());
    }
}

#[cfg(test)]
mod replacement_fallback_tests {
    use super::*;
    use leila_shader::{HwStage, emit::{HostShader, UserData}};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::core::s;

    fn host_shader(stage: HwStage, dxil: Vec<u8>, user_data_count: u32) -> HostShader {
        HostShader {
            stage,
            dxil,
            user_data: (0..user_data_count)
                .map(|i| UserData {
                    index: i,
                    root: leila_shader::RootType::Table,
                    slot: 0,
                    dword: i,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    #[test]
    fn direct_tables_are_independent_and_stage_visible() {
        let mut params = Vec::new();
        let mut ranges = Vec::new();
        for i in 0..64 {
            let visibility = if i < 32 { D3D12_SHADER_VISIBILITY_VERTEX } else { D3D12_SHADER_VISIBILITY_PIXEL };
            assert_eq!(view_table(&mut params, &mut ranges, visibility, 64 + i % 32, i % 2 != 0), u32::from(i));
        }
        for (i, p) in params.iter().enumerate() {
            assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE);
            assert_eq!(p.ShaderVisibility, if i < 32 { D3D12_SHADER_VISIBILITY_VERTEX } else { D3D12_SHADER_VISIBILITY_PIXEL });
            let table = unsafe { p.Anonymous.DescriptorTable };
            assert_eq!(table.NumDescriptorRanges, 1);
            assert_eq!(table.pDescriptorRanges, &*ranges[i] as *const _);
            let r = &ranges[i];
            assert_eq!(r.NumDescriptors, 1);
            assert_eq!(r.RegisterSpace, ROOT_CBV_SPACE);
            assert_eq!(r.BaseShaderRegister, 64 + i as u32 % 32);
            assert_eq!(r.OffsetInDescriptorsFromTableStart, 0);
            assert_eq!(r.RangeType, if i % 2 == 0 { D3D12_DESCRIPTOR_RANGE_TYPE_SRV } else { D3D12_DESCRIPTOR_RANGE_TYPE_UAV });
        }
    }

    #[test]
    fn direct_miss_uses_prebuilt_pso_for_one_draw() {
        let (raw, tries) = (OnceLock::new(), Default::default());
        assert_eq!(select_table_pso(true, true, &raw, &tries, || panic!("late build")), Err(()));
        raw.set(7).unwrap();
        for miss in [false, true, false] {
            assert_eq!(select_table_pso(miss, true, &raw, &tries, || panic!("late build")), Ok(miss.then_some(&7)));
        }
    }

    #[test]
    fn lazy_direct_fallback_is_built_once_on_first_miss() {
        let (raw, tries) = (OnceLock::new(), Default::default());
        let built = std::cell::Cell::new(0);
        let build = || { built.set(built.get() + 1); Ok(7) };
        assert_eq!(select_table_pso(false, false, &raw, &tries, build), Ok(None));
        assert_eq!(built.get(), 0);
        for _ in 0..3 {
            assert_eq!(select_table_pso(true, false, &raw, &tries, build), Ok(Some(&7)));
        }
        assert_eq!(built.get(), 1);
    }

    #[test]
    fn fixed_sources_follow_host_parameters_across_register_classes() {
        let mut host = host_shader(HwStage::Cs, vec![], 3);
        for (u, kind) in host.user_data.iter_mut().zip([0x140, 0x181, 0x192]) {
            u.root = leila_shader::RootType::Other(kind);
            u.slot = 7;
        }
        let bindings = [(160, 3), (146, 5), (225, 4), (161, 6)];
        let sources = super::fixed_sources("", &host, bindings.iter());
        assert_eq!(&sources[3..], &[Some((7, 0)), Some((7, 1)), Some((7, 2)), None]);
    }

    fn translated(stage: HwStage, dxil: Vec<u8>, user_data_count: u32, replaced: bool) -> Translated {
        Translated {
            host: host_shader(stage, dxil, user_data_count),
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            threads: None,
            depth_first: false,
            replaced,
            plan: OnceLock::new(),
            plan_together: OnceLock::new(),
        }
    }

    #[test]
    fn quad_mask_without_pixel_uses_fallback_vertex_translation() {
        let replaced_dxil = vec![1, 2, 3];
        let fallback_dxil = vec![4, 5, 6];
        let vertex = Shader::for_test(
            "vertex",
            "0000000000000001",
            translated(HwStage::Vs, replaced_dxil.clone(), 0, true),
            Some(translated(HwStage::Vs, fallback_dxil.clone(), 0, false)),
        );
        assert_eq!(
            super::super::quad_mask_source(&vertex, false).unwrap().host.dxil,
            replaced_dxil
        );
        assert_eq!(
            super::super::quad_mask_source(&vertex, true).unwrap().host.dxil,
            fallback_dxil
        );
    }

    #[test]
    fn stages_that_need_host_ray_tracing_are_recognized() {
        let mut h = host_shader(HwStage::Cs, Vec::new(), 0);
        assert!(!stage_uses_host_rt(&h, "0000000000000001"), "no special root");
        h.root_srvs = vec![leila_shader::emit::sites::SLOT_RTAS];
        assert!(stage_uses_host_rt(&h, "0000000000000001"), "structure SRV");
        h.root_srvs.clear();
        h.root_uavs = vec![crate::rt::SLOT_POOL];
        assert!(stage_uses_host_rt(&h, "0000000000000001"), "positions pool");
        h.root_uavs = vec![crate::rt::SLOT_INSTANCES];
        assert!(stage_uses_host_rt(&h, "0000000000000001"), "instance array");
        h.root_uavs = vec![leila_shader::emit::sites::SLOT_RT_COUNTS];
        assert!(stage_uses_host_rt(&h, "0000000000000001"), "counters");
        h.root_uavs = vec![10];
        assert!(!stage_uses_host_rt(&h, "0000000000000001"), "unrelated root UAV");
        assert!(!stage_uses_host_rt(&h, "not-a-hash"), "invalid hash is not a heap replacement");
    }

    #[test]
    fn skipping_rt_pipelines_needs_both_the_switch_and_a_host_without_ray_queries() {
        for switch in [false, true] {
            for host_rt in [None, Some(false), Some(true)] {
                for uses in [false, true] {
                    let want = switch && host_rt == Some(false) && uses;
                    let mut asked = false;
                    let got = skip_stage_without_host_rt(switch, host_rt, || {
                        asked = true;
                        uses
                    });
                    assert_eq!(got, want, "switch {switch}, host {host_rt:?}, uses {uses}");
                    assert_eq!(
                        asked,
                        switch && host_rt == Some(false),
                        "the stage's roots are looked at only under the switch on a host without ray queries"
                    );
                }
            }
        }
    }

    #[test]
    fn refused_replacement_falls_back_to_translated_stage_on_healthy_device() {
        let mut device: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let device = device.expect("device");
        let vs_code = crate::host::compile(
            "struct Out { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
             Out main(uint id : SV_VertexID) {
                 Out o; o.pos = float4(0, 0, 0, 1); o.uv = float2(0, 0); return o;
             }",
            s!("main"),
            s!("vs_5_1"),
        )
        .expect("vs");
        let ps_original = crate::host::compile(
            "float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD0) : SV_Target {
                 return float4(uv, 0, 1);
             }",
            s!("main"),
            s!("ps_5_1"),
        )
        .expect("ps_original");
        let ps_mismatched = crate::host::compile(
            "float4 main(float4 pos : SV_Position, float2 uv : TEXCOORD1) : SV_Target {
                 return float4(uv, 0, 1);
             }",
            s!("main"),
            s!("ps_5_1"),
        )
        .expect("ps_mismatched");

        let vs = Shader::for_test("vertex", "0000000000000001", translated(HwStage::Vs, vs_code.clone(), 0, false), None);
        let ps = Shader::for_test(
            "pixel",
            "0000000000000002",
            translated(HwStage::Ps, ps_mismatched.clone(), 0, true),
            Some(translated(HwStage::Ps, ps_original.clone(), 1, false)),
        );

        let mut g = GraphicsState::default();
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        g.depth.DepthEnable = false.into();
        g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;

        let fallback_pso = HostPipeline::make_on(
            &device,
            false,
            true,
            false,
            false,
            || {},
            &[vs.clone(), ps.clone()],
            Some(&g),
            false,
        )
        .expect("healthy device should fall back to translated PS after replacement is refused");
        let fallback_blob = super::super::blobs::take_last_name().expect("fallback blob name");

        assert!(!fallback_pso.stages[1].translated().replaced);
        assert_eq!(fallback_pso.stages[1].translated().host.dxil, ps_original);
        assert_eq!(fallback_pso.stages[1].user_data, Some((0, 4)));
        assert!(!fallback_pso.stages[1].heap_structures);
        let cached_fallback = ps.translate_unreplaced(false).expect("fallback translation cached on Shader");
        assert!(std::ptr::eq(fallback_pso.stages[1].translated(), cached_fallback));

        let original_sample_mask = g.sample_mask;
        g.sample_mask ^= 1;
        let repeated_pso = HostPipeline::make_on(
            &device,
            false,
            true,
            false,
            false,
            || {},
            &[vs.clone(), ps.clone()],
            Some(&g),
            false,
        )
        .expect("second PSO should reuse the cached fallback translation");
        assert!(std::ptr::eq(cached_fallback, repeated_pso.stages[1].translated()));
        g.sample_mask = original_sample_mask;

        let direct_ps = Shader::for_test(
            "pixel",
            "0000000000000002",
            translated(HwStage::Ps, ps_original.clone(), 1, false),
            None,
        );
        let _direct_pso = HostPipeline::make_on(
            &device,
            false,
            true,
            false,
            false,
            || {},
            &[vs, direct_ps],
            Some(&g),
            false,
        )
        .expect("direct unreplaced PS builds");
        let direct_blob = super::super::blobs::take_last_name().expect("direct blob name");
        assert_eq!(fallback_blob, direct_blob, "fallback must use the translated stage's blob identity");

        let unreplaced_ps = Shader::for_test(
            "pixel",
            "0000000000000003",
            translated(HwStage::Ps, ps_mismatched, 0, false),
            None,
        );
        let refused = HostPipeline::make_on(
            &device,
            false,
            true,
            false,
            false,
            || {},
            &[
                Shader::for_test("vertex", "0000000000000001", translated(HwStage::Vs, vs_code, 0, false), None),
                unreplaced_ps.clone(),
            ],
            Some(&g),
            false,
        );
        assert!(refused.is_none());
        assert!(unreplaced_ps.unreplaced.get().is_none(), "unreplaced mismatch must not attempt a fallback translation");
        assert!(!should_retry_without_replacement(false, true));
        assert!(!should_retry_without_replacement(true, false));
        assert!(should_retry_without_replacement(true, true));
    }
}

#[cfg(test)]
mod input_layout_tests {
    use super::{Input, input_layout};

    #[test]
    fn groups_per_vertex_inputs_by_slot_and_preserves_order() {
        let (inputs, ranges) = input_layout(vec![
            Input { slot: 2, offset: 20, format: 1, per_instance: false },
            Input { slot: 0, offset: 0, format: 1, per_instance: false },
            Input { slot: 1, offset: 8, format: 1, per_instance: true },
            Input { slot: 2, offset: 24, format: 1, per_instance: false },
            Input { slot: 1, offset: 12, format: 1, per_instance: false },
        ]);
        assert_eq!(ranges[0], (0, 1));
        assert_eq!(ranges[1], (1, 2));
        assert_eq!(ranges[2], (2, 4));
        assert_eq!(ranges[3], (4, 4));
        let slot_two = usize::from(ranges[2].0);
        assert_eq!(inputs[slot_two].offset, 20);
        assert_eq!(inputs[slot_two + 1].offset, 24);
    }
}

#[cfg(test)]
mod no_rt_tests {
    use super::{barrier_without_inline_rt, skip_without_inline_rt};

    #[test]
    fn dead_ray_tracing_passes_are_skipped_only_without_inline_rt() {
        for hash in ["14264103296aa43a", "715da27a0501263f", "17829ac71aab4e8d", "afeea48bbb9913ad"] {
            assert!(skip_without_inline_rt(hash, false), "{hash}");
            assert!(!skip_without_inline_rt(hash, true), "{hash}");
        }
        assert!(!skip_without_inline_rt("bad01f53f53248e5", false));
        assert!(!skip_without_inline_rt("0000000000000000", false));
        assert!(barrier_without_inline_rt("bad01f53f53248e5", false));
        assert!(!barrier_without_inline_rt("bad01f53f53248e5", true));
        assert!(!barrier_without_inline_rt("17829ac71aab4e8d", false));
    }
}

#[cfg(test)]
mod describe_tests {
    use super::*;
    use leila_shader::HwStage;
    use leila_shader::emit::{HostShader, UserData};

    fn host_shader(stage: HwStage, dxil: Vec<u8>, user_data_count: u32) -> HostShader {
        HostShader {
            stage,
            dxil,
            user_data: (0..user_data_count)
                .map(|i| UserData {
                    index: i,
                    root: leila_shader::RootType::Table,
                    slot: 0,
                    dword: i,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    fn translated_test() -> Translated {
        Translated {
            host: host_shader(HwStage::Ps, Vec::new(), 0),
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            threads: None,
            depth_first: false,
            replaced: false,
            plan: OnceLock::new(),
            plan_together: OnceLock::new(),
        }
    }

    #[test]
    fn describe_is_cached_and_matches_legacy_format() {
        let mut state = GraphicsState::default();
        assert_eq!(state.describe(), state.describe_legacy());
        assert_eq!(state.describe().as_ptr(), state.describe().as_ptr());

        let mut mask_sub = [0u8; 8];
        mask_sub[..4].copy_from_slice(&9u32.to_le_bytes());
        mask_sub[4..8].copy_from_slice(&0x55aa_u32.to_le_bytes());
        assert!(unsafe { state.read(9, mask_sub.as_ptr()) });
        let after_mask = state.describe().to_owned();
        assert_ne!(after_mask, GraphicsState::default().describe());
        assert_eq!(after_mask, state.describe_legacy());

        state.set_input_layout(
            vec![CString::new("POSITION").unwrap()],
            [[0, 118, 0, 0, 0, 0]],
        );
        let after_inputs = state.describe().to_owned();
        assert_ne!(after_inputs, after_mask);
        assert_eq!(after_inputs, state.describe_legacy());
        assert_eq!(state.describe().as_ptr(), state.describe().as_ptr());
    }

    #[test]
    fn read_unknown_kind_after_mutation_invalidates_describe() {
        let mut state = GraphicsState::default();
        let initial = state.describe().to_owned();
        let mut sample_sub = [0u8; 12];
        sample_sub[..4].copy_from_slice(&17u32.to_le_bytes());
        sample_sub[4..12].copy_from_slice(&[4, 0, 0, 0, 1, 0, 0, 0]);
        assert!(unsafe { state.read(17, sample_sub.as_ptr()) });
        assert!(!unsafe { state.read(999, sample_sub.as_ptr()) });
        let after_unknown = state.describe().to_owned();
        assert_ne!(after_unknown, initial);
        assert_eq!(after_unknown, state.describe_legacy());
    }

    #[test]
    fn translated_plan_is_cached_and_shared_via_arc() {
        let translated = translated_test();
        let expected = Plan::of(&translated);
        let first = translated.plan();
        let second = translated.plan();
        assert!(Arc::ptr_eq(&first, &second));
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..4).map(|_| s.spawn(|| translated.plan())).collect();
            for handle in handles {
                let shared = handle.join().unwrap();
                assert!(Arc::ptr_eq(&first, &shared));
            }
        });
        assert_eq!(first.lists, expected.lists);
        assert_eq!(first.memory, expected.memory);
        assert_eq!(first.structures, expected.structures);
        assert_eq!(first.biased, expected.biased);
        assert_eq!(first.structure_user, expected.structure_user);
        assert_eq!(first.table_used, expected.table_used);
        assert_eq!(first.tables.len(), expected.tables.len());
        for (got, exp) in first.tables.iter().zip(&expected.tables) {
            assert_eq!(got.slot, exp.slot);
            assert_eq!(got.used, exp.used);
            assert_eq!(got.named, exp.named);
            assert_eq!(got.named_bits, exp.named_bits);
            assert_eq!(got.indexed, exp.indexed);
            assert_eq!(got.halves, exp.halves);
            assert_eq!(got.half_dwords, exp.half_dwords);
            assert_eq!(got.slot_bits, exp.slot_bits);
            assert_eq!(got.every_slot, exp.every_slot);
            #[cfg(feature = "diagnostics")]
            assert_eq!(got.constant_reads, exp.constant_reads);
        }
    }

    #[test]
    #[ignore = "a bench"]
    fn bench_of_plans() {
        const PLANS: usize = 40_009;
        let programs: Vec<Translated> = (0..PLANS as u32).map(|i| program(8 + i % 24, 6 + i % 10)).collect();
        let mut other = Vec::new();
        let loose: Vec<Plan> = programs.iter().map(|t| { other.push(vec![0u8; 3000]); Plan::of(t) }).collect();
        let close: Vec<Plan> = programs.iter().map(|t| { other.push(vec![0u8; 3000]); Plan::together(t) }).collect();
        for (name, plans) in [("a block each", &loose), ("together", &close)] {
            let mut lines = 0;
            for (plan, t) in plans.iter().zip(&programs) {
                let mut seen = std::collections::HashSet::new();
                let mut touch = |at: usize, bytes: usize| if bytes > 0 { seen.extend(at / 64..=(at + bytes - 1) / 64) };
                read(plan, t, &mut touch);
                lines += seen.len();
            }
            let (mut at, mut sum) = (1usize, 0usize);
            let start = std::time::Instant::now();
            for _ in 0..PLANS * 4 {
                at = (at + 14_983) % PLANS;
                read(&plans[at], &programs[at], &mut |from, bytes| {
                    for k in (0..bytes).step_by(8) {
                        sum = sum.wrapping_add(usize::from(unsafe { *((from + k) as *const u8) }));
                    }
                });
            }
            let ns = start.elapsed().as_nanos() as f64 / (PLANS * 4) as f64;
            println!("{name}: {:.1} lines, {ns:.0} ns a plan ({sum})", lines as f64 / PLANS as f64);
        }
        println!("a plan {} bytes, a table of it {}", size_of::<Plan>(), size_of::<TablePlan>());
    }

    fn read(plan: &Plan, t: &Translated, touch: &mut impl FnMut(usize, usize)) {
        fn list<T>(list: &[T], touch: &mut impl FnMut(usize, usize)) {
            touch(list.as_ptr() as usize, size_of_val(list));
        }
        touch(std::ptr::from_ref(plan) as usize, size_of::<Plan>());
        list(&plan.tables, touch);
        for table in &plan.tables {
            list(&table.named_bits, touch);
            list(&table.slot_bits, touch);
            list(&table.halves, touch);
            list(&table.half_dwords, touch);
        }
        list(plan.users.as_deref().unwrap_or(&t.host.user_data), touch);
    }

    fn program(users: u32, entries: u32) -> Translated {
        use leila_shader::{ResourceType, RootType, UsedResource};
        let mut t = translated_test();
        t.host.user_data = (0..users).map(|i| UserData { index: i, root: RootType::Table, slot: (i % 3) as u8, dword: i }).collect();
        t.host.slot_views = vec![(1, 3)];
        t.used = (0..entries)
            .map(|k| UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: k * 8,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot: (k % 3) as u8,
            })
            .collect();
        t
    }

    #[test]
    fn a_plan_in_one_block_says_the_same() {
        use leila_shader::{ResourceType, RootType, UsedResource};
        let mut t = translated_test();
        t.host.user_data = (0..7)
            .map(|i| UserData { index: i, root: if i % 3 == 0 { RootType::Table } else { RootType::Constants }, slot: (i % 5) as u8, dword: i })
            .collect();
        t.host.half_views = vec![(1, 40), (1, 8), (3, 16)];
        t.host.slot_views = vec![(1, 70), (3, leila_shader::emit::EVERY_ENTRY)];
        t.used = [(1, 0), (1, 5), (1, 70), (3, 2), (4, 1)]
            .iter()
            .map(|&(slot, entry)| UsedResource {
                kind: if entry == 5 { ResourceType::Cbv } else { ResourceType::Srv },
                root: RootType::Table,
                table_offset_dwords: entry * 8,
                lower_bound: 0,
                stride: 0,
                dwords: 8,
                user_data: 0,
                slot,
            })
            .collect();
        let (loose, close) = (Plan::of(&t), Plan::together(&t));
        assert!(loose.users.is_none() && loose.tables.len() >= 3);
        assert_eq!(close.users.as_deref(), Some(&t.host.user_data[..]));
        assert_eq!(close.table_used, loose.table_used);
        assert_eq!(close.direct.len(), loose.direct.len());
        assert_eq!((close.cbvs, close.lists, close.memory, close.structures), (loose.cbvs, loose.lists, loose.memory, loose.structures));
        assert_eq!((close.biased, close.structure_user), (loose.biased, loose.structure_user));
        assert_eq!(close.tables.len(), loose.tables.len());
        for (a, b) in close.tables.iter().zip(&loose.tables) {
            assert_eq!((a.slot, a.every_slot), (b.slot, b.every_slot));
            assert_eq!((a.used, a.named, a.named_bits), (b.used, b.named, b.named_bits));
            assert_eq!((a.indexed, a.halves, a.half_dwords, a.slot_bits), (b.indexed, b.halves, b.half_dwords, b.slot_bits));
        }
        let from = close.tables.as_ptr() as usize;
        assert_eq!(from % 64, 0);
        assert!((close.table_used.as_ptr() as usize - from) < 2048);
    }
}

#[cfg(test)]
mod host_blend_intel_tests {
    use super::*;

    const ALL: u8 = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;

    fn target(t: &D3D12_RENDER_TARGET_BLEND_DESC) -> (bool, bool, [i32; 7], u8) {
        (
            t.BlendEnable.as_bool(),
            t.LogicOpEnable.as_bool(),
            [
                t.SrcBlend.0,
                t.DestBlend.0,
                t.BlendOp.0,
                t.SrcBlendAlpha.0,
                t.DestBlendAlpha.0,
                t.BlendOpAlpha.0,
                t.LogicOp.0,
            ],
            t.RenderTargetWriteMask,
        )
    }

    fn same(a: &D3D12_BLEND_DESC, b: &D3D12_BLEND_DESC) -> bool {
        a.AlphaToCoverageEnable.as_bool() == b.AlphaToCoverageEnable.as_bool()
            && a.IndependentBlendEnable.as_bool() == b.IndependentBlendEnable.as_bool()
            && (0..8).all(|i| target(&a.RenderTarget[i]) == target(&b.RenderTarget[i]))
    }

    fn targets(formats: &[DXGI_FORMAT]) -> D3D12_RT_FORMAT_ARRAY {
        let mut t = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: formats.len() as u32, ..Default::default() };
        t.RTFormats[..formats.len()].copy_from_slice(formats);
        t
    }

    fn is_noop(t: &D3D12_RENDER_TARGET_BLEND_DESC) -> bool {
        t.BlendEnable.as_bool()
            && !t.LogicOpEnable.as_bool()
            && t.SrcBlend == D3D12_BLEND_ZERO
            && t.DestBlend == D3D12_BLEND_ONE
            && t.BlendOp == D3D12_BLEND_OP_ADD
            && t.SrcBlendAlpha == D3D12_BLEND_ZERO
            && t.DestBlendAlpha == D3D12_BLEND_ONE
            && t.BlendOpAlpha == D3D12_BLEND_OP_ADD
            && t.RenderTargetWriteMask == ALL
    }

    #[test]
    fn intel_zero_write_mask_uses_noop_blend() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.IndependentBlendEnable = true.into();
        blend.RenderTarget[0].RenderTargetWriteMask = 0;
        blend.RenderTarget[1].RenderTargetWriteMask = ALL;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM]);

        let intel = host_blend_for(&blend, &t, true);
        assert!(is_noop(&intel.RenderTarget[0]));
        assert_eq!(target(&intel.RenderTarget[1]), target(&blend.RenderTarget[1]));
        assert!(intel.IndependentBlendEnable.as_bool());
        assert!(same(&host_blend_for(&blend, &t, false), &blend));
    }

    #[test]
    fn intel_shared_description_is_split_per_target() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R11G11B10_FLOAT]);

        let intel = host_blend_for(&blend, &t, true);
        assert!(intel.IndependentBlendEnable.as_bool());
        assert!(is_noop(&intel.RenderTarget[0]));
        assert!(is_noop(&intel.RenderTarget[2]));
        assert_eq!(intel.RenderTarget[1].RenderTargetWriteMask, 0);
        assert!(!intel.RenderTarget[1].BlendEnable.as_bool());
        for i in 3..8 {
            assert_eq!(target(&intel.RenderTarget[i]), target(&blend.RenderTarget[0]), "target {i}");
        }
        assert!(same(&host_blend_for(&blend, &t, false), &blend));
    }

    #[test]
    fn intel_without_a_masked_target_is_as_any_host() {
        let mut written = D3D12_BLEND_DESC::default();
        written.RenderTarget[0].RenderTargetWriteMask = ALL;
        written.RenderTarget[0].BlendEnable = true.into();
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT]);
        assert!(same(&host_blend_for(&written, &t, true), &written));
        assert!(same(&host_blend_for(&written, &t, false), &written));

        let mut masked = D3D12_BLEND_DESC::default();
        masked.IndependentBlendEnable = true.into();
        masked.RenderTarget[0].RenderTargetWriteMask = ALL;
        masked.RenderTarget[1].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8_UINT]);
        assert!(same(&host_blend_for(&masked, &t, true), &masked));

        let mut beyond = D3D12_BLEND_DESC::default();
        beyond.IndependentBlendEnable = true.into();
        beyond.RenderTarget[0].RenderTargetWriteMask = ALL;
        beyond.RenderTarget[1].RenderTargetWriteMask = 0;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]);
        assert!(same(&host_blend_for(&beyond, &t, true), &beyond));

        let none = D3D12_BLEND_DESC::default();
        assert!(same(&host_blend_for(&none, &targets(&[]), true), &none));
    }

    #[test]
    fn integer_targets_lose_blending_on_every_host_and_only_battlemage_gets_noop() {
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].BlendEnable = true.into();
        blend.RenderTarget[0].SrcBlend = D3D12_BLEND_SRC_ALPHA;
        blend.RenderTarget[0].DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
        blend.RenderTarget[0].RenderTargetWriteMask = ALL;
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8_UINT]);
        for intel in [false, true] {
            let host = host_blend_for(&blend, &t, intel);
            assert!(host.IndependentBlendEnable.as_bool(), "intel={intel}");
            assert_eq!(target(&host.RenderTarget[0]), target(&blend.RenderTarget[0]), "intel={intel}");
            assert!(!host.RenderTarget[1].BlendEnable.as_bool(), "intel={intel}");
            assert_eq!(host.RenderTarget[1].RenderTargetWriteMask, ALL, "intel={intel}");
        }
        assert!(!intel_blend_noop_for(true, false, false), "switch off");
        assert!(intel_blend_noop_for(true, false, true), "Battlemage with switch");
        assert!(!intel_blend_noop_for(true, true, true), "Alchemist/Xe-LPG stays off");
        assert!(!intel_blend_noop_for(false, false, true), "other vendors stay off");
    }
}
