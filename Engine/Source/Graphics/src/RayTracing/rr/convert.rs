use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::{Map, Normals, Roughness, Specular};
use crate::host::{HostList, transition};

pub(super) const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

pub(super) const NOV: f32 = 0.5;
pub(super) const UNWRITTEN: f32 = 0.5;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const HIT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16_FLOAT;
const REACTIVE_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8_UNORM;
const GROUP: u32 = 8;

fn guide_decode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| leila_core::switch::on("LEILA_RR_GUIDE_DECODE"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Kinds {
    pub oct24: bool,
    pub rough_channel: u32,
    pub gloss: bool,
    pub specular: u32,
    pub decode: bool,
}

impl Kinds {
    pub(super) fn of(map: &Map) -> Kinds {
        Kinds {
            oct24: map.normals_kind == Normals::Oct24,
            rough_channel: if map.roughness == Roughness::Packed {
                3
            } else {
                0
            },
            gloss: matches!(map.roughness, Roughness::Gloss(_)),
            specular: match map.specular_kind {
                Specular::Albedo => 0,
                Specular::F0 => 1,
                Specular::F0Squared => 2,
            },
            decode: guide_decode(),
        }
    }

    fn defines(&self) -> String {
        format!(
            "#define OCT24 {}\n#define ROUGH_CHANNEL {}\n#define GLOSS {}\n#define SPECULAR {}\n#define UNWRITTEN {:?}\n#define DECODE {}\n",
            u32::from(self.oct24),
            self.rough_channel,
            u32::from(self.gloss),
            self.specular,
            UNWRITTEN,
            u32::from(self.decode)
        )
    }
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=18, b0), DescriptorTable(SRV(t0, numDescriptors=7), UAV(u0, numDescriptors=5))"
cbuffer Constants : register(b0) {
    uint width;
    uint height;
    float nov;
    uint camera;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    uint flags;
    float near_plane;
    float far_plane;
};
Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_in : register(t1);
Texture2D<float4> rough_in : register(t2);
Texture2D<float4> specular_in : register(t3);
Texture2D<float> hit_in : register(t4);
Texture2D<float4> color_in : register(t5);
Texture2D<float> depth_in : register(t6);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float> hit_out : register(u3);
RWTexture2D<unorm float> reactive_out : register(u4);

float3 oct24(float3 gba) {
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff)) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0 ? t : -t;
    n.y -= n.y >= 0.0 ? t : -t;
    return n;
}

float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = saturate(abs(NoV));
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707f, 9.0632f, -9.04756f);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

float valid(float v) {
    return isfinite(v) && v >= 0.0 ? v : 0.0;
}

float3 valid3(float3 v) {
    return float3(valid(v.x), valid(v.y), valid(v.z));
}

float linear_depth(float d) {
    float rz = ((flags & 16u) != 0u) ? d : 1.0 - d;
    if (!(rz > 1e-6) || !isfinite(rz))
        return 0.0;
    return (near_plane * far_plane) / (near_plane + rz * (far_plane - near_plane));
}

float light_at(int2 at) {
    float3 c = color_in.Load(int3(at, 0)).rgb;
    return dot(float3(valid(c.r), valid(c.g), valid(c.b)), float3(0.2126, 0.7152, 0.0722));
}

float spark(int2 id) {
    float here = light_at(id);
    if (here <= 4.0) {
        return 0.0;
    }
    float sum = 0.0;
    float count = 0.0;
    for (int y = -1; y <= 1; ++y) {
        for (int x = -1; x <= 1; ++x) {
            int2 q = id + int2(x, y);
            if ((x == 0 && y == 0) || any(q < 0) || q.x >= int(width) || q.y >= int(height)) {
                continue;
            }
            sum += light_at(q);
            count += 1.0;
        }
    }
    float contrast = saturate((here / max(sum / max(count, 1.0), 0.25) - 2.5) / 1.5);
    return saturate((here - 4.0) / 12.0) * 0.85 * contrast;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    if ((flags & 1u) != 0u) {
        uint2 hit_size;
        hit_in.GetDimensions(hit_size.x, hit_size.y);
        float hit_distance;
        if ((flags & 4u) != 0u) {
            float fill_rough = saturate(rough_in[id.xy][ROUGH_CHANNEL]);
#if GLOSS
            fill_rough = 1.0 - fill_rough;
#endif
            hit_distance = 64.0;
            if (fill_rough < 0.48) {
                int2 half_max = int2(max(int(hit_size.x) - 1, 0), max(int(hit_size.y) - 1, 0));
                int2 full_max = int2(int(width) - 1, int(height) - 1);
                int2 hc = clamp(int2(id.xy >> 1), int2(0, 0), half_max);
                bool has_depth = (flags & 8u) != 0u;
                float zc = has_depth ? linear_depth(depth_in[id.xy]) : 0.0;
                float eps = zc > 0.0 ? max(zc * 0.04, 0.08) : 1e9;
                float inv_sum = 0.0;
                float w_sum = 0.0;
                [unroll] for (int dy = -2; dy <= 2; ++dy) {
                    [unroll] for (int dx = -2; dx <= 2; ++dx) {
                        int2 q = clamp(hc + int2(dx, dy), int2(0, 0), half_max);
                        float raw = hit_in.Load(int3(q, 0)).x;
                        float d = abs(raw);
                        if (!isfinite(raw) || d <= 0.001)
                            continue;
                        float w = (dx == 0 && dy == 0) ? 3.0 : 1.0 / (1.0 + 0.5 * float(dx * dx + dy * dy));
                        if (has_depth && zc > 0.0 && (dx != 0 || dy != 0)) {
                            float zq = linear_depth(depth_in.Load(int3(clamp(q * 2, int2(0, 0), full_max), 0)));
                            if (zq <= 0.0 || abs(zq - zc) > eps)
                                continue;
                        }
                        inv_sum += w / clamp(d, 0.12, 64.0);
                        w_sum += w;
                    }
                }
                if (inv_sum > 0.0)
                    hit_distance = lerp(64.0, clamp(w_sum / inv_sum, 0.12, 64.0), saturate((0.48 - fill_rough) / 0.12));
            }
        } else {
            hit_distance = hit_in[min(id.xy * hit_size / uint2(width, height), hit_size - 1)];
        }
        hit_out[id.xy] = hit_distance;
    }
    if ((flags & 2u) != 0u) {
        float3 c = color_in[id.xy].rgb;
        float3 safe = all(isfinite(c)) ? max(c, 0.0) : float3(0.0, 0.0, 0.0);
        float luma = dot(safe, float3(0.2126, 0.7152, 0.0722));
        reactive_out[id.xy] = (flags & 32u) != 0u ? spark(int2(id.xy)) : saturate((luma - 4.0) / 12.0) * 0.85;
    }
    float4 normal_texel = normals_in[id.xy];
    float4 albedo_texel = albedo_in[id.xy];
    float3 albedo = albedo_texel.rgb;
    float3 specular = specular_in[id.xy].rgb;
#if DECODE && OCT24
    if (!any(normal_texel) && !any(albedo) && !any(specular)) {
#else
    if (!any(normal_texel.rgb) && !any(albedo) && !any(specular)) {
#endif
        albedo_out[id.xy] = float4(UNWRITTEN, UNWRITTEN, UNWRITTEN, 1.0);
        specular_out[id.xy] = float4(0.0, 0.0, 0.0, 1.0);
        normals_out[id.xy] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
#if DECODE
    albedo = valid3(albedo);
    specular = valid3(specular);
#if OCT24
    bool normal_ok = all(isfinite(normal_texel)) && !any(normal_texel < 0.0);
#else
    bool normal_ok = all(isfinite(normal_texel.rgb));
#endif
#else
    bool normal_ok = true;
#endif
#if OCT24
    float3 n = oct24(normal_texel.gba);
#else
    float3 n = normal_texel.rgb;
#endif
    float length_squared = dot(n, n);
    n = normal_ok && length_squared > 1e-12 ? n * rsqrt(length_squared) : float3(0.0, 0.0, 1.0);
    float rough_texel = rough_in[id.xy][ROUGH_CHANNEL];
    float roughness = saturate(rough_texel);
#if GLOSS
    roughness = 1.0 - roughness;
#endif
#if DECODE
    roughness = normal_ok && isfinite(rough_texel) ? roughness : 1.0;
#endif
#if SPECULAR == 2 && DECODE
    float3 x2 = saturate(specular) * saturate(specular);
    specular = x2 * (2.0 - x2);
    uint mat_id = ((uint)round(saturate(albedo_texel.a) * 255.0)) & 31u;
    if (mat_id == 19u || mat_id == 21u || mat_id == 22u) {
        specular = specular.rrr;
    } else if (mat_id == 6u) {
        specular = (0.0464609563 * max(0.5, saturate(21.5234489 * specular.x))).xxx;
    }
#elif SPECULAR == 2
    float3 x2 = specular * specular;
    specular = x2 * (2.0 - x2);
#endif
    float n_dot_v = nov;
    if (camera != 0) {
        float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
        float3 ray = normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
        n_dot_v = dot(n, -ray);
    }
#if SPECULAR != 0
    specular = EnvBRDFApprox2(specular, roughness * roughness, n_dot_v);
#endif
#if DECODE
    specular = valid3(specular);
#endif
    albedo_out[id.xy] = float4(albedo, 1.0);
    specular_out[id.xy] = float4(specular, 1.0);
    normals_out[id.xy] = float4(n, roughness);
}
"#;

pub(super) struct Made {
    pub(super) root: ID3D12RootSignature,
    pub(super) pso: ID3D12PipelineState,
}

unsafe impl Send for Made {}
unsafe impl Sync for Made {}

impl Made {
    fn new(device: &ID3D12Device, kinds: Kinds) -> Result<Made, String> {
        let source = format!("{}{SOURCE}", kinds.defines());
        Self::compile(device, &source)
    }

    pub(super) fn compile(device: &ID3D12Device, source: &str) -> Result<Made, String> {
        let code = crate::host::compile(
            source,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .map_err(|e| format!("HLSL compile: {e}"))?;
        unsafe {
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, &code)
                .map_err(|e| format!("CreateRootSignature: {e}"))?;
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .map_err(|e| format!("CreateComputePipelineState: {e}"))?;
            Ok(Made { root, pso })
        }
    }
}

fn made(device: &ID3D12Device, kinds: Kinds) -> Result<&'static Made, String> {
    static MADE: OnceLock<Result<(Kinds, Made), String>> = OnceLock::new();
    let entry = MADE.get_or_init(|| {
        let res = Made::new(device, kinds).map(|m| (kinds, m));
        match &res {
            Ok(_) => tracing::info!(?kinds, "Ray Reconstruction: G-buffer conversion pass ready"),
            Err(why) => tracing::warn!("Ray Reconstruction: conversion pass failed: {why}"),
        }
        res
    });
    match entry {
        Ok((k, m)) if *k == kinds => Ok(m),
        Ok((k, _)) => Err(format!("compiled for {k:?}, asked for {kinds:?}")),
        Err(why) => Err(why.clone()),
    }
}

pub(super) struct Input<'a> {
    pub texture: &'a ID3D12Resource,
    pub view_format: u32,
}

pub(super) fn view_format(input: &Input<'_>) -> DXGI_FORMAT {
    let own = unsafe { input.texture.GetDesc() }.Format;
    if super::typeless(own.0 as u32) {
        DXGI_FORMAT(input.view_format as i32)
    } else {
        own
    }
}

struct Targets {
    size: [u32; 2],
    textures: [ID3D12Resource; 5],
}

unsafe impl Send for Targets {}
static TARGETS: Mutex<Option<Targets>> = Mutex::new(None);

pub(super) fn release_targets() {
    let targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(targets);
    *VIEWS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(super) fn create_texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> windows::core::Result<ID3D12Resource> {
    let mut texture: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            READ,
            None,
            &mut texture,
        )?;
    }
    if let Some(t) = &texture {
        crate::hostmem::feature_texture(device, t, crate::hostmem::Pool::RayTracing);
    }
    texture.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
}

fn targets(device: &ID3D12Device, size: [u32; 2]) -> Result<[ID3D12Resource; 5], String> {
    let mut guard = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(t) = guard.as_ref()
        && t.size == size
    {
        return Ok(t.textures.clone());
    }
    let made = (|| -> windows::core::Result<[ID3D12Resource; 5]> {
        Ok([
            create_texture(device, size, FORMAT)?,
            create_texture(device, size, FORMAT)?,
            create_texture(device, size, FORMAT)?,
            create_texture(device, size, HIT_FORMAT)?,
            create_texture(device, size, REACTIVE_FORMAT)?,
        ])
    })()
    .map_err(|e| {
        format!(
            "failed creating {}x{} RR guide textures: {e}",
            size[0], size[1]
        )
    })?;
    tracing::info!(
        ?size,
        "Ray Reconstruction: created 3x RGBA16F + R16F + R8_UNORM guide textures"
    );
    *VIEWS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *guard = Some(Targets {
        size,
        textures: made.clone(),
    });
    Ok(made)
}

pub(super) fn hit_target(size: [u32; 2]) -> Option<ID3D12Resource> {
    let [_, _, _, hit, _] = targets(&crate::host::host()?.device, size).ok()?;
    Some(hit)
}

pub(super) fn direct_hit(format: u32, width: u64, height: u32, render: [u32; 2]) -> bool {
    format == DXGI_FORMAT_R16_FLOAT.0 as u32 && width == u64::from(render[0]) && height == render[1]
}

pub(super) fn direct_hit_texture(hit: &ID3D12Resource, render: [u32; 2]) -> bool {
    let d = unsafe { hit.GetDesc() };
    direct_hit(d.Format.0 as u32, d.Width, d.Height, render)
}

#[derive(PartialEq, Eq)]
struct ViewsKey {
    device: usize,
    inputs: [(usize, u32); 4],
    hit: (usize, u32),
    color: (usize, u32),
    depth: (usize, u32),
    outputs: [(usize, u32); 5],
}

struct CachedViews {
    key: ViewsKey,
    _held: Vec<ID3D12Resource>,
    heap: ID3D12DescriptorHeap,
}

unsafe impl Send for CachedViews {}

static VIEWS: Mutex<Option<CachedViews>> = Mutex::new(None);

fn view_resources(
    inputs: &[Input<'_>; 4],
    hit: Option<&ID3D12Resource>,
    color: Option<&ID3D12Resource>,
    depth: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    outputs: &[ID3D12Resource; 5],
) -> Vec<ID3D12Resource> {
    let mut held: Vec<ID3D12Resource> = inputs.iter().map(|i| i.texture.clone()).collect();
    held.extend(hit.cloned());
    held.extend(color.cloned());
    held.extend(depth.map(|(t, _)| t.clone()));
    held.extend(outputs.iter().cloned());
    held
}

fn views_key(
    device: &ID3D12Device,
    inputs: &[Input<'_>; 4],
    hit: Option<&ID3D12Resource>,
    color: Option<&ID3D12Resource>,
    depth: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    outputs: &[ID3D12Resource; 5],
) -> ViewsKey {
    let out_formats = [FORMAT, FORMAT, FORMAT, HIT_FORMAT, REACTIVE_FORMAT];
    ViewsKey {
        device: device.as_raw() as usize,
        inputs: std::array::from_fn(|i| {
            (inputs[i].texture.as_raw() as usize, view_format(&inputs[i]).0 as u32)
        }),
        hit: (hit.map_or(0, |h| h.as_raw() as usize), hit_view_format(hit).0 as u32),
        color: (color.map_or(0, |c| c.as_raw() as usize), color_view_format(color).0 as u32),
        depth: depth.map_or((0, DXGI_FORMAT_R32_FLOAT.0 as u32), |(t, f)| (t.as_raw() as usize, f.0 as u32)),
        outputs: std::array::from_fn(|i| (outputs[i].as_raw() as usize, out_formats[i].0 as u32)),
    }
}

fn hit_view_format(hit: Option<&ID3D12Resource>) -> DXGI_FORMAT {
    hit.map_or(DXGI_FORMAT_R32_FLOAT, |h| unsafe { h.GetDesc().Format })
}

fn color_view_format(color: Option<&ID3D12Resource>) -> DXGI_FORMAT {
    color.map_or(FORMAT, |c| unsafe { c.GetDesc().Format })
}

fn guide_views(
    device: &ID3D12Device,
    inputs: &[Input<'_>; 4],
    hit: Option<&ID3D12Resource>,
    color: Option<&ID3D12Resource>,
    depth: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    outputs: &[ID3D12Resource; 5],
) -> windows::core::Result<ID3D12DescriptorHeap> {
    if !crate::perf_flags::opt_rr_guide_cache() {
        return make_views(device, inputs, hit, color, depth, outputs);
    }
    let key = views_key(device, inputs, hit, color, depth, outputs);
    let mut cached = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = cached.as_ref()
        && entry.key == key
    {
        return Ok(entry.heap.clone());
    }
    let heap = make_views(device, inputs, hit, color, depth, outputs)?;
    *cached = Some(CachedViews {
        key,
        _held: view_resources(inputs, hit, color, depth, outputs),
        heap: heap.clone(),
    });
    Ok(heap)
}

fn make_views(
    device: &ID3D12Device,
    inputs: &[Input<'_>; 4],
    hit: Option<&ID3D12Resource>,
    color: Option<&ID3D12Resource>,
    depth: Option<(&ID3D12Resource, DXGI_FORMAT)>,
    outputs: &[ID3D12Resource; 5],
) -> windows::core::Result<ID3D12DescriptorHeap> {
    static TRACE: AtomicBool = AtomicBool::new(true);
    let trace = TRACE.swap(false, Ordering::Relaxed);
    let srv = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    unsafe {
        if trace {
            tracing::info!(device = ?device.as_raw(), "Ray Reconstruction: guide heap: CreateDescriptorHeap");
        }
        let heap: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 12,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            })?;
        if trace {
            tracing::info!(heap = ?heap.as_raw(), "Ray Reconstruction: guide heap: GetDescriptorHandleIncrementSize");
        }
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            as usize;
        if trace {
            tracing::info!(
                step,
                "Ray Reconstruction: guide heap: GetCPUDescriptorHandleForHeapStart"
            );
        }
        let start = heap.GetCPUDescriptorHandleForHeapStart();
        let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: start.ptr + i * step,
        };
        for (i, input) in inputs.iter().enumerate() {
            if trace {
                tracing::info!(
                    slot = i,
                    format = view_format(input).0,
                    "Ray Reconstruction: guide heap: CreateShaderResourceView input"
                );
            }
            device.CreateShaderResourceView(input.texture, Some(&srv(view_format(input))), at(i));
        }
        let hit_format = hit_view_format(hit);
        if trace {
            tracing::info!(
                slot = 4,
                format = hit_format.0,
                present = hit.is_some(),
                "Ray Reconstruction: guide heap: CreateShaderResourceView hit"
            );
        }
        device.CreateShaderResourceView(hit, Some(&srv(hit_format)), at(4));
        let color_format = color_view_format(color);
        if trace {
            tracing::info!(
                slot = 5,
                format = color_format.0,
                present = color.is_some(),
                "Ray Reconstruction: guide heap: CreateShaderResourceView colour"
            );
        }
        device.CreateShaderResourceView(color, Some(&srv(color_format)), at(5));
        let depth_format = depth.map_or(DXGI_FORMAT_R32_FLOAT, |(_, format)| format);
        if trace {
            tracing::info!(
                slot = 6,
                format = depth_format.0,
                present = depth.is_some(),
                "Ray Reconstruction: guide heap: CreateShaderResourceView depth"
            );
        }
        device.CreateShaderResourceView(depth.map(|(texture, _)| texture), Some(&srv(depth_format)), at(6));
        for (i, output) in outputs.iter().enumerate() {
            let format = match i {
                3 => HIT_FORMAT,
                4 => REACTIVE_FORMAT,
                _ => FORMAT,
            };
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV::default(),
                },
            };
            if trace {
                tracing::info!(
                    slot = 7 + i,
                    format = format.0,
                    "Ray Reconstruction: guide heap: CreateUnorderedAccessView output"
                );
            }
            device.CreateUnorderedAccessView(output, None, Some(&desc), at(7 + i));
        }
        if trace {
            tracing::info!("Ray Reconstruction: guide heap: ready");
        }
        Ok(heap)
    }
}

pub(super) struct DepthGuide<'a> {
    pub texture: &'a ID3D12Resource,
    pub planes: [f32; 2],
    pub inverted: bool,
}

fn depth_view_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        _ => return None,
    })
}

fn fill_guide(fill: bool, hit_size: Option<[u32; 2]>, render: [u32; 2]) -> bool {
    fill && hit_size.is_some_and(|h| h == render.map(|n| n.div_ceil(2)))
}

fn constants(
    render: [u32; 2],
    view: Option<super::View>,
    hit: bool,
    reactive: bool,
    fill: bool,
    depth: Option<([f32; 2], bool)>,
    raw: bool,
) -> [u32; 18] {
    let camera = view.filter(|v| v.scale[0] > 0.0 && v.scale[1] > 0.0);
    let flags = u32::from(hit)
        | (u32::from(reactive) << 1)
        | (u32::from(fill) << 2)
        | (u32::from(depth.is_some()) << 3)
        | (u32::from(depth.is_some_and(|(_, inverted)| inverted)) << 4)
        | (u32::from(raw) << 5);
    let mut words = [
        render[0],
        render[1],
        NOV.to_bits(),
        u32::from(camera.is_some()),
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        flags,
        0,
        0,
    ];
    if let Some(v) = camera {
        for (row, axis) in v.view_to_world.iter().take(3).enumerate() {
            words[4 + row * 4..7 + row * 4]
                .copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
        }
        (words[7], words[11]) = (v.scale[0].to_bits(), v.scale[1].to_bits());
    }
    if let Some((planes, _)) = depth {
        (words[16], words[17]) = (planes[0].to_bits(), planes[1].to_bits());
    }
    words
}

pub(super) fn record(
    list: &HostList,
    render: [u32; 2],
    kinds: Kinds,
    inputs: &[Input<'_>; 4],
    hit: Option<&ID3D12Resource>,
    color: Option<&ID3D12Resource>,
    view: Option<super::View>,
    depth: Option<DepthGuide<'_>>,
    fill: bool,
    raw: bool,
) -> Result<[ID3D12Resource; 5], String> {
    let Some(host) = crate::host::host() else {
        return Err("host device unavailable".to_owned());
    };
    let made = made(&host.device, kinds)?;
    let outputs = targets(&host.device, render)?;
    let hit_size = hit.map(|h| {
        let d = unsafe { h.GetDesc() };
        [d.Width as u32, d.Height]
    });
    let fill = fill_guide(fill, hit_size, render);
    let depth = if fill {
        depth.and_then(|g| {
            let d = unsafe { g.texture.GetDesc() };
            if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || d.DepthOrArraySize != 1
                || d.SampleDesc.Count != 1
                || d.Width < u64::from(render[0])
                || d.Height < render[1]
                || !g.planes.iter().all(|p| p.is_finite() && *p > 0.0)
                || g.planes[1] <= g.planes[0]
            {
                return None;
            }
            Some((g.texture, depth_view_format(d.Format)?, g.planes, g.inverted))
        })
    } else {
        None
    };
    let heap = guide_views(&host.device, inputs, hit, color, depth.map(|(t, f, _, _)| (t, f)), &outputs)
        .map_err(|e| format!("failed creating RR guide descriptor heap: {e}"))?;
    let words = constants(render, view, hit.is_some(), color.is_some(), fill, depth.map(|(_, _, p, i)| (p, i)), raw);
    for tex in &outputs {
        list.keep(tex);
        list.private_use(tex, true);
    }
    list.keep(&heap);

    let read = READ;
    let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let transition_guides = |before, after| {
        let barriers = outputs.each_ref().map(|t| transition(t, before, after));
        unsafe { list.list.ResourceBarrier(&barriers) };
    };
    crate::cardzones::own(list, "layer: RR guide conversion");
    transition_guides(read, write);
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.list.SetComputeRootSignature(&made.root);
        list.list.SetPipelineState(&made.pso);
        list.list
            .SetComputeRoot32BitConstants(0, 18, words.as_ptr().cast(), 0);
        list.list
            .SetComputeRootDescriptorTable(1, heap.GetGPUDescriptorHandleForHeapStart());
        list.list
            .Dispatch(render[0].div_ceil(GROUP), render[1].div_ceil(GROUP), 1);
    }
    transition_guides(write, read);
    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_hlsl_compiles_for_default_kinds() {
        let map = Map::parse(super::super::BUILT_IN).unwrap();
        let source = format!("{}{SOURCE}", Kinds::of(&map).defines());
        let code = crate::host::compile(
            &source,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .expect("RR convert HLSL must compile under FXC cs_5_1");
        assert!(!code.is_empty());
    }

    #[test]
    fn guide_decode_reads_the_whole_oct24_texel_and_the_material_id() {
        assert!(SOURCE.contains("#if DECODE && OCT24\n"));
        assert!(SOURCE.contains("    if (!any(normal_texel) && !any(albedo) && !any(specular)) {\n#else"));
        let f0 = &SOURCE[SOURCE.find("#if SPECULAR == 2 && DECODE").unwrap()..];
        let f0 = &f0[..f0.find("#elif SPECULAR == 2").unwrap()];
        assert!(f0.contains("uint mat_id = ((uint)round(saturate(albedo_texel.a) * 255.0)) & 31u;"));
        assert!(f0.contains("if (mat_id == 19u || mat_id == 21u || mat_id == 22u)"));
        assert!(f0.contains("0.0464609563 * max(0.5, saturate(21.5234489 * specular.x))"));
        for decode in [false, true] {
            for (oct24, specular) in [(false, 0), (true, 2), (false, 2), (true, 1), (true, 3)] {
                let kinds = Kinds { oct24, rough_channel: 3, gloss: false, specular, decode };
                let source = format!("{}{SOURCE}", kinds.defines());
                let code = crate::host::compile(&source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
                    .unwrap_or_else(|e| panic!("RR convert HLSL ({kinds:?}) must compile: {e}"));
                assert!(!code.is_empty());
            }
        }
    }

    #[test]
    fn guide_decode_off_keeps_the_old_decode() {
        let map = Map::parse(super::super::BUILT_IN).unwrap();
        let kinds = Kinds { decode: false, ..Kinds::of(&map) };
        let source = SOURCE.replace("\r\n", "\n");
        assert!(kinds.defines().ends_with("#define DECODE 0\n"));
        let off = &source[source.find("#elif SPECULAR == 2\n").unwrap()..];
        assert!(off.starts_with("#elif SPECULAR == 2\n    float3 x2 = specular * specular;\n    specular = x2 * (2.0 - x2);\n#endif"));
        assert!(source.contains("#else\n    if (!any(normal_texel.rgb) && !any(albedo) && !any(specular)) {"));
        assert!(source.contains("#else\n    bool normal_ok = true;\n#endif"));
        for line in ["mat_id", "valid3(", "rough_texel) ? roughness : 1.0"] {
            for (at, _) in source.match_indices(line) {
                let before = &source[..at];
                if before.ends_with("float3 ") {
                    continue;
                }
                let open = before.rfind("#if").unwrap();
                let directive = before[open..].lines().next().unwrap();
                assert!(directive.contains("DECODE"), "{line} at {at} is behind {directive}");
            }
        }
    }

    #[test]
    fn kind_6_specular_decodes_to_the_games_reflectance() {
        let decode = |x: f32| 0.046_460_956_f32 * (21.523_449_f32 * x).clamp(0.0, 1.0).max(0.5);
        assert!((decode(0.0) - 0.023_230_478).abs() < 1e-7);
        assert!((decode(1.0) - 0.046_460_956).abs() < 1e-7);
        assert!((decode(0.04) - 0.046_460_956 * 0.860_937_9).abs() < 1e-6);
    }

    #[test]
    fn the_hit_guide_is_only_written_when_it_is_bound() {
        let flag = SOURCE.find("if ((flags & 1u) != 0u) {").expect("hit flag branch");
        let reactive = SOURCE.find("if ((flags & 2u) != 0u) {").expect("reactive flag branch");
        let write = SOURCE.find("hit_out[id.xy] = hit_distance;").expect("hit guide write");
        assert!(write > flag && write < reactive, "the hit guide write is behind the hit flag");
        assert_eq!(SOURCE.matches("hit_out[id.xy] =").count(), 1);
    }

    #[test]
    fn oct24_extracts_x_from_low_12_bits_and_y_from_high_12_bits() {
        assert!(SOURCE.contains("float2((float)(p & 0xfff), (float)((p >> 12) & 0xfff))"));
        let decode = |gba: [u8; 3]| -> [f32; 3] {
            let p = u32::from(gba[0]) | (u32::from(gba[1]) << 8) | (u32::from(gba[2]) << 16);
            let ex = (p & 0xfff) as f32 / 2047.5 - 1.0;
            let ey = ((p >> 12) & 0xfff) as f32 / 2047.5 - 1.0;
            let mut n = [ex, ey, 1.0 - ex.abs() - ey.abs()];
            let t = (-n[2]).clamp(0.0, 1.0);
            n[0] -= if n[0] >= 0.0 { t } else { -t };
            n[1] -= if n[1] >= 0.0 { t } else { -t };
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            [n[0] / len, n[1] / len, n[2] / len]
        };
        let xq = 3071u32;
        let yq = 1024u32;
        let p = xq | (yq << 12);
        let gba = [
            (p & 0xff) as u8,
            ((p >> 8) & 0xff) as u8,
            ((p >> 16) & 0xff) as u8,
        ];
        let n = decode(gba);
        assert!(n[0] > 0.4 && n[1] < -0.4 && n[2] < 0.1);
    }

    #[test]
    fn specular_nov_clamps_after_absolute_value_for_back_facing_normals() {
        let nov = |value: f32| value.abs().clamp(0.0, 1.0);
        assert_eq!(nov(-0.75), 0.75);
        assert_eq!(nov(-1.5), 1.0);
        assert_eq!(nov(0.5), 0.5);
        assert!(SOURCE.contains("NoV = saturate(abs(NoV));"));
        assert!(SOURCE.contains("n_dot_v = dot(n, -ray);"));
        assert!(!SOURCE.contains("n_dot_v = saturate(dot(n, -ray));"));
    }

    #[test]
    fn direct_hit_needs_r16f_at_the_exact_render_size() {
        let render = [2576, 1088];
        let r16f = DXGI_FORMAT_R16_FLOAT.0 as u32;
        let r32f = DXGI_FORMAT_R32_FLOAT.0 as u32;
        assert!(direct_hit(r16f, 2576, 1088, render));
        assert!(!direct_hit(r32f, 2576, 1088, render), "another format");
        assert!(!direct_hit(r16f, 1288, 544, render), "half-size snapshot needs resampling");
        assert!(!direct_hit(r16f, 2576, 1087, render), "a different height");
        assert!(!direct_hit(r16f, 3440, 1440, render), "a larger snapshot");
    }

    #[test]
    fn views_key_tells_apart_every_bound_resource_and_format() {
        let base = ViewsKey {
            device: 1,
            inputs: [(10, 29), (11, 28), (12, 28), (13, 28)],
            hit: (14, 54),
            color: (15, 34),
            depth: (16, 41),
            outputs: [(20, 10), (21, 10), (22, 10), (23, 54), (24, 61)],
        };
        let base_clone = |k: &ViewsKey| ViewsKey {
            device: k.device,
            inputs: k.inputs,
            hit: k.hit,
            color: k.color,
            depth: k.depth,
            outputs: k.outputs,
        };
        let same = base_clone(&base);
        assert!(base == same);
        let mut other = base_clone(&base);
        other.inputs[2].0 += 1;
        assert!(base != other);
        let mut other = base_clone(&base);
        other.hit.1 = 41;
        assert!(base != other);
        let mut other = base_clone(&base);
        other.depth.0 += 1;
        assert!(base != other);
        let mut other = base_clone(&base);
        other.depth.1 = 40;
        assert!(base != other);
        let mut other = base_clone(&base);
        other.outputs[4].0 += 1;
        assert!(base != other);
        let mut other = base_clone(&base);
        other.device += 1;
        assert!(base != other);
        let mut no_hit = base_clone(&base);
        no_hit.hit = (0, DXGI_FORMAT_R32_FLOAT.0 as u32);
        assert!(base != no_hit);
    }

    #[test]
    fn hit_fill_applies_only_to_a_half_size_guide() {
        let render = [2576, 1088];
        let half = [1288, 544];
        assert!(fill_guide(true, Some(half), render));
        assert!(!fill_guide(false, Some(half), render));
        assert!(!fill_guide(true, Some(render), render), "a full-size temporal snapshot");
        assert!(!fill_guide(true, None, render));
        assert_eq!(depth_view_format(DXGI_FORMAT_D32_FLOAT), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(
            depth_view_format(DXGI_FORMAT_R16_TYPELESS),
            Some(DXGI_FORMAT_R16_UNORM)
        );
        assert_eq!(depth_view_format(DXGI_FORMAT_R8G8B8A8_UNORM), None);
        let words = constants(render, None, true, false, true, Some(([0.1, 1000.0], true)), false);
        assert_eq!(words[15], 1 | (1 << 2) | (1 << 3) | (1 << 4));
        assert_eq!(words[16], 0.1f32.to_bits());
        assert_eq!(words[17], 1000.0f32.to_bits());
        assert_eq!(constants(render, None, true, false, false, None, false)[15], 1);
        assert_eq!(constants(render, None, false, true, false, None, true)[15], 2 | (1 << 5));
        assert!(SOURCE.contains("if ((flags & 4u) != 0u)"));
        assert!(SOURCE.contains("if (fill_rough < 0.48)"));
        assert!(SOURCE.contains("hit_out[id.xy] = hit_distance;"));
    }
}
