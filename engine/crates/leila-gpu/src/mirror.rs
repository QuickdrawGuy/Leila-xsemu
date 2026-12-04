use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::s;

use crate::host::{HostList, host};
use crate::object::This;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Part {
    Mask,
    Sky,
}

pub(crate) fn part(container: &[u8]) -> Option<Part> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"ps_mirror_volumetric_sky") {
        Some(Part::Sky)
    } else if has(b"ps_generate_material_mask") {
        Some(Part::Mask)
    } else {
        None
    }
}

pub(crate) fn level() -> f32 {
    static LEVEL: OnceLock<f32> = OnceLock::new();
    *LEVEL.get_or_init(|| parse(std::env::var("LEILA_MIRROR_AMBIENT").ok().as_deref()))
}

fn parse(set: Option<&str>) -> f32 {
    match set.map(str::trim) {
        None | Some("") => 1.0,
        Some(v) => v.parse::<f32>().ok().filter(|l| l.is_finite() && *l >= 0.0).unwrap_or(1.0).min(16.0),
    }
}

static COLOUR: AtomicUsize = AtomicUsize::new(0);
static COLOUR_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) fn note_colour(resource: usize) {
    COLOUR.store(resource, Relaxed);
    COLOUR_FRAME.store(crate::frame::current(), Relaxed);
}

pub(crate) fn colour() -> Option<usize> {
    let colour = COLOUR.load(Relaxed);
    (colour != 0 && COLOUR_FRAME.load(Relaxed) == crate::frame::current()).then_some(colour)
}

pub(crate) static LIT: AtomicU64 = AtomicU64::new(0);

const VIEWS: u32 = 64;

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0)), UAV(u1), UAV(u2)"
#define CELLS (64 * 36)
#define PX 160
#define POINTS_READY (PX * 90 * 3)
cbuffer Set : register(b0) { float level; float decode; float constant; float spare; };
Texture2D<float4> colour : register(t0);
RWStructuredBuffer<float4> cells : register(u1);
RWStructuredBuffer<float4> points : register(u2);
struct Corner {
    float4 at : SV_Position;
    nointerpolation float3 around : AROUND;
};
[RootSignature(RS)]
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.at = float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
    if (constant > 0.0) {
        c.around = float3(1.0, 0.98, 0.94) * constant;
        return c;
    }
    float4 room = cells[CELLS];
    if (room.a == 0.0) {
        c.around = 0.0;
        return c;
    }
    float3 mean = room.rgb;
    mean = any(isnan(mean)) || any(isinf(mean)) ? 0.0 : max(mean, 0.0);
    if (points[POINTS_READY].x == 0.0) {
        c.around = mean * level;
        return c;
    }
    float3 sum = 0.0;
    for (uint y = 0; y < 9; y++) for (uint x = 0; x < 16; x++) {
        uint at0 = ((y * 10 + 5) * PX + x * 10 + 5) * 3;
        float3 l = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        sum += any(isnan(l)) || any(isinf(l)) ? 0.0 : max(l, 0.0);
    }
    c.around = lerp(sum / 144.0, mean, 0.2) * level;
    return c;
}
[RootSignature(RS)]
float4 light(Corner at) : SV_Target {
    float3 c = max(colour.Load(int3(int2(at.at.xy), 0)).rgb, 0.0);
    if (decode > 0.0) c = pow(c, 2.2);
    return float4(c * at.around, 0.0);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    vs: Vec<u8>,
    ps: Vec<u8>,
    made: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}
unsafe impl Send for Pass {}
unsafe impl Sync for Pass {}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let made = || -> windows::core::Result<Pass> {
            let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
            let ps = crate::host::compile(SOURCE, s!("light"), s!("ps_5_1"))?;
            let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
            unsafe {
                let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &ps[..])?;
                let views: ID3D12DescriptorHeap = host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })?;
                crate::cardledger::descriptors(&views);
                Ok(Pass {
                    root,
                    vs,
                    ps,
                    made: Mutex::default(),
                    cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                    gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                    step: host.device.GetDescriptorHandleIncrementSize(kind),
                    views,
                    next: AtomicU32::new(0),
                })
            }
        };
        made().inspect_err(|e| tracing::warn!(error = %e, "no light for mirrors' views")).ok()
    })
    .as_ref()
}

impl Pass {
    fn pipeline(&self, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pipeline)) = made.iter().find(|m| m.0 == format.0) {
            return pipeline.clone();
        }
        let pipeline = self
            .make(format)
            .inspect_err(|e| tracing::warn!(error = %e, format = format.0, "no pipeline to light a mirror's view of this format"))
            .ok();
        made.push((format.0, pipeline.clone()));
        pipeline
    }

    fn make(&self, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ONE,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ZERO,
            DestBlendAlpha: D3D12_BLEND_ONE,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            RenderTargetWriteMask: 0xf,
            ..Default::default()
        };
        let mut formats = [DXGI_FORMAT(0); 8];
        formats[0] = format;
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&self.vs[..]),
                PS: code(&self.ps[..]),
                BlendState: blend,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: formats,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

pub(crate) fn light(list: &HostList, lit: This, colour: This, rect: RECT) -> bool {
    let multiple = level();
    if multiple == 0.0 || crate::pipeline::rays_found() {
        return false;
    }
    let Some((cells, points, share, constant)) = crate::ambient::around() else {
        return false;
    };
    let (level, constant) = (share * multiple, constant * multiple);
    let (Some(host), Some(pass)) = (host(), pass()) else {
        return false;
    };
    let (Some(target), Some(source)) = (crate::resource::host_resource(lit), crate::resource::host_resource(colour)) else {
        return false;
    };
    let (to, from) = unsafe { (target.GetDesc(), source.GetDesc()) };
    if (to.Width, to.Height) != (from.Width, from.Height)
        || to.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || from.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || to.SampleDesc.Count != 1
        || from.SampleDesc.Count != 1
    {
        return false;
    }
    let (view, decode) = match from.Format.0 {
        27 | 29 => (29, 0.0f32),
        28 => (28, 1.0),
        _ => return false,
    };
    let Some(pipeline) = pass.pipeline(to.Format) else {
        return false;
    };
    let slot = pass.next.fetch_add(1, Relaxed) % VIEWS;
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(view),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    let rtv = host.rtv(Some(target), None);
    let words = [level.to_bits(), decode.to_bits(), constant.to_bits(), 0];
    list.keep(cells);
    list.keep(points);
    list.keep(&pipeline);
    let l = &list.list;
    unsafe {
        host.device.CreateShaderResourceView(source, Some(&srv), cpu);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetGraphicsRootSignature(&pass.root);
        l.SetPipelineState(&pipeline);
        l.SetGraphicsRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
        l.SetGraphicsRootDescriptorTable(1, gpu);
        l.SetGraphicsRootUnorderedAccessView(2, cells.GetGPUVirtualAddress());
        l.SetGraphicsRootUnorderedAccessView(3, points.GetGPUVirtualAddress());
        l.OMSetRenderTargets(1, Some(&rtv), false, None);
        l.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: to.Width as f32,
            Height: to.Height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        l.RSSetScissorRects(&[rect]);
        l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        l.DrawInstanced(3, 1, 0, 0);
    }
    list.changed_something();
    let n = LIT.fetch_add(1, Relaxed);
    if n < 3 {
        tracing::info!(
            level,
            constant,
            size = ?[to.Width, u64::from(to.Height)],
            rect = ?[rect.left, rect.top, rect.right, rect.bottom],
            format = to.Format.0,
            "a mirror's view is given the light around (LEILA_MIRROR_AMBIENT)"
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_by_name() {
        assert_eq!(part(b"..ps_mirror_volumetric_sky_c35156a8_Wrapped.."), Some(Part::Sky));
        assert_eq!(part(b"..ps_generate_material_mask_e3b05401_Wrapped.."), Some(Part::Mask));
        assert_eq!(part(b"..ps_mirror_volumetric_scattering_transmittance_c35156a8.."), None);
        assert_eq!(part(b"..ps_mirror_taa_default.."), None);
        assert_eq!(part(b"..PS_MIRROR_PBR_MATERIAL_STANDARD.."), None);
    }

    #[test]
    fn the_pass_builds() {
        crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).unwrap();
        crate::host::compile(SOURCE, s!("light"), s!("ps_5_1")).unwrap();
    }

    #[test]
    fn levels() {
        assert_eq!(parse(None), 1.0);
        assert_eq!(parse(Some("")), 1.0);
        assert_eq!(parse(Some("0")), 0.0);
        assert_eq!(parse(Some(" 2.5 ")), 2.5);
        assert_eq!(parse(Some("-1")), 1.0);
        assert_eq!(parse(Some("x")), 1.0);
        assert_eq!(parse(Some("100")), 16.0);
    }
}
