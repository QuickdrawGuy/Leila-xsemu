use std::ffi::{CStr, CString};
use std::sync::Arc;

use leila_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE, USER_VIEW_BIAS, UserData};
use leila_shader::RootType;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::{Shader, Translated};
use crate::host::host;

pub(crate) struct GraphicsState {
    pub(super) blend: D3D12_BLEND_DESC,
    pub(super) sample_mask: u32,
    pub(super) rasterizer: D3D12_RASTERIZER_DESC,
    pub(super) depth: D3D12_DEPTH_STENCIL_DESC,
    pub(super) depth_bounds: bool,
    pub(super) inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    pub(super) names: Vec<CString>,
    pub(super) strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    pub(super) depth_format: DXGI_FORMAT,
    pub(super) samples: DXGI_SAMPLE_DESC,
}

impl Clone for GraphicsState {
    fn clone(&self) -> Self {
        let names = self.names.clone();
        let inputs = self
            .inputs
            .iter()
            .zip(&names)
            .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                ..*e
            })
            .collect();
        GraphicsState {
            blend: self.blend,
            sample_mask: self.sample_mask,
            rasterizer: self.rasterizer,
            depth: self.depth,
            depth_bounds: self.depth_bounds,
            inputs,
            names,
            strip_cut: self.strip_cut,
            topology: self.topology,
            targets: self.targets,
            depth_format: self.depth_format,
            samples: self.samples,
        }
    }
}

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
        }
    }
}

fn integer_format(f: DXGI_FORMAT) -> bool {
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

fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |i: usize| {
        blend.RenderTarget[if per_target { i } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..count).any(|i| integer_format(targets.RTFormats[i]) && blends(i)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for i in 0..count {
        if integer_format(targets.RTFormats[i]) {
            host.RenderTarget[i].BlendEnable = false.into();
        }
    }
    host
}

impl GraphicsState {
    pub(crate) fn skinned(&self) -> bool {
        self.names.iter().any(|n| {
            let n = n.to_bytes();
            n.eq_ignore_ascii_case(b"BLENDINDICES") || n.eq_ignore_ascii_case(b"BLENDWEIGHT")
        })
    }

    pub(crate) fn screen_pass(&self) -> bool {
        self.inputs.is_empty()
            && (self.depth_format == DXGI_FORMAT_UNKNOWN
                || !self.depth.DepthEnable.as_bool() && !self.depth.StencilEnable.as_bool())
            && self.targets.NumRenderTargets > 0
            && self.topology == D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
    }

    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) {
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
                        return;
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
                    let count =
                        (self.targets.NumRenderTargets as usize).min(self.targets.RTFormats.len());
                    self.targets.NumRenderTargets = count as u32;
                    for f in &mut self.targets.RTFormats[..count] {
                        f.0 = crate::resource::target_format(crate::resource::pc_format(
                            f.0 as u32,
                        )) as i32;
                    }
                    self.targets.RTFormats[count..].fill(DXGI_FORMAT_UNKNOWN);
                }
                16 => {
                    let f = data.cast::<u32>().read_unaligned();
                    self.depth_format = DXGI_FORMAT(crate::resource::pc_format(f) as i32);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => {}
            }
        }
    }

    pub(super) fn apply_stream_defaults(&mut self, has_depth_stencil: bool) {
        if !has_depth_stencil && self.depth_format == DXGI_FORMAT_UNKNOWN {
            self.depth.DepthEnable = false.into();
        }
    }

    pub(crate) fn describe(&self) -> String {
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
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                        .checked_next_multiple_of(bytes.clamp(1, 4))
                        .unwrap_or(u32::MAX)
                } else {
                    e.AlignedByteOffset
                };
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

const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

pub(crate) fn bounded_root_srvs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LEILA_ROOT_SRV_DIRECT").is_none())
}

#[derive(Clone, Copy)]
pub(crate) struct RootViewBinding {
    pub(crate) slot: u8,
    pub(crate) param: u32,
    pub(crate) biased: bool,
}

impl RootViewBinding {
    fn new(slot: u8, param: u32, kind: D3D12_ROOT_PARAMETER_TYPE, words: &[UserData]) -> Self {
        let biased = kind == D3D12_ROOT_PARAMETER_TYPE_SRV
            && words.iter().any(|word| word.slot == slot && word.root == RootType::Other(USER_VIEW_BIAS));
        Self { slot, param, biased }
    }
}

pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    pub(crate) user_data: Option<(u32, u32)>,
    pub(crate) root_cbvs: Vec<RootViewBinding>,
    pub(crate) root_srvs: Vec<RootViewBinding>,
    pub(crate) root_uavs: Vec<RootViewBinding>,
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        self.shader
            .translated()
            .expect("host pipelines are made from translated shaders")
    }
}

pub(crate) struct HostPipeline {
    pub(crate) compute: bool,
    pub(crate) mesh: bool,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    pub(crate) stages: Vec<Stage>,
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    pub(crate) rects: bool,
    pub(crate) name: String,
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) state: String,
}

fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "no host pipeline: {reason} (logged once)");
    }
    None
}

impl HostPipeline {
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>) -> Option<HostPipeline> {
        Self::build(shaders, g, None)
    }

    pub(super) fn build(
        shaders: &[Arc<Shader>],
        g: Option<&GraphicsState>,
        mut driver_oom: Option<&mut bool>,
    ) -> Option<HostPipeline> {
        super::library::label(format!("{shaders:?}"));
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
        let stages = if let Some(cs) = compute {
            vec![(cs, D3D12_SHADER_VISIBILITY_ALL)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH),
                (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX),
                (None, None) => return refuse("no vertex or mesh shader", shaders),
            };
            let mut stages = vec![first];
            stages.extend(find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL)));
            stages
        };
        if mesh.is_some() && !host()?.mesh_shaders() {
            return refuse("the host GPU has no mesh shaders (or no shader model 6.6)", shaders);
        }
        for (s, _) in &stages {
            s.translated()?;
        }
        let host = host()?;

        let aniso_point_mip_supported = crate::sampler::aniso_point_mip(&host.device);

        let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
        let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
        let mut samplers = Vec::new();
        let mut bound = Vec::new();
        for &(shader, visibility) in &stages {
            let t = &shader.translated()?.host;
            let mut stage = Stage {
                shader: shader.clone(),
                user_data: None,
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
            };
            let dwords = t.user_data_dwords();
            if dwords > 0 {
                stage.user_data = Some((params.len() as u32, dwords));
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: USER_DATA_SPACE,
                            Num32BitValues: dwords,
                        },
                    },
                    ShaderVisibility: visibility,
                });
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
                    out.push(RootViewBinding::new(
                        slot, params.len() as u32, kind, &t.user_data,
                    ));
                    let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                    let ours = if uav {
                        slot == leila_shader::emit::SLOT_FAULTS || slot == leila_shader::emit::SLOT_SAMPLED
                            || slot == leila_shader::emit::SLOT_MEET
                            || slot == leila_shader::emit::SLOT_PAIR_MISSES
                    } else {
                        slot == leila_shader::emit::SLOT_STRIDES
                            || slot == leila_shader::emit::SLOT_TABLE_STRIDES
                            || slot == leila_shader::emit::SLOT_VIEW_ADDRESSES
                            || slot == leila_shader::emit::SLOT_MEMORY
                            || (leila_shader::emit::SLOT_TLAS_BASE..=leila_shader::emit::SLOT_TLAS_MAX)
                                .contains(&slot)
                    };
                    if (uav || kind == D3D12_ROOT_PARAMETER_TYPE_SRV) && !ours && bounded_root_srvs() {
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
                        let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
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
                        continue;
                    }
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(slot),
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                }
            }
            super::samplers::know(&t.static_samplers);
            for (n, s) in t.static_samplers.iter().enumerate() {
                samplers.push(D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(s.filter_for_host(aniso_point_mip_supported) as i32),
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                    MipLODBias: s.mip_lod_bias_for_host(),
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
            bound.push(stage);
        }
        let (root, root_blob) = match root_signature(&host.device, &params, &samplers, compute.is_some()) {
            Ok(root) => root,
            Err(e) => {
                let dxils: Vec<&[u8]> = stages.iter().filter_map(|(s, _)| s.translated()).map(|t| t.host.dxil.as_slice()).collect();
                super::refused::failed("root signature", shaders, &e, &dxils, driver_oom.as_deref_mut());
                return None;
            }
        };
        let places = if samplers.is_empty() {
            None
        } else {
            let all: Vec<_> = stages.iter().filter_map(|(s, _)| s.translated()).flat_map(|t| t.host.static_samplers.iter().copied()).collect();
            super::samplers::primed_places(&all)
        };
        let _samplers = super::library::with_static_samplers(!samplers.is_empty(), places.as_deref());
        let code = |i: usize| {
            stages.get(i).and_then(|(s, _)| s.translated()).map_or(
                D3D12_SHADER_BYTECODE::default(),
                |t| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: t.host.dxil.as_ptr().cast(),
                    BytecodeLength: t.host.dxil.len(),
                },
            )
        };
        if compute.is_some() {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: code(0),
                ..Default::default()
            };
            let name = super::library::name("compute", &root_blob, &[&code_bytes(&code(0))], "");
            let made = super::library::pipeline(
                &name,
                |library, name| unsafe { library.LoadComputePipeline(name, &desc) },
                || unsafe { host.device.CreateComputePipelineState(&desc) },
            );
            let pso = match made {
                Ok(pso) => pso,
                Err(_) if super::library::naming_only() => return None,
                Err(e) => {
                    let dxils: Vec<&[u8]> = stages.iter().filter_map(|(s, _)| s.translated()).map(|t| t.host.dxil.as_slice()).collect();
                    if super::refused::failed("compute", shaders, &e, &dxils, driver_oom.as_deref_mut()) {
                        return None;
                    }
                    super::refused::retry(shaders, &dxils, || unsafe { host.device.CreateComputePipelineState(&desc) })?
                }
            };
            tracing::info!(?shaders, "host pipeline");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: true,
                mesh: false,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rects: false,
                state: String::new(),
            });
        }
        let Some(g) = g else {
            return refuse("graphics state not kept (plain description)", shaders);
        };
        let depth_bounds = if g.depth_bounds {
            if host.depth_bounds() {
                true
            } else {
                static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "a pipeline enables the depth bounds test, which the host GPU does not support: its draws pass at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        let state = g.describe();
        if mesh.is_some() {
            let mesh_shader = &stages[0].0;
            let linked;
            let mut ms = code(0);
            let mut ps = code(1);
            if mesh_shader.translated()?.mesh_requires_link {
                use crate::shader_cache::{linked_shader, MeshLink};
                let link = || -> Result<_, String> {
                    let pixel = stages
                        .get(1)
                        .map(|(pixel, _)| {
                            linked_shader(
                                &pixel.container,
                                MeshLink::Pixel { masked: pixel.masked },
                            )
                        })
                        .transpose()
                        .map_err(|error| format!("pixel: {error}"))?;
                    let pixel_dxil = pixel.as_ref().map(|pixel| pixel.dxil.as_slice());
                    let mesh = linked_shader(&mesh_shader.container, MeshLink::Mesh(pixel_dxil))
                        .map_err(|error| format!("mesh: {error}"))?;
                    Ok((mesh, pixel))
                };
                linked = link()
                    .inspect_err(|error| {
                        tracing::warn!(%error, ?shaders, "mesh signature link failed: the pair as translated")
                    })
                    .ok();
                let bytecode = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: bytes.as_ptr().cast(),
                    BytecodeLength: bytes.len(),
                };
                if let Some((mesh, pixel)) = &linked {
                    ms = bytecode(&mesh.dxil);
                    if let Some(pixel) = pixel {
                        ps = bytecode(&pixel.dxil);
                    }
                }
            }
            let name = super::library::name(
                "mesh triangles",
                &root_blob,
                &[&code_bytes(&ms), &code_bytes(&ps)],
                &state,
            );
            let pso = match mesh_pipeline(&host.device, &root, ms, ps, g, depth_bounds, &name) {
                Ok(pso) => pso,
                Err(_) if super::library::naming_only() => return None,
                Err(e) => {
                    let dxils: Vec<&[u8]> = stages.iter().filter_map(|(s, _)| s.translated()).map(|t| t.host.dxil.as_slice()).collect();
                    super::refused::failed("mesh", shaders, &e, &dxils, driver_oom.as_deref_mut());
                    return None;
                }
            };
            tracing::info!(?shaders, "host mesh pipeline");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: false,
                mesh: true,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rects: false,
                state: String::new(),
            });
        }

        let mut rect_gs = None;
        if g.topology.0 == RECTANGLES {
            let ps = stages.get(1).and_then(|(s, _)| s.translated());
            let vs = &stages[0].0.translated()?.host.dxil;
            match leila_shader::emit::rect_list_gs(vs, ps.map(|t| &t.host.dxil[..])) {
                Ok(gs) => rect_gs = Some(gs),
                Err(e) => tracing::warn!(error = %e, ?shaders, "no rectangle geometry stage"),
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
            SampleMask: g.sample_mask,
            RasterizerState: g.rasterizer,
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
            ..Default::default()
        };
        let name = |gs: Option<&Vec<u8>>| match gs {
            Some(gs) => super::library::name(
                "graphics rectangles",
                &root_blob,
                &[&code_bytes(&code(0)), &code_bytes(&code(1)), &gs[..]],
                &state,
            ),
            None => super::library::name(
                "graphics",
                &root_blob,
                &[&code_bytes(&code(0)), &code_bytes(&code(1))],
                &state,
            ),
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            if depth_bounds {
                return graphics_depth_bounds_pipeline(&host.device, &root, desc, g.depth1(), name);
            }
            super::library::pipeline(
                name,
                |library, name| unsafe { library.LoadGraphicsPipeline(name, desc) },
                || unsafe { host.device.CreateGraphicsPipelineState(desc) },
            )
        };
        let mut made = make(&desc, &name(rect_gs.as_ref()));
        if made.is_err() && super::library::naming_only() {
            return None;
        }
        if made.as_ref().is_err_and(|e| driver_oom.is_none() || e.code() != windows::Win32::Foundation::E_OUTOFMEMORY)
            && rect_gs.is_some() && !crate::memguard::deferred()
        {
            tracing::warn!(?shaders, "host pipeline refused with the rectangle geometry stage");
            host.log_messages();
            desc.GS = D3D12_SHADER_BYTECODE::default();
            rect_gs = None;
            made = make(&desc, &name(None));
        }
        let pso = match made {
            Ok(pso) => pso,
            Err(e) => {
                let dxils: Vec<&[u8]> = stages.iter().filter_map(|(s, _)| s.translated()).map(|t| t.host.dxil.as_slice()).collect();
                if super::refused::failed("graphics", shaders, &e, &dxils, driver_oom) {
                    return None;
                }
                if depth_bounds {
                    return None;
                }
                super::refused::retry(shaders, &dxils, || unsafe { host.device.CreateGraphicsPipelineState(&desc) })?
            }
        };
        tracing::info!(?shaders, "host pipeline");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::debug!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host graphics state"
        );
        Some(HostPipeline {
            compute: false,
            mesh: false,
            pso,
            root,
            stages: bound,
            name: format!("{shaders:?}"),
            slots: g.slots(),
            inputs: g.elements(),
            rects: rect_gs.is_some(),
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

impl HostPipeline {
    pub(crate) fn name_of(shaders: &[Arc<Shader>], g: Option<&GraphicsState>) -> Option<String> {
        super::library::name_only(|| {
            let _ = HostPipeline::new(shaders, g);
        })
    }
}

#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    device: &ID3D12Device,
    stream: &mut S,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(stream).cast(),
    };
    let device = device.cast::<ID3D12Device2>()?;
    super::library::pipeline(
        name,
        |library, name| unsafe { library.LoadPipeline(name, &desc) },
        || unsafe { device.CreatePipelineState(&desc) },
    )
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
    };
    if d.GS.pShaderBytecode.is_null() {
        let mut stream = base;
        stream_pipeline(device, &mut stream, name)
    } else {
        let mut stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        };
        stream_pipeline(device, &mut stream, name)
    }
}

fn mesh_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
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
    }
    let build = |depth: Sub<_>| {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, g.sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer),
            depth,
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name)
    };
    if depth_bounds {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, g.sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth1()),
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name)
    } else {
        build(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth))
    }
}

fn code_bytes(code: &D3D12_SHADER_BYTECODE) -> Vec<u8> {
    if code.pShaderBytecode.is_null() {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(code.pShaderBytecode.cast::<u8>(), code.BytecodeLength) }.to_vec()
}

fn root_cache_on() -> bool {
    crate::toggled!("LEILA_ROOT_CACHE")
}

const _: () = assert!(size_of::<D3D12_STATIC_SAMPLER_DESC>() == 13 * 4);

struct RootSigKeyBuf {
    inline: [u32; 256],
    len: usize,
    spill: Vec<u32>,
}

impl RootSigKeyBuf {
    fn new() -> Self {
        Self {
            inline: [0; 256],
            len: 0,
            spill: Vec::new(),
        }
    }

    fn push(&mut self, word: u32) {
        if self.spill.is_empty() {
            if self.len < self.inline.len() {
                self.inline[self.len] = word;
                self.len += 1;
                return;
            }
            self.spill.reserve(self.inline.len() * 2);
            self.spill.extend_from_slice(&self.inline);
        }
        self.spill.push(word);
    }

    fn extend<const N: usize>(&mut self, words: [u32; N]) {
        for w in words {
            self.push(w);
        }
    }

    fn as_slice(&self) -> &[u32] {
        if self.spill.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.spill
        }
    }

    fn into_boxed_slice(self) -> Box<[u32]> {
        if self.spill.is_empty() {
            self.inline[..self.len].into()
        } else {
            self.spill.into_boxed_slice()
        }
    }
}

fn root_sig_key(
    device: &ID3D12Device,
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
) -> Option<RootSigKeyBuf> {
    use windows::core::Interface;
    let mut key = RootSigKeyBuf::new();
    let raw = device.as_raw() as usize as u64;
    key.extend([
        raw as u32,
        (raw >> 32) as u32,
        flags.0 as u32,
        params.len() as u32,
    ]);
    for p in params {
        key.extend([p.ParameterType.0 as u32, p.ShaderVisibility.0 as u32]);
        match p.ParameterType {
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                let c = unsafe { p.Anonymous.Constants };
                key.extend([c.ShaderRegister, c.RegisterSpace, c.Num32BitValues]);
            }
            D3D12_ROOT_PARAMETER_TYPE_CBV
            | D3D12_ROOT_PARAMETER_TYPE_SRV
            | D3D12_ROOT_PARAMETER_TYPE_UAV => {
                let d = unsafe { p.Anonymous.Descriptor };
                key.extend([d.ShaderRegister, d.RegisterSpace, d.Flags.0 as u32]);
            }
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => {
                let t = unsafe { p.Anonymous.DescriptorTable };
                if t.NumDescriptorRanges > 0 && t.pDescriptorRanges.is_null() {
                    return None;
                }
                key.push(t.NumDescriptorRanges);
                if t.NumDescriptorRanges > 0 {
                    let ranges = unsafe {
                        std::slice::from_raw_parts(t.pDescriptorRanges, t.NumDescriptorRanges as usize)
                    };
                    for r in ranges {
                        key.extend([
                            r.RangeType.0 as u32,
                            r.NumDescriptors,
                            r.BaseShaderRegister,
                            r.RegisterSpace,
                            r.Flags.0 as u32,
                            r.OffsetInDescriptorsFromTableStart,
                        ]);
                    }
                }
            }
            _ => return None,
        }
    }
    key.push(samplers.len() as u32);
    for s in samplers {
        key.extend([
            s.Filter.0 as u32,
            s.AddressU.0 as u32,
            s.AddressV.0 as u32,
            s.AddressW.0 as u32,
            s.MipLODBias.to_bits(),
            s.MaxAnisotropy,
            s.ComparisonFunc.0 as u32,
            s.BorderColor.0 as u32,
            s.MinLOD.to_bits(),
            s.MaxLOD.to_bits(),
            s.ShaderRegister,
            s.RegisterSpace,
            s.ShaderVisibility.0 as u32,
        ]);
    }
    Some(key)
}

struct CachedRootSig {
    _device: ID3D12Device,
    root: ID3D12RootSignature,
    blob: Arc<[u8]>,
}

unsafe impl Send for CachedRootSig {}
unsafe impl Sync for CachedRootSig {}

type RootSigMap = std::collections::HashMap<Box<[u32]>, CachedRootSig>;

static ROOT_SIGNATURES: std::sync::RwLock<Option<RootSigMap>> = std::sync::RwLock::new(None);

fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
) -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>)> {
    root_signature_in(device, params, samplers, compute, root_cache_on(), &ROOT_SIGNATURES)
}

fn root_signature_in(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
    cached: bool,
    cache: &std::sync::RwLock<Option<RootSigMap>>,
) -> windows::core::Result<(ID3D12RootSignature, Arc<[u8]>)> {
    let input = if compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let flags = input
        | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    let key = cached.then(|| root_sig_key(device, flags, params, samplers)).flatten();
    if let Some(key) = &key
        && let Some(entry) = cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(key.as_slice()))
    {
        return Ok((entry.root.clone(), entry.blob.clone()));
    }
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: flags,
            },
        },
    };
    let (root, blob) = unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("root signature: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let made: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
        (made, Arc::<[u8]>::from(bytes))
    };
    if let Some(key) = key {
        let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
        let entry = guard
            .get_or_insert_with(std::collections::HashMap::new)
            .entry(key.into_boxed_slice())
            .or_insert_with(|| CachedRootSig {
                _device: device.clone(),
                root,
                blob,
            });
        return Ok((entry.root.clone(), entry.blob.clone()));
    }
    Ok((root, blob))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;

    use super::*;

    #[test]
    fn root_view_bias_is_specific_to_the_srv_and_its_title_slot() {
        use leila_shader::emit::USER_VIEW_ADDRESS;

        let word = |slot, root| UserData { index: 0, slot, root, dword: 0 };
        let bias = RootType::Other(USER_VIEW_BIAS);
        let words = [
            word(2, RootType::Constants),
            word(64, RootType::Other(USER_VIEW_ADDRESS)),
            word(2, bias),
            word(255, bias),
            word(2, bias),
        ];
        for kind in [
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            D3D12_ROOT_PARAMETER_TYPE_UAV,
        ] {
            for slot in 0..=u8::MAX {
                let view = RootViewBinding::new(slot, 17, kind, &words);
                assert_eq!((view.slot, view.param), (slot, 17));
                let expected = kind == D3D12_ROOT_PARAMETER_TYPE_SRV && matches!(slot, 2 | 255);
                assert_eq!(view.biased, expected);
            }
        }
        assert!(!RootViewBinding::new(2, 17, D3D12_ROOT_PARAMETER_TYPE_SRV, &[]).biased);
    }

    const MS: &str = "struct V { float4 p : SV_Position; };
        [outputtopology(\"triangle\")] [numthreads(1, 1, 1)]
        void main(out vertices V v[3], out indices uint3 t[1]) {
            SetMeshOutputCounts(3, 1);
            v[0].p = float4(0, 0, 0, 1);
            v[1].p = float4(1, 0, 0, 1);
            v[2].p = float4(0, 1, 0, 1);
            t[0] = uint3(0, 1, 2);
        }";
    const PS: &str = "float4 main() : SV_Target { return 1; }";

    fn dxc() -> Option<PathBuf> {
        let dxc = match std::env::var_os("LEILA_PC_DXC") {
            Some(p) => PathBuf::from(p),
            None => leila_shader::emit::validator::Validator::default_path()?
                .with_file_name("dxc.exe"),
        };
        dxc.exists().then_some(dxc)
    }

    fn empty_root(device: &ID3D12Device) -> Option<(ID3D12RootSignature, Arc<[u8]>)> {
        match root_signature(device, &[], &[], false) {
            Ok(r) => Some(r),
            Err(e) if e.code() == windows::Win32::Foundation::E_INVALIDARG => {
                eprintln!("this D3D12 refuses directly indexed heaps (no Agility SDK); skipped");
                None
            }
            Err(e) => panic!("{e}"),
        }
    }

    fn compile(dxc: &Path, dir: &Path, src: &str, profile: &str) -> Vec<u8> {
        let (hlsl, out) = (
            dir.join(format!("{profile}.hlsl")),
            dir.join(format!("{profile}.dxil")),
        );
        std::fs::write(&hlsl, src).unwrap();
        let status = std::process::Command::new(dxc)
            .args(["-nologo", "-T", profile, "-E", "main", "-Fo"])
            .arg(&out)
            .arg(&hlsl)
            .status()
            .unwrap();
        assert!(status.success(), "dxc failed for {profile}");
        std::fs::read(out).unwrap()
    }

    fn code(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        }
    }

    #[test]
    fn a_mesh_pipeline_loads_from_the_library() {
        let Some(host) = host() else {
            return;
        };
        if !host.mesh_shaders() {
            eprintln!("no host mesh shader support; skipped");
            return;
        }
        let Some(dxc) = dxc() else {
            eprintln!("no PC dxc.exe; skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let ms = compile(&dxc, dir.path(), MS, "ms_6_5");
        let ps = compile(&dxc, dir.path(), PS, "ps_6_5");
        let Some((root, root_blob)) = empty_root(&host.device) else { return };
        let mut g = GraphicsState::default();
        g.depth.DepthEnable = false.into();
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let name = super::super::library::name("mesh test", &root_blob, &[&ms, &ps], &g.describe());
        mesh_pipeline(&host.device, &root, code(&ms), code(&ps), &g, false, &name).expect("made");
        let loaded = super::super::library::LOADED.load(Ordering::Relaxed);
        mesh_pipeline(&host.device, &root, code(&ms), code(&ps), &g, false, &name).expect("made again");
        assert!(
            super::super::library::LOADED.load(Ordering::Relaxed) > loaded,
            "the mesh pipeline was compiled again instead of loaded from the library"
        );
    }

    fn targets(formats: &[DXGI_FORMAT]) -> D3D12_RT_FORMAT_ARRAY {
        let mut t = D3D12_RT_FORMAT_ARRAY {
            NumRenderTargets: formats.len() as u32,
            ..Default::default()
        };
        t.RTFormats[..formats.len()].copy_from_slice(formats);
        t
    }

    fn blending(independent: bool) -> D3D12_BLEND_DESC {
        let mut b = GraphicsState::default().blend;
        b.IndependentBlendEnable = independent.into();
        for t in &mut b.RenderTarget {
            t.BlendEnable = true.into();
            t.SrcBlend = D3D12_BLEND_SRC_ALPHA;
            t.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
        }
        b
    }

    #[test]
    fn integer_targets_do_not_blend() {
        let t = targets(&[
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R8_UINT,
        ]);
        for independent in [false, true] {
            let host = host_blend(&blending(independent), &t);
            assert!(host.IndependentBlendEnable.as_bool());
            assert!(host.RenderTarget[0].BlendEnable.as_bool());
            assert!(host.RenderTarget[1].BlendEnable.as_bool());
            assert!(!host.RenderTarget[2].BlendEnable.as_bool());
            assert_eq!(host.RenderTarget[2].SrcBlend, D3D12_BLEND_SRC_ALPHA);
            assert_eq!(host.RenderTarget[0].DestBlend, D3D12_BLEND_INV_SRC_ALPHA);
        }
    }

    #[test]
    fn blend_states_without_integer_blending_are_kept() {
        let b = blending(false);
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R11G11B10_FLOAT]);
        assert_eq!(host_blend(&b, &t), b);
        let mut b = blending(true);
        b.RenderTarget[1].BlendEnable = false.into();
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT]);
        assert_eq!(host_blend(&b, &t), b);
        let mut t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]);
        t.RTFormats[1] = DXGI_FORMAT_R8_UINT;
        assert_eq!(host_blend(&blending(false), &t), blending(false));
    }

    const VS: &str = "float4 main(uint i : SV_VertexID) : SV_Position {
        float2 p = float2((i << 1) & 2, i & 2);
        return float4(p * 2.0 - 1.0, 0.5, 1.0);
    }";

    #[test]
    fn depth_bounds_pipeline_loads_and_filters_draws() {
        let Some(host) = host() else {
            return;
        };
        if !host.depth_bounds() {
            eprintln!("no host depth bounds support; skipped");
            return;
        }
        let Some(dxc) = dxc() else {
            eprintln!("no PC dxc.exe; skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let vs = compile(&dxc, dir.path(), VS, "vs_6_5");
        let ps = compile(&dxc, dir.path(), PS, "ps_6_5");
        let Some((root, root_blob)) = empty_root(&host.device) else { return };

        let mut g = GraphicsState::default();
        #[repr(C, align(8))]
        struct Sub21(u32, D3D12_DEPTH_STENCIL_DESC1);
        let sub = Sub21(
            21,
            D3D12_DEPTH_STENCIL_DESC1 {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                DepthBoundsTestEnable: true.into(),
                ..Default::default()
            },
        );
        unsafe { g.read(21, (&raw const sub).cast()) };
        assert!(g.depth_bounds);
        assert!(g.describe().contains("depth-bounds"));
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        g.depth_format = DXGI_FORMAT_D32_FLOAT;

        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(&vs),
            PS: code(&ps),
            BlendState: g.blend,
            SampleMask: g.sample_mask,
            RasterizerState: g.rasterizer,
            DepthStencilState: g.depth,
            IBStripCutValue: g.strip_cut,
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        let name = super::super::library::name(
            "graphics depth-bounds test",
            &root_blob,
            &[&vs, &ps],
            &g.describe(),
        );
        let pso = graphics_depth_bounds_pipeline(&host.device, &root, &desc, g.depth1(), &name)
            .expect("depth-bounds PSO made");
        let loaded = super::super::library::LOADED.load(Ordering::Relaxed);
        graphics_depth_bounds_pipeline(&host.device, &root, &desc, g.depth1(), &name)
            .expect("depth-bounds PSO made again");
        assert!(
            super::super::library::LOADED.load(Ordering::Relaxed) > loaded,
            "the depth-bounds pipeline was compiled again instead of loaded from the library"
        );

        let make_tex = |format, flags, state, clear: D3D12_CLEAR_VALUE| {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let rd = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4,
                Height: 4,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &rd, state, Some(&clear), &mut out)
                    .unwrap();
            }
            out.unwrap()
        };
        let color = make_tex(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0; 4] },
            },
        );
        let depth = make_tex(
            DXGI_FORMAT_D32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            D3D12_RESOURCE_STATE_DEPTH_WRITE,
            D3D12_CLEAR_VALUE {
                Format: DXGI_FORMAT_D32_FLOAT,
                Anonymous: D3D12_CLEAR_VALUE_0 {
                    DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                        Depth: 0.5,
                        Stencil: 0,
                    },
                },
            },
        );
        let readback = {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let rd = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 1024,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &rd,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        };

        let run_draw = |min: f32, max: f32| -> u8 {
            let mut state = crate::draw::State::default();
            let first_list = host.new_list().unwrap();
            state.set_depth_bounds(&first_list, min, max);
            first_list.close();
            let list = host.new_list().unwrap();
            state.replay(&list);
            let rtv = host.rtv(Some(&color), None);
            let dsv = host.dsv(&depth, None);
            let vp = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 4.0,
                Height: 4.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let rect = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 4,
                bottom: 4,
            };
            unsafe {
                list.list.ClearRenderTargetView(rtv, &[0.0; 4], None);
                list.list.ClearDepthStencilView(dsv, D3D12_CLEAR_FLAG_DEPTH, 0.5, 0, None);
                list.list.OMSetRenderTargets(1, Some(&rtv), false, Some(&dsv));
                list.list.RSSetViewports(&[vp]);
                list.list.RSSetScissorRects(&[rect]);
                list.list.SetGraphicsRootSignature(&root);
                list.list.SetPipelineState(&pso);
                list.list
                    .IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                list.list.DrawInstanced(3, 1, 0, 0);
                crate::barstat::rb(&list.list, &[crate::host::transition(
                    &color,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                                Width: 4,
                                Height: 4,
                                Depth: 1,
                                RowPitch: 256,
                            },
                        },
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&color),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                crate::barstat::rb(&list.list, &[crate::host::transition(
                    &color,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
            }
            list.close();
            host.execute(&[&list]);
            let mut ptr = std::ptr::null_mut();
            unsafe {
                readback.Map(0, None, Some(&mut ptr)).unwrap();
                let pixel = *ptr.cast::<u8>();
                readback.Unmap(0, None);
                pixel
            }
        };

        assert_eq!(run_draw(0.6, 1.0), 0, "depth 0.5 outside [0.6, 1.0] must be rejected");
        assert_eq!(run_draw(0.4, 0.6), 255, "depth 0.5 inside [0.4, 0.6] must pass");
    }

    fn element(format: DXGI_FORMAT, offset: u32) -> D3D12_INPUT_ELEMENT_DESC {
        D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(c"TEXCOORD".as_ptr().cast()),
            SemanticIndex: 0,
            Format: format,
            InputSlot: 0,
            AlignedByteOffset: offset,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        }
    }

    fn offsets(inputs: &[D3D12_INPUT_ELEMENT_DESC]) -> Vec<u32> {
        let state = GraphicsState {
            inputs: inputs.to_vec(),
            ..GraphicsState::default()
        };
        state.elements().iter().map(|e| e.offset).collect()
    }

    #[test]
    fn appended_elements_are_aligned() {
        const APPEND: u32 = D3D12_APPEND_ALIGNED_ELEMENT;
        let a = [
            element(DXGI_FORMAT_R8G8_UNORM, 0),
            element(DXGI_FORMAT_R32G32_FLOAT, APPEND),
        ];
        assert_eq!(offsets(&a), [0, 4]);
        let b = [
            element(DXGI_FORMAT_R8_UNORM, 0),
            element(DXGI_FORMAT_R16_FLOAT, APPEND),
            element(DXGI_FORMAT_R8_UNORM, APPEND),
        ];
        assert_eq!(offsets(&b), [0, 2, 4]);
        let c = [
            element(DXGI_FORMAT_R8G8B8A8_UNORM, 0),
            element(DXGI_FORMAT_R32G32_FLOAT, APPEND),
            element(DXGI_FORMAT_R32G32B32_FLOAT, APPEND),
        ];
        assert_eq!(offsets(&c), [0, 4, 12]);
    }

    #[test]
    fn a_huge_explicit_offset_does_not_overflow() {
        let inputs = [
            element(DXGI_FORMAT_R32G32B32A32_FLOAT, u32::MAX - 8),
            element(DXGI_FORMAT_R32_FLOAT, D3D12_APPEND_ALIGNED_ELEMENT),
        ];
        let _ = offsets(&inputs);
    }

    fn compile_named(dxc: &Path, dir: &Path, name: &str, src: &str, profile: &str) -> Vec<u8> {
        let (hlsl, out) = (
            dir.join(format!("{name}.hlsl")),
            dir.join(format!("{name}.dxil")),
        );
        std::fs::write(&hlsl, src).unwrap();
        let status = std::process::Command::new(dxc)
            .args(["-nologo", "-T", profile, "-E", "main", "-Fo"])
            .arg(&out)
            .arg(&hlsl)
            .status()
            .unwrap();
        assert!(status.success(), "dxc failed for {name} ({profile})");
        std::fs::read(out).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn synthetic_shader(
        stage: &'static str,
        hw: leila_shader::HwStage,
        hash: &str,
        dxil: Vec<u8>,
        user_data: Vec<leila_shader::emit::UserData>,
        root_cbvs: Vec<u8>,
        root_srvs: Vec<u8>,
        root_uavs: Vec<u8>,
        static_samplers: Vec<leila_shader::emit::StaticSampler>,
        stores: bool,
    ) -> Arc<Shader> {
        let translated = std::sync::OnceLock::new();
        let _ = translated.set(Some(Translated {
            host: leila_shader::emit::HostShader {
                ray_queries: Default::default(),
                stage: hw,
                dxil,
                user_data,
                samplers: Vec::new(),
                static_samplers,
                root_cbvs,
                root_srvs,
                root_uavs,
                root_indexed_views: Vec::new(),
            },
            mesh_requires_link: false,
            threads: (hw == leila_shader::HwStage::Cs).then_some([1, 1, 1]),
            used: Vec::new(),
            tables: crate::draw::TablePlan::new(&[], &[]),
            stores,
            stores_by_address: false,
            writes: stores,
            picks: Default::default(),
        }));
        Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            container: hash.as_bytes().to_vec(),
            ambient: None,
            translated,
            masked: false,
            masked_twin: std::sync::OnceLock::new(),
            mirror: None,
        })
    }

    fn sample_static_sampler(filter: u32, bias: f32) -> D3D12_STATIC_SAMPLER_DESC {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(filter as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            MipLODBias: bias,
            MaxAnisotropy: 4,
            ComparisonFunc: D3D12_COMPARISON_FUNC_LESS_EQUAL,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK,
            MinLOD: 0.0,
            MaxLOD: 12.0,
            ShaderRegister: 0,
            RegisterSpace: SAMPLER_SPACE,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        }
    }

    #[test]
    fn root_sig_key_buf_spills_past_inline_capacity() {
        let mut buf = RootSigKeyBuf::new();
        for i in 0..400u32 {
            buf.push(i.wrapping_mul(7));
        }
        assert_eq!(buf.as_slice().len(), 400);
        assert!(!buf.spill.is_empty());
        let expected: Vec<u32> = (0..400u32).map(|i| i.wrapping_mul(7)).collect();
        assert_eq!(buf.as_slice(), &expected[..]);
        assert_eq!(&*buf.into_boxed_slice(), &expected[..]);
    }

    #[test]
    fn root_signatures_deduplicate_by_exact_layout_and_device() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4,
        };
        use windows::core::Interface;

        let Some(host) = host() else {
            return;
        };
        let cache: std::sync::RwLock<Option<RootSigMap>> = std::sync::RwLock::new(None);

        let range_srv = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 2,
            RegisterSpace: ROOT_CBV_SPACE,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let base_params = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: USER_DATA_SPACE,
                        Num32BitValues: 4,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: 1,
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range_srv,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let base_sampler = sample_static_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR.0 as u32, 0.0);

        let (r1, b1) =
            root_signature_in(&host.device, &base_params, &[base_sampler], false, true, &cache)
                .unwrap();
        let (r2, b2) =
            root_signature_in(&host.device, &base_params, &[base_sampler], false, true, &cache)
                .unwrap();
        assert_eq!(r1.as_raw(), r2.as_raw(), "identical root layouts must share COM pointer");
        assert!(Arc::ptr_eq(&b1, &b2), "identical root layouts must share serialized blob Arc");

        let bypassed_cache: std::sync::RwLock<Option<RootSigMap>> = std::sync::RwLock::new(None);
        let (u1, ub1) = root_signature_in(
            &host.device,
            &base_params,
            &[base_sampler],
            false,
            false,
            &bypassed_cache,
        )
        .unwrap();
        let (u2, ub2) = root_signature_in(
            &host.device,
            &base_params,
            &[base_sampler],
            false,
            false,
            &bypassed_cache,
        )
        .unwrap();
        assert!(bypassed_cache.read().unwrap().is_none());
        assert!(!Arc::ptr_eq(&ub1, &ub2));
        assert!(!Arc::ptr_eq(&ub1, &b1));
        assert_eq!(&ub1[..], &b1[..]);
        assert_eq!(&ub2[..], &b1[..]);
        assert!(!u1.as_raw().is_null() && !u2.as_raw().is_null());

        let (r_compute, b_compute) =
            root_signature_in(&host.device, &base_params, &[base_sampler], true, true, &cache)
                .unwrap();
        assert_ne!(r_compute.as_raw(), r1.as_raw());
        assert_ne!(&b_compute[..], &b1[..]);

        let mut alt_params = base_params;
        alt_params[0].Anonymous.Constants.Num32BitValues = 8;
        let (r_const, _) =
            root_signature_in(&host.device, &alt_params, &[base_sampler], false, true, &cache)
                .unwrap();
        assert_ne!(r_const.as_raw(), r1.as_raw());

        let mut alt_vis = base_params;
        alt_vis[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_VERTEX;
        let (r_vis, _) =
            root_signature_in(&host.device, &alt_vis, &[base_sampler], false, true, &cache)
                .unwrap();
        assert_ne!(r_vis.as_raw(), r1.as_raw());

        let range_uav = D3D12_DESCRIPTOR_RANGE1 {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            ..range_srv
        };
        let mut alt_table = base_params;
        alt_table[2].Anonymous.DescriptorTable.pDescriptorRanges = &range_uav;
        let (r_table, _) =
            root_signature_in(&host.device, &alt_table, &[base_sampler], false, true, &cache)
                .unwrap();
        assert_ne!(r_table.as_raw(), r1.as_raw());

        let neg_zero_sampler = sample_static_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR.0 as u32, -0.0);
        let count_before_neg_zero = cache.read().unwrap().as_ref().unwrap().len();
        let _ =
            root_signature_in(&host.device, &base_params, &[neg_zero_sampler], false, true, &cache)
                .unwrap();
        assert_eq!(
            cache.read().unwrap().as_ref().unwrap().len(),
            count_before_neg_zero + 1,
            "-0.0 and +0.0 MipLODBias must have distinct bit-exact keys"
        );

        let biased_sampler = sample_static_sampler(D3D12_FILTER_MIN_MAG_MIP_LINEAR.0 as u32, -0.5);
        let (r_biased, _) =
            root_signature_in(&host.device, &base_params, &[biased_sampler], false, true, &cache)
                .unwrap();
        assert_ne!(r_biased.as_raw(), r1.as_raw());

        let point_sampler = sample_static_sampler(D3D12_FILTER_MIN_MAG_MIP_POINT.0 as u32, 0.0);
        let (r_point, _) =
            root_signature_in(&host.device, &base_params, &[point_sampler], false, true, &cache)
                .unwrap();
        assert_ne!(r_point.as_raw(), r1.as_raw());

        if let Ok(factory) = unsafe { CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) }
            && let Ok(adapter) = unsafe { factory.EnumWarpAdapter::<IDXGIAdapter>() }
        {
            let mut warp: Option<ID3D12Device> = None;
            if unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut warp) }.is_ok()
                && let Some(warp) = warp
                && warp.as_raw() != host.device.as_raw()
            {
                let host_opt19 = crate::sampler::aniso_point_mip(&host.device);
                let warp_opt19 = crate::sampler::aniso_point_mip(&warp);
                assert_eq!(crate::sampler::aniso_point_mip(&host.device), host_opt19);
                assert_eq!(crate::sampler::aniso_point_mip(&warp), warp_opt19);

                let (rw1, _) =
                    root_signature_in(&warp, &base_params, &[base_sampler], false, true, &cache)
                        .unwrap();
                let (rw2, _) =
                    root_signature_in(&warp, &base_params, &[base_sampler], false, true, &cache)
                        .unwrap();
                assert_eq!(rw1.as_raw(), rw2.as_raw());
                assert_ne!(rw1.as_raw(), r1.as_raw(), "WARP and hardware devices must never share COM root signatures");
                assert!(crate::host::references(&warp) >= 2);
            }
        }
    }

    #[test]
    fn shared_root_signatures_load_from_library_and_execute_across_pso_switches() {
        use leila_shader::emit::{StaticSampler, UserData};
        use leila_shader::{HwStage, RootType};
        use windows::core::{HSTRING, Interface, PCWSTR};

        let Some(host) = host() else {
            return;
        };
        let Some(dxc) = dxc() else {
            eprintln!("no PC dxc.exe; skipped");
            return;
        };
        let dir = tempfile::tempdir().unwrap();

        let cs1_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             cbuffer C : register(b1, space{ROOT_CBV_SPACE}) {{ uint4 cb; }};
             ByteAddressBuffer Srv : register(t2, space{ROOT_CBV_SPACE});
             RWByteAddressBuffer Uav : register(u3, space{ROOT_CBV_SPACE});
             [numthreads(1, 1, 1)]
             void main() {{
                 Uav.Store(0, u.x * Srv.Load(0) + cb.x + u.y + 11u);
             }}"
        );
        let cs2_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             cbuffer C : register(b1, space{ROOT_CBV_SPACE}) {{ uint4 cb; }};
             ByteAddressBuffer Srv : register(t2, space{ROOT_CBV_SPACE});
             RWByteAddressBuffer Uav : register(u3, space{ROOT_CBV_SPACE});
             [numthreads(1, 1, 1)]
             void main() {{
                 Uav.Store(0, u.x + Srv.Load(0) * 3u + cb.x * 2u + u.y + 29u);
             }}"
        );
        let cs_other_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             cbuffer C : register(b1, space{ROOT_CBV_SPACE}) {{ uint4 cb; }};
             cbuffer C2 : register(b4, space{ROOT_CBV_SPACE}) {{ uint4 cb2; }};
             ByteAddressBuffer Srv : register(t2, space{ROOT_CBV_SPACE});
             RWByteAddressBuffer Uav : register(u3, space{ROOT_CBV_SPACE});
             [numthreads(1, 1, 1)]
             void main() {{
                 Uav.Store(0, u.x + cb.x + cb2.x + Srv.Load(0));
             }}"
        );

        let cs_user = vec![
            UserData { index: 0, slot: 0, root: RootType::Constants, dword: 0 },
            UserData { index: 1, slot: 0, root: RootType::Constants, dword: 1 },
        ];
        let cs1_dxil = compile_named(&dxc, dir.path(), "cs1", &cs1_src, "cs_6_6");
        let cs2_dxil = compile_named(&dxc, dir.path(), "cs2", &cs2_src, "cs_6_6");
        let cs_other_dxil = compile_named(&dxc, dir.path(), "cs_other", &cs_other_src, "cs_6_6");

        let cs1_shader = synthetic_shader(
            "compute",
            HwStage::Cs,
            "rootsig_test_cs1",
            cs1_dxil.clone(),
            cs_user.clone(),
            vec![1],
            vec![2],
            vec![3],
            Vec::new(),
            true,
        );
        let cs2_shader = synthetic_shader(
            "compute",
            HwStage::Cs,
            "rootsig_test_cs2",
            cs2_dxil.clone(),
            cs_user,
            vec![1],
            vec![2],
            vec![3],
            Vec::new(),
            true,
        );
        let cs_other_shader = synthetic_shader(
            "compute",
            HwStage::Cs,
            "rootsig_test_cs3",
            cs_other_dxil,
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 0 }],
            vec![1, 4],
            vec![2],
            vec![3],
            Vec::new(),
            true,
        );

        let cs1 = HostPipeline::new(std::slice::from_ref(&cs1_shader), None).expect("cs1 PSO");
        let cs2 = HostPipeline::new(std::slice::from_ref(&cs2_shader), None).expect("cs2 PSO");
        let cs_other =
            HostPipeline::new(std::slice::from_ref(&cs_other_shader), None).expect("cs_other PSO");

        assert_ne!(cs1.pso.as_raw(), cs2.pso.as_raw());
        assert_eq!(
            cs1.root.as_raw(),
            cs2.root.as_raw(),
            "compute PSOs with identical root layouts must share ID3D12RootSignature"
        );
        assert_ne!(cs1.root.as_raw(), cs_other.root.as_raw());

        let vs_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             cbuffer C : register(b1, space{ROOT_CBV_SPACE}) {{ uint4 cb; }};
             struct Out {{
                 float4 pos : SV_Position;
                 nointerpolation uint val : TEXCOORD0;
             }};
             Out main(uint i : SV_VertexID) {{
                 Out o;
                 float2 p = float2((i << 1) & 2, i & 2);
                 o.pos = float4(p * 2.0 - 1.0, 0.5, 1.0);
                 o.val = u.x + cb.x;
                 return o;
             }}"
        );
        let ps1_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             ByteAddressBuffer Srv : register(t2, space{ROOT_CBV_SPACE});
             uint main(float4 pos : SV_Position, nointerpolation uint v : TEXCOORD0) : SV_Target {{
                 return v + u.x + Srv.Load(0) * 5u + 100u;
             }}"
        );
        let ps2_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             ByteAddressBuffer Srv : register(t2, space{ROOT_CBV_SPACE});
             uint main(float4 pos : SV_Position, nointerpolation uint v : TEXCOORD0) : SV_Target {{
                 return v * 3u + u.x + Srv.Load(0) * 7u + 200u;
             }}"
        );
        let ps_other_src = format!(
            "cbuffer U : register(b0, space{USER_DATA_SPACE}) {{ uint4 u; }};
             cbuffer Extra : register(b4, space{ROOT_CBV_SPACE}) {{ uint4 ex; }};
             ByteAddressBuffer Srv : register(t2, space{ROOT_CBV_SPACE});
             uint main(float4 pos : SV_Position, nointerpolation uint v : TEXCOORD0) : SV_Target {{
                 return v + u.x + ex.x + Srv.Load(0);
             }}"
        );

        let vs_dxil = compile_named(&dxc, dir.path(), "vs", &vs_src, "vs_6_6");
        let ps1_dxil = compile_named(&dxc, dir.path(), "ps1", &ps1_src, "ps_6_6");
        let ps2_dxil = compile_named(&dxc, dir.path(), "ps2", &ps2_src, "ps_6_6");
        let ps_other_dxil = compile_named(&dxc, dir.path(), "ps_other", &ps_other_src, "ps_6_6");

        let vs_shader = synthetic_shader(
            "vertex",
            HwStage::Vs,
            "rootsig_test_vs1",
            vs_dxil.clone(),
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 0 }],
            vec![1],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            false,
        );
        let ps1_shader = synthetic_shader(
            "pixel",
            HwStage::Ps,
            "rootsig_test_ps1",
            ps1_dxil.clone(),
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 1 }],
            Vec::new(),
            vec![2],
            Vec::new(),
            Vec::new(),
            false,
        );
        let ps2_shader = synthetic_shader(
            "pixel",
            HwStage::Ps,
            "rootsig_test_ps2",
            ps2_dxil.clone(),
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 1 }],
            Vec::new(),
            vec![2],
            Vec::new(),
            Vec::new(),
            false,
        );
        let ps_other_shader = synthetic_shader(
            "pixel",
            HwStage::Ps,
            "rootsig_test_ps3",
            ps_other_dxil,
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 1 }],
            vec![4],
            vec![2],
            Vec::new(),
            Vec::new(),
            false,
        );

        let mut g = GraphicsState::default();
        g.depth.DepthEnable = false.into();
        g.rasterizer.CullMode = D3D12_CULL_MODE_NONE;
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        g.targets.NumRenderTargets = 1;
        g.targets.RTFormats[0] = DXGI_FORMAT_R32_UINT;

        let gfx1 = HostPipeline::new(&[vs_shader.clone(), ps1_shader.clone()], Some(&g))
            .expect("gfx1 PSO");
        let gfx2 = HostPipeline::new(&[vs_shader.clone(), ps2_shader.clone()], Some(&g))
            .expect("gfx2 PSO");
        let gfx_other = HostPipeline::new(&[vs_shader.clone(), ps_other_shader], Some(&g))
            .expect("gfx_other PSO");

        assert_ne!(gfx1.pso.as_raw(), gfx2.pso.as_raw());
        assert_eq!(
            gfx1.root.as_raw(),
            gfx2.root.as_raw(),
            "graphics PSOs with identical root layouts must share ID3D12RootSignature"
        );
        assert_ne!(gfx1.root.as_raw(), gfx_other.root.as_raw());
        assert_ne!(gfx1.root.as_raw(), cs1.root.as_raw());

        let static_samp = StaticSampler {
            filter: 0x55,
            address: [3, 3, 3],
            mip_lod_bias: 0.0,
            max_anisotropy: 8,
            comparison: 4,
            border: 0,
            min_lod: 0.0,
            max_lod: 12.0,
        };
        let ps_samp1 = synthetic_shader(
            "pixel",
            HwStage::Ps,
            "rootsig_samp_ps1",
            ps1_dxil.clone(),
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 1 }],
            Vec::new(),
            vec![2],
            Vec::new(),
            vec![static_samp],
            false,
        );
        let ps_samp2 = synthetic_shader(
            "pixel",
            HwStage::Ps,
            "rootsig_samp_ps2",
            ps2_dxil.clone(),
            vec![UserData { index: 0, slot: 0, root: RootType::Constants, dword: 1 }],
            Vec::new(),
            vec![2],
            Vec::new(),
            vec![static_samp],
            false,
        );
        let gfx_samp1 =
            HostPipeline::new(&[vs_shader.clone(), ps_samp1], Some(&g)).expect("gfx_samp1 PSO");
        let gfx_samp2 =
            HostPipeline::new(&[vs_shader.clone(), ps_samp2], Some(&g)).expect("gfx_samp2 PSO");
        assert_ne!(gfx_samp1.pso.as_raw(), gfx_samp2.pso.as_raw());
        assert_eq!(gfx_samp1.root.as_raw(), gfx_samp2.root.as_raw());
        assert_ne!(gfx_samp1.root.as_raw(), gfx1.root.as_raw());

        let loaded_before = super::super::library::LOADED.load(Ordering::Relaxed);
        let cs1_reloaded = HostPipeline::new(std::slice::from_ref(&cs1_shader), None).unwrap();
        let cs2_reloaded = HostPipeline::new(std::slice::from_ref(&cs2_shader), None).unwrap();
        let gfx1_reloaded =
            HostPipeline::new(&[vs_shader.clone(), ps1_shader], Some(&g)).unwrap();
        let gfx2_reloaded = HostPipeline::new(&[vs_shader, ps2_shader], Some(&g)).unwrap();
        assert_eq!(
            super::super::library::LOADED.load(Ordering::Relaxed),
            loaded_before + 4,
            "all 4 PSOs must reload from the process pipeline library with shared root signatures"
        );
        assert_eq!(cs1_reloaded.root.as_raw(), cs1.root.as_raw());
        assert_eq!(cs2_reloaded.root.as_raw(), cs1.root.as_raw());
        assert_eq!(gfx1_reloaded.root.as_raw(), gfx1.root.as_raw());
        assert_eq!(gfx2_reloaded.root.as_raw(), gfx1.root.as_raw());

        let dev1: ID3D12Device1 = host.device.cast().unwrap();
        let make_lib = |bytes: &[u8]| -> ID3D12PipelineLibrary1 {
            let ptr = if bytes.is_empty() {
                std::ptr::null()
            } else {
                bytes.as_ptr().cast()
            };
            let mut lib: Option<ID3D12PipelineLibrary> = None;
            unsafe {
                (Interface::vtable(&dev1).CreatePipelineLibrary)(
                    Interface::as_raw(&dev1),
                    ptr,
                    bytes.len(),
                    &ID3D12PipelineLibrary::IID,
                    (&raw mut lib).cast(),
                )
                .ok()
                .unwrap();
            }
            lib.unwrap().cast().unwrap()
        };
        let lib_out = make_lib(&[]);
        for (n, pso) in [
            ("cs1", &cs1.pso),
            ("cs2", &cs2.pso),
            ("gfx1", &gfx1.pso),
            ("gfx2", &gfx2.pso),
        ] {
            let wide = HSTRING::from(n);
            unsafe { lib_out.StorePipeline(PCWSTR(wide.as_ptr()), pso) }.unwrap();
        }
        let serialized = unsafe {
            let size = lib_out.GetSerializedSize();
            let mut buf = vec![0u8; size];
            lib_out.Serialize(&mut buf).unwrap();
            buf
        };
        let lib_in = make_lib(&serialized);
        for (n, dxil) in [("cs1", &cs1_dxil), ("cs2", &cs2_dxil)] {
            let wide = HSTRING::from(n);
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: unsafe { std::mem::transmute_copy(&cs1.root) },
                CS: code(dxil),
                ..Default::default()
            };
            let loaded_pso: ID3D12PipelineState =
                unsafe { lib_in.LoadComputePipeline(PCWSTR(wide.as_ptr()), &desc) }.unwrap();
            assert!(!loaded_pso.as_raw().is_null());
        }
        for (n, ps_dxil) in [("gfx1", &ps1_dxil), ("gfx2", &ps2_dxil)] {
            let wide = HSTRING::from(n);
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: unsafe { std::mem::transmute_copy(&gfx1.root) },
                VS: code(&vs_dxil),
                PS: code(ps_dxil),
                BlendState: host_blend(&g.blend, &g.targets),
                SampleMask: g.sample_mask,
                RasterizerState: g.rasterizer,
                DepthStencilState: g.depth,
                IBStripCutValue: g.strip_cut,
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: g.targets.RTFormats,
                DSVFormat: g.depth_format,
                SampleDesc: g.samples,
                ..Default::default()
            };
            let loaded_pso: ID3D12PipelineState =
                unsafe { lib_in.LoadGraphicsPipeline(PCWSTR(wide.as_ptr()), &desc) }.unwrap();
            assert!(!loaded_pso.as_raw().is_null());
        }

        let make_test_heap = |samplers: bool, count: u32| -> crate::object::This {
            #[repr(C)]
            struct RawHeapDesc {
                kind: u32,
                count: u32,
                flags: u32,
                nodes: u32,
                placement: [u64; 2],
            }
            let raw = RawHeapDesc {
                kind: u32::from(samplers),
                count,
                flags: 1,
                nodes: 1,
                placement: [0; 2],
            };
            let mut out = std::ptr::null();
            assert_eq!(
                crate::descriptor::create_heap(
                    std::ptr::null(),
                    (&raw const raw).cast(),
                    &crate::resource::PAGEABLE_IIDS[0],
                    &mut out,
                ),
                crate::object::S_OK
            );
            out
        };
        let view_heap = make_test_heap(false, 64);
        let sampler_heap = make_test_heap(true, 16);
        let buf_addr = |b: crate::object::This| {
            crate::object::slot::<extern "system" fn(crate::object::This) -> u64>(b, 0x58)(b)
        };
        let make_words_buf = |words: [u32; 4]| {
            let b = crate::resource::test_buffer(256);
            let addr = buf_addr(b);
            unsafe { (addr as *mut [u32; 4]).write(words) };
            (b, addr)
        };

        let cbvs = [
            make_words_buf([100, 0, 0, 0]),
            make_words_buf([200, 0, 0, 0]),
            make_words_buf([300, 0, 0, 0]),
        ];
        let srvs = [
            make_words_buf([7, 0, 0, 0]),
            make_words_buf([9, 0, 0, 0]),
            make_words_buf([13, 0, 0, 0]),
        ];
        let uavs = [
            make_words_buf([0; 4]),
            make_words_buf([0; 4]),
            make_words_buf([0; 4]),
        ];

        let rt = {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let rd = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &rd,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        };
        let readback = {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let rd = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            unsafe {
                host.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &rd,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        };

        let _ = host.log_messages();
        let mut state = crate::draw::State::default();
        state.set_heaps(&[view_heap, sampler_heap]);
        let list = host.new_list().unwrap();

        let cs_calls = [
            (&cs1, [3u32, 5u32], 0usize),
            (&cs2, [4u32, 6u32], 1usize),
            (&cs1, [8u32, 2u32], 2usize),
        ];
        let mut kept_after_first_cs = 0;
        for (idx, (pso, consts, i)) in cs_calls.iter().enumerate() {
            state.set_constants(true, 0, consts, 0);
            state.set_view(true, 1, cbvs[*i].1);
            state.set_view(true, 2, srvs[*i].1);
            state.set_view(true, 3, uavs[*i].1);
            assert!(state.bind(&list, pso, true), "compute bind {idx} failed");
            assert_eq!(state.host_roots()[1], cs1.root.as_raw() as usize);
            assert_eq!(
                state.root_binds[1], 1,
                "SetComputeRootSignature must be called only once across cs1 -> cs2 -> cs1"
            );
            if idx == 0 {
                kept_after_first_cs = list.kept_len();
            } else if idx == 1 {
                assert_eq!(
                    list.kept_len(),
                    kept_after_first_cs + 1,
                    "binding cs2 must keep cs2.pso without duplicating the shared root signature"
                );
            } else {
                assert_eq!(list.kept_len(), kept_after_first_cs + 1);
            }
            unsafe { list.list.Dispatch(1, 1, 1) };
        }

        let rtv = host.rtv(Some(&rt), None);
        unsafe {
            list.list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
        }
        let gfx_calls = [
            (&gfx1, [10u32, 20u32], 0usize),
            (&gfx2, [12u32, 25u32], 1usize),
            (&gfx1, [15u32, 30u32], 2usize),
        ];
        for (idx, (pso, consts, i)) in gfx_calls.iter().enumerate() {
            state.set_constants(false, 0, consts, 0);
            state.set_view(false, 1, cbvs[*i].1);
            state.set_view(false, 2, srvs[*i].1);
            assert!(state.bind(&list, pso, false), "graphics bind {idx} failed");
            assert_eq!(state.host_roots()[0], gfx1.root.as_raw() as usize);
            assert_eq!(
                state.root_binds[0], 1,
                "SetGraphicsRootSignature must be called only once across gfx1 -> gfx2 -> gfx1"
            );
            let vp = D3D12_VIEWPORT {
                TopLeftX: idx as f32,
                TopLeftY: 0.0,
                Width: 1.0,
                Height: 1.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let sc = windows::Win32::Foundation::RECT {
                left: idx as i32,
                top: 0,
                right: idx as i32 + 1,
                bottom: 1,
            };
            unsafe {
                list.list.RSSetViewports(&[vp]);
                list.list.RSSetScissorRects(&[sc]);
                list.list.DrawInstanced(3, 1, 0, 0);
            }
        }

        unsafe {
            list.list.ResourceBarrier(&[crate::host::transition(
                &rt,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R32_UINT,
                            Width: 4,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&rt),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }

        list.close();
        host.execute(&[&list]);
        state.tables_done(true);

        assert_eq!(host.log_messages(), None, "unexpected D3D12 InfoQueue error");
        if let Ok(iq) = host.device.cast::<ID3D12InfoQueue>() {
            assert_eq!(unsafe { iq.GetNumStoredMessages() }, 0);
        }

        let read_uav = |i: usize| unsafe { *(uavs[i].1 as *const u32) };
        assert_eq!([read_uav(0), read_uav(1), read_uav(2)], [137, 466, 417]);

        let mut ptr = std::ptr::null_mut();
        let pixels = unsafe {
            readback.Map(0, None, Some(&mut ptr)).unwrap();
            let out = *ptr.cast::<[u32; 3]>();
            readback.Unmap(0, None);
            out
        };
        assert_eq!(pixels, [265, 924, 510]);

        let release = |o: crate::object::This| {
            crate::object::slot::<extern "system" fn(crate::object::This) -> u32>(o, 0x10)(o)
        };
        for (b, _) in cbvs.into_iter().chain(srvs).chain(uavs) {
            release(b);
        }
        release(view_heap);
        release(sampler_heap);
    }

    #[test]
    fn benchmark_500_host_pipeline_root_signatures() {
        let Some(host) = host() else {
            return;
        };
        const PSOS: usize = 500;
        const LAYOUTS: usize = 25;

        struct Layout {
            compute: bool,
            _ranges: Box<[D3D12_DESCRIPTOR_RANGE1]>,
            params: Vec<D3D12_ROOT_PARAMETER1>,
            raw_samplers: Vec<leila_shader::emit::StaticSampler>,
        }

        let layouts: Vec<Layout> = (0..LAYOUTS)
            .map(|k| {
                let compute = k % 5 == 0;
                let vis_a = if compute {
                    D3D12_SHADER_VISIBILITY_ALL
                } else if k % 3 == 0 {
                    D3D12_SHADER_VISIBILITY_MESH
                } else {
                    D3D12_SHADER_VISIBILITY_VERTEX
                };
                let ranges: Box<[D3D12_DESCRIPTOR_RANGE1]> = (0..((k % 4) + 1) as u32)
                    .map(|srv| D3D12_DESCRIPTOR_RANGE1 {
                        RangeType: if compute && srv == 0 {
                            D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                        } else {
                            D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                        },
                        NumDescriptors: 1,
                        BaseShaderRegister: 4 + srv,
                        RegisterSpace: ROOT_CBV_SPACE,
                        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                            | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                        OffsetInDescriptorsFromTableStart: 0,
                    })
                    .collect();
                let mut params = Vec::new();
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: USER_DATA_SPACE,
                            Num32BitValues: ((k as u32 % 8) + 1) * 4,
                        },
                    },
                    ShaderVisibility: vis_a,
                });
                for cbv in 0..(k % 3) as u32 {
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: cbv,
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                            },
                        },
                        ShaderVisibility: vis_a,
                    });
                }
                for r in &ranges {
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                NumDescriptorRanges: 1,
                                pDescriptorRanges: r,
                            },
                        },
                        ShaderVisibility: if compute {
                            D3D12_SHADER_VISIBILITY_ALL
                        } else {
                            D3D12_SHADER_VISIBILITY_PIXEL
                        },
                    });
                }
                let raw_samplers: Vec<_> = (0..(k % 4))
                    .map(|s| leila_shader::emit::StaticSampler {
                        filter: if s % 2 == 0 { 0x55 } else { 0x15 },
                        address: [1 + (s as u32 % 3); 3],
                        mip_lod_bias: 0.0,
                        max_anisotropy: 8,
                        comparison: 4,
                        border: 0,
                        min_lod: 0.0,
                        max_lod: 13.0,
                    })
                    .collect();
                Layout {
                    compute,
                    _ranges: ranges,
                    params,
                    raw_samplers,
                }
            })
            .collect();

        let uncached_batch = |keep_alive: bool| {
            let dummy: std::sync::RwLock<Option<RootSigMap>> = std::sync::RwLock::new(None);
            let mut out = Vec::with_capacity(if keep_alive { PSOS } else { 0 });
            let t0 = std::time::Instant::now();
            for i in 0..PSOS {
                let l = &layouts[i % LAYOUTS];
                let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS19::default();
                let opt19 = unsafe {
                    host.device.CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS19,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                }
                .is_ok()
                    && options.AnisoFilterWithPointMipSupported.as_bool();
                let samplers: Vec<_> = l
                    .raw_samplers
                    .iter()
                    .enumerate()
                    .map(|(n, s)| D3D12_STATIC_SAMPLER_DESC {
                        Filter: D3D12_FILTER(s.filter_for_host(opt19) as i32),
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
                        ShaderVisibility: if l.compute {
                            D3D12_SHADER_VISIBILITY_ALL
                        } else {
                            D3D12_SHADER_VISIBILITY_PIXEL
                        },
                    })
                    .collect();
                let made =
                    root_signature_in(&host.device, &l.params, &samplers, l.compute, false, &dummy)
                        .unwrap();
                if keep_alive {
                    out.push(made);
                } else {
                    std::hint::black_box(made);
                }
            }
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            drop(out);
            ms
        };

        let cached_batch = |cache: &std::sync::RwLock<Option<RootSigMap>>| {
            let mut out = Vec::with_capacity(PSOS);
            let t0 = std::time::Instant::now();
            for i in 0..PSOS {
                let l = &layouts[i % LAYOUTS];
                let opt19 = crate::sampler::aniso_point_mip(&host.device);
                let samplers: Vec<_> = l
                    .raw_samplers
                    .iter()
                    .enumerate()
                    .map(|(n, s)| D3D12_STATIC_SAMPLER_DESC {
                        Filter: D3D12_FILTER(s.filter_for_host(opt19) as i32),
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
                        ShaderVisibility: if l.compute {
                            D3D12_SHADER_VISIBILITY_ALL
                        } else {
                            D3D12_SHADER_VISIBILITY_PIXEL
                        },
                    })
                    .collect();
                out.push(
                    root_signature_in(&host.device, &l.params, &samplers, l.compute, true, cache)
                        .unwrap(),
                );
            }
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            let unique: std::collections::HashSet<usize> =
                out.iter().map(|(r, _)| windows::core::Interface::as_raw(r) as usize).collect();
            assert_eq!(unique.len(), LAYOUTS);
            drop(out);
            ms
        };

        let _ = uncached_batch(false);
        const ROUNDS: usize = 9;
        let mut off_drop_ms = Vec::with_capacity(ROUNDS);
        let mut off_keep_ms = Vec::with_capacity(ROUNDS);
        let mut cold_ms = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            off_drop_ms.push(uncached_batch(false));
            off_keep_ms.push(uncached_batch(true));
            let fresh: std::sync::RwLock<Option<RootSigMap>> = std::sync::RwLock::new(None);
            cold_ms.push(cached_batch(&fresh));
        }
        let warm_cache: std::sync::RwLock<Option<RootSigMap>> = std::sync::RwLock::new(None);
        let _ = cached_batch(&warm_cache);
        let mut warm_ms = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            warm_ms.push(cached_batch(&warm_cache));
        }

        off_drop_ms.sort_by(f64::total_cmp);
        off_keep_ms.sort_by(f64::total_cmp);
        cold_ms.sort_by(f64::total_cmp);
        warm_ms.sort_by(f64::total_cmp);
        let (med_off_drop, med_off_keep, med_cold, med_warm) = (
            off_drop_ms[ROUNDS / 2],
            off_keep_ms[ROUNDS / 2],
            cold_ms[ROUNDS / 2],
            warm_ms[ROUNDS / 2],
        );
        eprintln!(
            "bench 500 HostPipeline root signatures (25 unique layouts, {ROUNDS} rounds):\n  \
             LEILA_ROOT_CACHE=0 (leila warm drop-each): median {med_off_drop:.3} ms\n  \
             LEILA_ROOT_CACHE=0 (live keep-alive):        median {med_off_keep:.3} ms\n  \
             LEILA_ROOT_CACHE=1 (cold 25 misses+475 hits): median {med_cold:.3} ms ({:.2}x vs drop-each, {:.2}x vs keep-alive)\n  \
             LEILA_ROOT_CACHE=1 (warm 500 hits):           median {med_warm:.3} ms ({:.1}x vs drop-each, {:.1}x vs keep-alive)",
            med_off_drop / med_cold.max(1e-6),
            med_off_keep / med_cold.max(1e-6),
            med_off_drop / med_warm.max(1e-6),
            med_off_keep / med_warm.max(1e-6),
        );
        assert_eq!(
            warm_cache.read().unwrap().as_ref().unwrap().len(),
            LAYOUTS,
            "warm cache must hold exactly {LAYOUTS} unique layouts across {PSOS} PSOs"
        );
    }

    #[test]
    fn out_of_range_static_sampler_mip_lod_bias_serializes_for_host() {
        use leila_shader::emit::StaticSampler;

        let Some(host) = crate::host::host() else {
            return;
        };
        let aniso_point_mip = crate::sampler::aniso_point_mip(&host.device);
        let raw_samplers = [
            StaticSampler::from_words([0x3088, 0x00FF_F000, 0x1400_2800, 0x8000_0000]),
            StaticSampler::from_words([0x3088, 0x00FF_F000, 0x1400_2000, 0x8000_0000]),
            StaticSampler::from_words([0x3088, 0x00FF_F000, 0x1400_1800, 0x8000_0000]),
            StaticSampler::from_words([0x3088, 0x00FF_F000, 0x1400_1FFF, 0x8000_0000]),
        ];
        let clamped: Vec<D3D12_STATIC_SAMPLER_DESC> = raw_samplers
            .iter()
            .enumerate()
            .map(|(n, s)| {
                let bias = s.mip_lod_bias_for_host();
                assert!(
                    (D3D12_MIP_LOD_BIAS_MIN..=D3D12_MIP_LOD_BIAS_MAX).contains(&bias),
                    "clamped bias {bias} outside D3D12 bounds"
                );
                D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(s.filter_for_host(aniso_point_mip) as i32),
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                    MipLODBias: bias,
                    MaxAnisotropy: s.max_anisotropy,
                    ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                    BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                    MinLOD: s.min_lod,
                    MaxLOD: s.max_lod,
                    ShaderRegister: n as u32,
                    RegisterSpace: SAMPLER_SPACE,
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                }
            })
            .collect();
        root_signature(&host.device, &[], &clamped, true)
            .expect("clamped static samplers serialize");

        let mut unclamped = clamped[0];
        unclamped.MipLODBias = raw_samplers[0].mip_lod_bias;
        assert!(root_signature(&host.device, &[], &[unclamped], true).is_err());
    }

    #[repr(C, align(8))]
    struct TargetsSub(u32, D3D12_RT_FORMAT_ARRAY);

    #[repr(C, align(8))]
    struct DepthSub(u32, D3D12_DEPTH_STENCIL_DESC);

    #[repr(C, align(8))]
    struct Depth1Sub(u32, D3D12_DEPTH_STENCIL_DESC1);

    fn read_targets(raw: D3D12_RT_FORMAT_ARRAY) -> GraphicsState {
        let mut g = GraphicsState::default();
        let sub = TargetsSub(15, raw);
        unsafe { g.read(15, std::ptr::from_ref(&sub).cast()) };
        g
    }

    #[test]
    fn rt_format_array_clears_unused_slots_and_clamps_count() {
        let mut trailing = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]);
        trailing.RTFormats[1] = DXGI_FORMAT_R16G16B16A16_FLOAT;
        trailing.RTFormats[7] = DXGI_FORMAT_R32_FLOAT;
        let cleaned = read_targets(trailing);
        let canonical = read_targets(targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]));
        assert_eq!(cleaned.targets.NumRenderTargets, 1);
        assert_eq!(cleaned.targets.RTFormats[0], DXGI_FORMAT_R8G8B8A8_UNORM);
        assert!(
            cleaned.targets.RTFormats[1..]
                .iter()
                .all(|&f| f == DXGI_FORMAT_UNKNOWN)
        );
        assert_eq!(cleaned.describe(), canonical.describe());

        let mut zero_with_stale = D3D12_RT_FORMAT_ARRAY::default();
        zero_with_stale.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let zero = read_targets(zero_with_stale);
        assert_eq!(zero.targets.NumRenderTargets, 0);
        assert!(
            zero.targets
                .RTFormats
                .iter()
                .all(|&f| f == DXGI_FORMAT_UNKNOWN)
        );
        assert_eq!(
            zero.describe(),
            read_targets(D3D12_RT_FORMAT_ARRAY::default()).describe()
        );

        let mut sparse = targets(&[DXGI_FORMAT_UNKNOWN, DXGI_FORMAT_R8G8B8A8_UNORM]);
        sparse.RTFormats[2] = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let sparse = read_targets(sparse);
        assert_eq!(sparse.targets.NumRenderTargets, 2);
        assert_eq!(sparse.targets.RTFormats[0], DXGI_FORMAT_UNKNOWN);
        assert_eq!(sparse.targets.RTFormats[1], DXGI_FORMAT_R8G8B8A8_UNORM);
        assert!(
            sparse.targets.RTFormats[2..]
                .iter()
                .all(|&f| f == DXGI_FORMAT_UNKNOWN)
        );

        let oversized = D3D12_RT_FORMAT_ARRAY {
            RTFormats: [DXGI_FORMAT_R8G8B8A8_UNORM; 8],
            NumRenderTargets: 10,
        };
        let clamped = read_targets(oversized);
        assert_eq!(clamped.targets.NumRenderTargets, 8);
        assert!(
            clamped
                .targets
                .RTFormats
                .iter()
                .all(|&f| f == DXGI_FORMAT_R8G8B8A8_UNORM)
        );
    }

    #[test]
    fn host_pipeline_accepts_stream_with_trailing_rt_formats() {
        use windows::core::Interface;
        let Some(host) = host() else {
            return;
        };
        let Some(dxc) = dxc() else {
            eprintln!("no PC dxc.exe; skipped");
            return;
        };
        let Some((root, root_blob)) = empty_root(&host.device) else {
            return;
        };
        let queue = host.device.cast::<ID3D12InfoQueue>().ok();
        if let Some(q) = &queue {
            unsafe { q.ClearStoredMessages() };
        }

        let dir = tempfile::tempdir().unwrap();
        let vs = compile(&dxc, dir.path(), VS, "vs_6_5");
        let ps1 = compile(&dxc, dir.path(), PS, "ps_6_5");
        let ps8_src = "struct Out {
            float4 c0 : SV_Target0; float4 c1 : SV_Target1;
            float4 c2 : SV_Target2; float4 c3 : SV_Target3;
            float4 c4 : SV_Target4; float4 c5 : SV_Target5;
            float4 c6 : SV_Target6; float4 c7 : SV_Target7;
        };
        Out main() {
            Out o;
            o.c0 = 0; o.c1 = 0; o.c2 = 0; o.c3 = 0;
            o.c4 = 0; o.c5 = 0; o.c6 = 0; o.c7 = 0;
            return o;
        }";
        let ps8 = compile(&dxc, dir.path(), ps8_src, "ps_6_5");

        let make_desc = |g: &GraphicsState, ps: Option<&[u8]>| D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(&vs),
            PS: ps.map(code).unwrap_or_default(),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: g.sample_mask,
            RasterizerState: g.rasterizer,
            DepthStencilState: g.depth,
            IBStripCutValue: g.strip_cut,
            PrimitiveTopologyType: g.topology,
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };

        let topo = [14u32, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0 as u32];
        let depth_off = DepthSub(11, D3D12_DEPTH_STENCIL_DESC::default());

        let mut g1 = GraphicsState::default();
        let mut rt1 = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]);
        rt1.RTFormats[1] = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let sub1 = TargetsSub(15, rt1);
        unsafe {
            g1.read(14, topo.as_ptr().cast());
            g1.read(11, std::ptr::from_ref(&depth_off).cast());
            g1.read(15, std::ptr::from_ref(&sub1).cast());
        }
        let desc1 = make_desc(&g1, Some(&ps1));
        unsafe { host.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc1) }
            .expect("trailing RTFormats past NumRenderTargets must not fail CreateGraphicsPipelineState");

        let mut g2 = GraphicsState::default();
        let mut rt0 = D3D12_RT_FORMAT_ARRAY::default();
        rt0.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let sub0 = TargetsSub(15, rt0);
        let dsv = [16u32, DXGI_FORMAT_D32_FLOAT.0 as u32];
        let depth_bounds = Depth1Sub(
            21,
            D3D12_DEPTH_STENCIL_DESC1 {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                DepthBoundsTestEnable: host.depth_bounds().into(),
                ..Default::default()
            },
        );
        unsafe {
            g2.read(14, topo.as_ptr().cast());
            g2.read(21, std::ptr::from_ref(&depth_bounds).cast());
            g2.read(16, dsv.as_ptr().cast());
            g2.read(15, std::ptr::from_ref(&sub0).cast());
        }
        let desc2 = make_desc(&g2, None);
        if host.depth_bounds() {
            let name = super::super::library::name("rt0 trailing test", &root_blob, &[&vs], &g2.describe());
            graphics_depth_bounds_pipeline(&host.device, &root, &desc2, g2.depth1(), &name)
                .expect("stale RTFormats with NumRenderTargets = 0 must not fail stream PSO");
        } else {
            unsafe { host.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc2) }
                .expect("stale RTFormats with NumRenderTargets = 0 must not fail PSO");
        }

        let mut g3 = GraphicsState::default();
        let sub8 = TargetsSub(
            15,
            D3D12_RT_FORMAT_ARRAY {
                RTFormats: [DXGI_FORMAT_R8G8B8A8_UNORM; 8],
                NumRenderTargets: 9,
            },
        );
        unsafe {
            g3.read(14, topo.as_ptr().cast());
            g3.read(11, std::ptr::from_ref(&depth_off).cast());
            g3.read(15, std::ptr::from_ref(&sub8).cast());
        }
        let desc3 = make_desc(&g3, Some(&ps8));
        unsafe { host.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc3) }
            .expect("NumRenderTargets > 8 must clamp to 8 for host pipeline creation");

        if let Some(q) = &queue {
            let count = unsafe { q.GetNumStoredMessages() };
            let mut bad = Vec::new();
            for i in 0..count {
                let mut len = 0usize;
                unsafe {
                    let _ = q.GetMessage(i, None, &mut len);
                    let mut buf = vec![0u8; len];
                    if q.GetMessage(i, Some(buf.as_mut_ptr().cast()), &mut len)
                        .is_ok()
                    {
                        let m = &*buf.as_ptr().cast::<D3D12_MESSAGE>();
                        if matches!(
                            m.Severity,
                            D3D12_MESSAGE_SEVERITY_CORRUPTION | D3D12_MESSAGE_SEVERITY_ERROR
                        ) {
                            let text = std::slice::from_raw_parts(
                                m.pDescription.cast::<u8>(),
                                m.DescriptionByteLength.saturating_sub(1),
                            );
                            bad.push(String::from_utf8_lossy(text).into_owned());
                        }
                    }
                }
            }
            assert!(bad.is_empty(), "D3D12 debug layer errors: {bad:#?}");
        }
    }

    fn read_graphics(words: &[u32]) -> GraphicsState {
        let stream: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        super::super::read_stream_graphics(&stream)
    }

    #[test]
    fn omitted_stream_depth_defaults_to_dsv_format() {
        let state = read_graphics(&[]);
        assert_eq!(state.depth_format, DXGI_FORMAT_UNKNOWN);
        assert!(!state.depth.DepthEnable.as_bool());

        for (format, enabled) in [(DXGI_FORMAT_UNKNOWN, false), (DXGI_FORMAT_D32_FLOAT, true)] {
            let state = read_graphics(&[16, format.0 as u32]);
            assert_eq!(state.depth_format, format);
            assert_eq!(state.depth.DepthEnable.as_bool(), enabled, "{format:?}");
        }
    }

    #[test]
    fn explicit_stream_depth_overrides_dsv_default() {
        for (format, enabled) in [(DXGI_FORMAT_UNKNOWN, true), (DXGI_FORMAT_D32_FLOAT, false)] {
            for (kind, words, bounds) in [(11, 14, false), (21, 16, true)] {
                let mut depth = [0; 16];
                depth[..6].copy_from_slice(&[
                    kind,
                    u32::from(enabled),
                    D3D12_DEPTH_WRITE_MASK_ZERO.0 as u32,
                    D3D12_COMPARISON_FUNC_GREATER.0 as u32,
                    1,
                    u32::from_le_bytes([0x12, 0x34, 0, 0]),
                ]);
                depth[14] = u32::from(bounds);
                let dsv = [16, format.0 as u32];
                let state = read_graphics(&[&depth[..words], &dsv].concat());
                assert_eq!(state.depth_format, format);
                assert_eq!(
                    state.depth.DepthEnable.as_bool(),
                    enabled,
                    "{format:?}, kind {kind}"
                );
                assert_eq!(state.depth.DepthWriteMask, D3D12_DEPTH_WRITE_MASK_ZERO);
                assert_eq!(state.depth.DepthFunc, D3D12_COMPARISON_FUNC_GREATER);
                assert!(state.depth.StencilEnable.as_bool());
                assert_eq!(state.depth.StencilReadMask, 0x12);
                assert_eq!(state.depth.StencilWriteMask, 0x34);
                assert_eq!(state.depth_bounds, bounds);
            }
        }
    }

    #[test]
    fn omitted_stream_depth_builds_forced_sample_count_pipeline() {
        let Some(host) = host() else {
            return;
        };
        let Some(dxc) = dxc() else {
            eprintln!("no PC dxc.exe; skipped");
            return;
        };
        let Some((root, _)) = empty_root(&host.device) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let vs = compile(&dxc, dir.path(), VS, "vs_6_5");
        let ps = compile(&dxc, dir.path(), PS, "ps_6_5");

        #[repr(C)]
        struct Stream {
            raster_kind: u32,
            raster: D3D12_RASTERIZER_DESC,
            topology: [u32; 2],
            rtv_kind: u32,
            rtvs: D3D12_RT_FORMAT_ARRAY,
        }
        let stream = Stream {
            raster_kind: 10,
            raster: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ForcedSampleCount: 1,
                ..Default::default()
            },
            topology: [14, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0 as u32],
            rtv_kind: 15,
            rtvs: targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]),
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                std::ptr::from_ref(&stream).cast::<u8>(),
                size_of_val(&stream),
            )
        };
        let state = super::super::read_stream_graphics(bytes);
        assert_eq!(state.rasterizer.ForcedSampleCount, 1);
        assert_eq!(state.topology, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE);
        assert_eq!(state.targets.NumRenderTargets, 1);
        assert!(!state.depth.DepthEnable.as_bool());

        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(&vs),
            PS: code(&ps),
            BlendState: host_blend(&state.blend, &state.targets),
            SampleMask: state.sample_mask,
            RasterizerState: state.rasterizer,
            DepthStencilState: state.depth,
            IBStripCutValue: state.strip_cut,
            PrimitiveTopologyType: state.topology,
            NumRenderTargets: state.targets.NumRenderTargets,
            RTVFormats: state.targets.RTFormats,
            DSVFormat: state.depth_format,
            SampleDesc: state.samples,
            ..Default::default()
        };
        unsafe { host.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) }
            .expect("color-only stream with ForcedSampleCount=1 must build PSO");
    }
}
